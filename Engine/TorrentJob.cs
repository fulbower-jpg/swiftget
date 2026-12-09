using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Net;
using System.Net.Http;
using System.Net.Sockets;
using System.Threading;
using System.Threading.Tasks;

namespace SwiftGet
{
    /// <summary>
    /// Runs one BitTorrent / magnet download: resolves metadata (from .torrent file, URL, or BEP 9 ut_metadata),
    /// discovers peers via trackers + Mainline DHT + PEX, downloads and SHA-1 verifies pieces into .part,
    /// then renames .part to the final destination.
    /// </summary>
    class TorrentJob : IDownloadJob
    {
        const int BlockSize = 16384;
        const int MaxPipelinePerPeer = 12;

        class PieceWork
        {
            public int Index;
            public long PieceSize;
            public int NumBlocks;
            public bool[] HaveBlock;
            public int HaveCount;
            public TorrentPeer[] RequestedBy;
            public DateTime[] RequestedAt;
            public long BytesCredited;
            public bool Verifying;
        }

        class SegmentRange
        {
            public Segment Seg;
            public long Start;
            public long End;
        }

        readonly DownloadManager mgr;
        readonly DownloadItem item;
        readonly CancellationTokenSource cts = new CancellationTokenSource();
        readonly byte[] peerId = TorrentUtil.NewPeerId();
        readonly object stateLock = new object();

        // Peer discovery & connection state
        readonly Queue<IPEndPoint> peerQueue = new Queue<IPEndPoint>();
        readonly HashSet<string> seenPeers = new HashSet<string>();
        readonly Dictionary<string, DateTime> lastAttempt = new Dictionary<string, DateTime>();
        readonly List<TorrentPeer> activePeers = new List<TorrentPeer>();

        // Metadata assembly (for magnet links)
        byte[] metaBuf;
        bool[] metaHave;
        int metaPieceCount;
        int metaTotalSize;
        TaskCompletionSource<TorrentMeta> metaTcs;

        // Download state
        TorrentMeta meta;
        TorrentStorage storage;
        bool[] havePieces;
        readonly Dictionary<int, PieceWork> activePieces = new Dictionary<int, PieceWork>();
        readonly List<SegmentRange> segRanges = new List<SegmentRange>();
        TaskCompletionSource<bool> completeTcs;
        long totalUploaded;
        int actualListenPort;
        readonly Random rng = new Random();

        public Task Completion { get; private set; }

        public TorrentJob(DownloadManager mgr, DownloadItem item)
        {
            this.mgr = mgr;
            this.item = item;
        }

        public void Start() { Completion = Task.Run(new Func<Task>(RunAsync)); }
        public void Cancel() { cts.Cancel(); }

        async Task RunAsync()
        {
            CancellationToken ct = cts.Token;
            TcpListener listener = null;
            CancellationTokenSource swarmCts = CancellationTokenSource.CreateLinkedTokenSource(ct);

            try
            {
                item.Status = DownloadStatus.Connecting;
                item.Error = null;
                item.StatusDetail = "Starting torrent...";
                item.LastTry = DateTime.Now;
                item.Speed = 0;
                item.LastBytes = item.GetDownloaded();

                // Load initial source info (magnet or .torrent file/url)
                byte[] initialInfoHash = null;
                List<string> initialTrackers = new List<string>();
                meta = await LoadCachedOrDirectMetaAsync(ct).ConfigureAwait(false);

                if (meta != null)
                {
                    initialInfoHash = meta.InfoHash;
                    initialTrackers.AddRange(meta.Trackers);
                }
                else
                {
                    MagnetLink ml = MagnetLink.Parse(item.Url);
                    initialInfoHash = ml.InfoHash;
                    initialTrackers.AddRange(ml.Trackers);
                    item.InfoHash = ml.InfoHashHex;
                    if (!string.IsNullOrWhiteSpace(ml.DisplayName))
                        item.FileName = PathUtil.SafeName(ml.DisplayName);
                }

                // Try opening an optional TCP listener for incoming peers
                if (mgr.Settings.TorrentPort > 0)
                {
                    try
                    {
                        listener = new TcpListener(IPAddress.Any, mgr.Settings.TorrentPort);
                        listener.Start();
                        actualListenPort = ((IPEndPoint)listener.LocalEndpoint).Port;
                    }
                    catch
                    {
                        try { if (listener != null) listener.Stop(); } catch { }
                        listener = null;
                        actualListenPort = 0;
                    }
                }

                // Start background peer discovery & peer loop
                if (meta == null)
                {
                    metaTcs = new TaskCompletionSource<TorrentMeta>(TaskCreationOptions.RunContinuationsAsynchronously);
                    item.StatusDetail = "Fetching magnet metadata...";
                }

                Task acceptTask = listener != null ? AcceptLoopAsync(listener, initialInfoHash, swarmCts.Token) : Task.CompletedTask;
                Task trackerTask = TrackerLoopAsync(initialInfoHash, initialTrackers, swarmCts.Token);
                Task dhtTask = StartDhtTask(initialInfoHash, swarmCts.Token);
                Task peerMgrTask = PeerManagerLoopAsync(initialInfoHash, swarmCts.Token);

                if (meta == null)
                {
                    using (ct.Register(() => metaTcs.TrySetCanceled()))
                    {
                        meta = await metaTcs.Task.ConfigureAwait(false);
                    }
                    // Save fetched .torrent file locally so future resumes skip BEP 9
                    SaveMetaCache(meta);
                }
                ct.ThrowIfCancellationRequested();

                // Initialize item, SavePath, Segments, and Storage
                PrepareDownloadState();

                if (AllPiecesComplete())
                {
                    swarmCts.Cancel();
                    await Task.WhenAll(IgnoreErrors(acceptTask), IgnoreErrors(trackerTask), IgnoreErrors(dhtTask), IgnoreErrors(peerMgrTask)).ConfigureAwait(false);
                    FinishFiles();
                    return;
                }

                item.Status = DownloadStatus.Downloading;
                item.StatusDetail = "Downloading from peers...";
                completeTcs = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);

                // Tell already-connected peers our bitfield and start scheduling
                List<TorrentPeer> snapshotPeers;
                lock (stateLock) { snapshotPeers = new List<TorrentPeer>(activePeers); }
                foreach (TorrentPeer p in snapshotPeers)
                {
                    p.EnsurePieceArraySize(meta.PieceCount);
                    try { await p.SendBitfieldAsync(havePieces, swarmCts.Token).ConfigureAwait(false); } catch { }
                    _ = SchedulePeerRequestsAsync(p, swarmCts.Token);
                }

                // Periodic maintenance (stale request cleanup, stats update) while waiting for completion
                Task maintTask = MaintenanceLoopAsync(swarmCts.Token);

                using (ct.Register(() => completeTcs.TrySetCanceled()))
                {
                    await completeTcs.Task.ConfigureAwait(false);
                }

                ct.ThrowIfCancellationRequested();

                // Stop swarm loops cleanly and send completed event
                swarmCts.Cancel();
                if (listener != null) { try { listener.Stop(); } catch { } }
                await Task.WhenAll(IgnoreErrors(acceptTask), IgnoreErrors(trackerTask), IgnoreErrors(dhtTask), IgnoreErrors(peerMgrTask), IgnoreErrors(maintTask)).ConfigureAwait(false);

                await storage.FlushAsync(CancellationToken.None).ConfigureAwait(false);
                storage.Dispose();
                storage = null;

                await AnnounceCompletedBestEffortAsync(initialInfoHash, initialTrackers).ConfigureAwait(false);

                FinishFiles();
            }
            catch (OperationCanceledException)
            {
                item.Status = DownloadStatus.Stopped;
                item.StatusDetail = null;
            }
            catch (Exception ex)
            {
                item.Status = DownloadStatus.Error;
                Exception e = ex is AggregateException ? ((AggregateException)ex).GetBaseException() : ex;
                item.Error = e.Message;
                item.StatusDetail = null;
            }
            finally
            {
                swarmCts.Cancel();
                if (listener != null) { try { listener.Stop(); } catch { } }
                CloseAllPeers();
                if (storage != null) { try { storage.Dispose(); } catch { } storage = null; }
                item.ConnectedPeers = 0;
                item.Speed = 0;
                mgr.OnJobFinished(item);
            }

            if (item.Status == DownloadStatus.Complete) mgr.RaiseCompleted(item);
        }

        async Task<TorrentMeta> LoadCachedOrDirectMetaAsync(CancellationToken ct)
        {
            if (!string.IsNullOrEmpty(item.TorrentFilePath) && File.Exists(item.TorrentFilePath))
            {
                byte[] bytes = File.ReadAllBytes(item.TorrentFilePath);
                return TorrentMeta.ParseTorrentBytes(bytes);
            }

            string src = item.Url.Trim();
            if (MagnetLink.IsMagnet(src)) return null;

            byte[] torrentBytes;
            Uri u;
            if (File.Exists(src))
            {
                torrentBytes = File.ReadAllBytes(src);
            }
            else if (Uri.TryCreate(src, UriKind.Absolute, out u) && u.IsFile && File.Exists(u.LocalPath))
            {
                torrentBytes = File.ReadAllBytes(u.LocalPath);
            }
            else if (Uri.TryCreate(src, UriKind.Absolute, out u) && (u.Scheme == Uri.UriSchemeHttp || u.Scheme == Uri.UriSchemeHttps))
            {
                item.StatusDetail = "Downloading .torrent file...";
                using (var reqCts = CancellationTokenSource.CreateLinkedTokenSource(ct))
                {
                    reqCts.CancelAfter(20000);
                    using (HttpResponseMessage res = await mgr.Http.GetAsync(u, reqCts.Token).ConfigureAwait(false))
                    {
                        if (!res.IsSuccessStatusCode)
                            throw new IOException("Failed to fetch .torrent file: HTTP " + (int)res.StatusCode);
                        torrentBytes = await res.Content.ReadAsByteArrayAsync().ConfigureAwait(false);
                    }
                }
            }
            else
            {
                throw new FileNotFoundException("Torrent file not found: " + src);
            }

            TorrentMeta m = TorrentMeta.ParseTorrentBytes(torrentBytes);
            SaveMetaCache(m, torrentBytes);
            return m;
        }

        void SaveMetaCache(TorrentMeta m, byte[] explicitBytes = null)
        {
            try
            {
                string dir = Path.Combine(mgr.DataDir, "torrents");
                Directory.CreateDirectory(dir);
                string path = Path.Combine(dir, item.Id + ".torrent");
                byte[] data = explicitBytes ?? m.ToTorrentFileBytes();
                File.WriteAllBytes(path, data);
                item.TorrentFilePath = path;
            }
            catch { }
        }

        void PrepareDownloadState()
        {
            item.InfoHash = meta.InfoHashHex;
            item.PieceLength = meta.PieceLength;
            item.PieceCount = meta.PieceCount;
            item.TotalSize = meta.TotalSize;
            item.IsMultiFile = meta.IsMultiFile;
            item.SupportsRange = true;

            if (!item.Probed || string.IsNullOrEmpty(item.SavePath))
            {
                string name = PathUtil.SafeName(meta.Name);
                string dir = mgr.ResolveFolder(item, name);
                Directory.CreateDirectory(dir);
                item.SavePath = PathUtil.Unique(dir, name, mgr.IsPathTaken);
                item.FileName = Path.GetFileName(item.SavePath);
                item.Probed = true;
            }

            // Restore verified piece bitfield if resuming
            havePieces = DecodeBitfield(item.TorrentBitfield, meta.PieceCount);
            bool partExists = meta.IsMultiFile ? Directory.Exists(item.PartPath) : File.Exists(item.PartPath);
            if (!partExists)
            {
                havePieces = new bool[meta.PieceCount];
                item.TorrentBitfield = null;
            }

            storage = new TorrentStorage(meta, item.PartPath);

            // Build up to 64 UI segments covering [0, TotalSize - 1]
            segRanges.Clear();
            lock (item.SegLock)
            {
                item.Segments.Clear();
                if (meta.TotalSize > 0)
                {
                    int buckets = Math.Min(64, meta.PieceCount);
                    for (int b = 0; b < buckets; b++)
                    {
                        int pStart = (int)((long)b * meta.PieceCount / buckets);
                        int pEnd = (int)((long)(b + 1) * meta.PieceCount / buckets) - 1;
                        long byteStart = (long)pStart * meta.PieceLength;
                        long byteEnd = Math.Min(meta.TotalSize - 1, (long)(pEnd + 1) * meta.PieceLength - 1);
                        long verifiedBytes = 0;
                        for (int p = pStart; p <= pEnd; p++)
                            if (havePieces[p]) verifiedBytes += meta.GetPieceSize(p);
                        var seg = new Segment { Start = byteStart, End = byteEnd, Downloaded = verifiedBytes };
                        item.Segments.Add(seg);
                        segRanges.Add(new SegmentRange { Seg = seg, Start = byteStart, End = byteEnd });
                    }
                }
            }
            item.LastBytes = item.GetDownloaded();
            mgr.Save();
        }

        void FinishFiles()
        {
            string part = item.PartPath;
            string dest = item.SavePath;
            if (File.Exists(dest) || Directory.Exists(dest))
            {
                dest = PathUtil.Unique(Path.GetDirectoryName(dest), Path.GetFileName(dest), mgr.IsPathTaken);
                item.SavePath = dest;
                item.FileName = Path.GetFileName(dest);
            }
            if (meta.IsMultiFile)
            {
                if (Directory.Exists(part)) Directory.Move(part, dest);
                else Directory.CreateDirectory(dest);
            }
            else
            {
                if (File.Exists(part)) File.Move(part, dest);
                else File.WriteAllBytes(dest, new byte[0]);
            }
            lock (item.SegLock) { item.Segments.Clear(); }
            item.Status = DownloadStatus.Complete;
            item.StatusDetail = null;
            item.Error = null;
        }

        bool AllPiecesComplete()
        {
            if (meta.TotalSize == 0) return true;
            for (int i = 0; i < havePieces.Length; i++)
                if (!havePieces[i]) return false;
            return true;
        }

        // ------------------------------------------------------------------ peer discovery

        Task StartDhtTask(byte[] infoHash, CancellationToken ct)
        {
            if (!mgr.Settings.EnableDht) return Task.CompletedTask;
            var dht = new TorrentDht(infoHash, actualListenPort, AddDiscoveredPeer, mgr.DhtBootstrapOverride);
            return dht.RunAsync(ct);
        }

        async Task TrackerLoopAsync(byte[] infoHash, List<string> trackers, CancellationToken ct)
        {
            if (trackers == null || trackers.Count == 0) return;
            while (!ct.IsCancellationRequested)
            {
                int nextInterval = 600;
                long dl = item.GetDownloaded();
                long left = meta != null ? Math.Max(0, meta.TotalSize - dl) : 1000000;
                var tasks = new List<Task>();
                foreach (string tr in trackers)
                {
                    string url = tr;
                    tasks.Add(Task.Run(async () =>
                    {
                        try
                        {
                            TrackerResult res = await TorrentTracker.AnnounceAsync(
                                mgr.Http, url, infoHash, peerId, actualListenPort > 0 ? actualListenPort : 6881,
                                dl, left, totalUploaded, "started", ct).ConfigureAwait(false);
                            if (res != null)
                            {
                                foreach (IPEndPoint ep in res.Peers) AddDiscoveredPeer(ep);
                                if (res.IntervalSeconds > 0 && res.IntervalSeconds < nextInterval)
                                    nextInterval = res.IntervalSeconds;
                            }
                        }
                        catch { }
                    }));
                }
                try { await Task.WhenAll(tasks).ConfigureAwait(false); } catch { }

                int waitSec = Math.Max(30, Math.Min(300, nextInterval));
                try { await Task.Delay(waitSec * 1000, ct).ConfigureAwait(false); }
                catch (OperationCanceledException) { return; }
            }
        }

        async Task AnnounceCompletedBestEffortAsync(byte[] infoHash, List<string> trackers)
        {
            if (trackers == null || trackers.Count == 0) return;
            using (var c = new CancellationTokenSource(3000))
            {
                var tasks = new List<Task>();
                foreach (string tr in trackers)
                {
                    string url = tr;
                    tasks.Add(Task.Run(async () =>
                    {
                        try
                        {
                            await TorrentTracker.AnnounceAsync(
                                mgr.Http, url, infoHash, peerId, actualListenPort > 0 ? actualListenPort : 6881,
                                meta.TotalSize, 0, totalUploaded, "completed", c.Token).ConfigureAwait(false);
                        }
                        catch { }
                    }));
                }
                try { await Task.WhenAll(tasks).ConfigureAwait(false); } catch { }
            }
        }

        void AddDiscoveredPeer(IPEndPoint ep)
        {
            if (ep == null || ep.Port <= 0) return;
            string key = ep.ToString();
            lock (stateLock)
            {
                if (seenPeers.Add(key))
                {
                    peerQueue.Enqueue(ep);
                    item.KnownPeers = seenPeers.Count;
                }
            }
        }

        async Task AcceptLoopAsync(TcpListener listener, byte[] infoHash, CancellationToken ct)
        {
            while (!ct.IsCancellationRequested)
            {
                TcpClient client;
                try { client = await listener.AcceptTcpClientAsync().ConfigureAwait(false); }
                catch { break; }

                int maxP = Math.Max(5, mgr.Settings.MaxTorrentPeers);
                int cur;
                lock (stateLock) { cur = activePeers.Count; }
                if (cur >= maxP) { try { client.Dispose(); } catch { } continue; }

                var ep = client.Client.RemoteEndPoint as IPEndPoint;
                if (ep == null) { try { client.Dispose(); } catch { } continue; }

                _ = Task.Run(() => RunPeerSessionAsync(ep, infoHash, client, ct));
            }
        }

        async Task PeerManagerLoopAsync(byte[] infoHash, CancellationToken ct)
        {
            while (!ct.IsCancellationRequested)
            {
                int maxPeers = Math.Max(5, mgr.Settings.MaxTorrentPeers);
                var toConnect = new List<IPEndPoint>();
                lock (stateLock)
                {
                    int slots = maxPeers - activePeers.Count;
                    int tries = peerQueue.Count;
                    while (slots > 0 && tries > 0)
                    {
                        tries--;
                        IPEndPoint ep = peerQueue.Dequeue();
                        string k = ep.ToString();
                        DateTime last;
                        if (lastAttempt.TryGetValue(k, out last) && (DateTime.UtcNow - last).TotalSeconds < 20)
                        {
                            peerQueue.Enqueue(ep);
                            continue;
                        }
                        lastAttempt[k] = DateTime.UtcNow;
                        toConnect.Add(ep);
                        slots--;
                    }
                    item.ConnectedPeers = activePeers.Count;
                }

                foreach (IPEndPoint ep in toConnect)
                {
                    IPEndPoint target = ep;
                    _ = Task.Run(() => RunPeerSessionAsync(target, infoHash, null, ct));
                }

                try { await Task.Delay(500, ct).ConfigureAwait(false); }
                catch (OperationCanceledException) { return; }
            }
        }

        async Task RunPeerSessionAsync(IPEndPoint ep, byte[] infoHash, TcpClient inbound, CancellationToken ct)
        {
            int hint = meta != null ? meta.PieceCount : 0;
            int metaSizeKnown = meta != null && meta.RawInfoBytes != null ? meta.RawInfoBytes.Length : 0;
            var peer = new TorrentPeer(ep, infoHash, peerId, hint);
            bool added = false;

            try
            {
                if (inbound != null)
                    await peer.AcceptInboundAsync(inbound, metaSizeKnown, ct).ConfigureAwait(false);
                else
                    await peer.ConnectOutboundAsync(metaSizeKnown, ct).ConfigureAwait(false);

                lock (stateLock)
                {
                    if (activePeers.Count >= Math.Max(5, mgr.Settings.MaxTorrentPeers)) return;
                    activePeers.Add(peer);
                    added = true;
                    item.ConnectedPeers = activePeers.Count;
                }

                if (meta != null && havePieces != null)
                {
                    await peer.SendBitfieldAsync(havePieces, ct).ConfigureAwait(false);
                    await peer.SendUnchokeAsync(ct).ConfigureAwait(false);
                }

                await peer.ReadLoopAsync(
                    OnPeerExtHandshake,
                    OnMetadataPiece,
                    OnMetadataRequest,
                    AddDiscoveredPeer,
                    OnPeerStateChanged,
                    OnBlockReceived,
                    OnBlockRequested,
                    ct).ConfigureAwait(false);
            }
            catch { }
            finally
            {
                if (added)
                {
                    lock (stateLock)
                    {
                        activePeers.Remove(peer);
                        ReleasePeerRequestsLocked(peer);
                        item.ConnectedPeers = activePeers.Count;
                    }
                    // Put peer back at tail of queue for later retry if needed
                    lock (stateLock)
                    {
                        if (!ct.IsCancellationRequested) peerQueue.Enqueue(ep);
                    }
                }
                peer.Dispose();
            }
        }

        // ------------------------------------------------------------------ metadata exchange (BEP 9)

        void OnPeerExtHandshake(TorrentPeer peer)
        {
            if (meta != null || metaTcs == null) return;
            _ = RequestNextMetadataPiecesAsync(peer, cts.Token);
        }

        async Task RequestNextMetadataPiecesAsync(TorrentPeer peer, CancellationToken ct)
        {
            if (meta != null || peer.PeerUtMetadataId <= 0 || peer.PeerMetadataSize <= 0) return;
            if (peer.PeerMetadataSize > 32 * 1024 * 1024) return;

            var toAsk = new List<int>();
            lock (stateLock)
            {
                if (meta != null) return;
                if (metaBuf == null)
                {
                    metaTotalSize = peer.PeerMetadataSize;
                    metaPieceCount = (metaTotalSize + BlockSize - 1) / BlockSize;
                    metaBuf = new byte[metaTotalSize];
                    metaHave = new bool[metaPieceCount];
                }
                for (int i = 0; i < metaPieceCount && peer.MetaInFlight.Count < 4; i++)
                {
                    if (!metaHave[i] && !peer.MetaInFlight.Contains(i))
                    {
                        peer.MetaInFlight.Add(i);
                        toAsk.Add(i);
                    }
                }
            }
            foreach (int p in toAsk)
            {
                try { await peer.SendMetadataRequestAsync(p, ct).ConfigureAwait(false); } catch { break; }
            }
        }

        void OnMetadataPiece(TorrentPeer peer, int piece, int totalSize, byte[] data)
        {
            if (meta != null || metaTcs == null) return;
            TorrentMeta resolved = null;
            bool failedHash = false;

            lock (stateLock)
            {
                peer.MetaInFlight.Remove(piece);
                if (metaBuf == null || piece < 0 || piece >= metaPieceCount) return;
                int offset = piece * BlockSize;
                int expected = Math.Min(BlockSize, metaTotalSize - offset);
                if (data.Length != expected) return;

                Buffer.BlockCopy(data, 0, metaBuf, offset, expected);
                metaHave[piece] = true;

                int gotCount = 0;
                for (int i = 0; i < metaPieceCount; i++) if (metaHave[i]) gotCount++;
                item.StatusDetail = "Fetching metadata (" + gotCount + "/" + metaPieceCount + ")...";

                if (gotCount == metaPieceCount)
                {
                    byte[] hash = TorrentUtil.Sha1(metaBuf, 0, metaBuf.Length);
                    MagnetLink ml = MagnetLink.Parse(item.Url);
                    bool match = true;
                    for (int i = 0; i < 20; i++) if (hash[i] != ml.InfoHash[i]) { match = false; break; }

                    if (match)
                    {
                        resolved = TorrentMeta.ParseInfoBytes(metaBuf, ml.Trackers);
                    }
                    else
                    {
                        // Reset metadata buffer and retry
                        metaHave = new bool[metaPieceCount];
                        failedHash = true;
                    }
                }
            }

            if (resolved != null)
            {
                metaTcs.TrySetResult(resolved);
            }
            else if (failedHash)
            {
                _ = RequestNextMetadataPiecesAsync(peer, cts.Token);
            }
            else
            {
                _ = RequestNextMetadataPiecesAsync(peer, cts.Token);
            }
        }

        void OnMetadataRequest(TorrentPeer peer, int piece)
        {
            TorrentMeta m = meta;
            if (m != null && m.RawInfoBytes != null)
            {
                _ = peer.SendMetadataDataAsync(piece, m.RawInfoBytes, cts.Token);
            }
        }

        // ------------------------------------------------------------------ piece & block transfer

        void OnPeerStateChanged(TorrentPeer peer)
        {
            if (meta == null || havePieces == null) return;
            _ = SchedulePeerRequestsAsync(peer, cts.Token);
        }

        async Task SchedulePeerRequestsAsync(TorrentPeer peer, CancellationToken ct)
        {
            if (meta == null || havePieces == null || ct.IsCancellationRequested) return;

            bool needInterested = false;
            bool sendInterestedVal = false;
            var requests = new List<int[]>();

            lock (stateLock)
            {
                if (AllPiecesComplete()) return;

                bool peerHasUseful = false;
                int limit = Math.Min(meta.PieceCount, peer.HasPiece.Length);
                for (int i = 0; i < limit; i++)
                {
                    if (!havePieces[i] && peer.HasPiece[i]) { peerHasUseful = true; break; }
                }

                if (peerHasUseful != peer.AmInterested)
                {
                    needInterested = true;
                    sendInterestedVal = peerHasUseful;
                    peer.AmInterested = peerHasUseful;
                }

                if (peer.PeerChoking)
                {
                    ReleasePeerRequestsLocked(peer);
                }
                else if (peerHasUseful)
                {
                    while (peer.InFlightKeys.Count < MaxPipelinePerPeer)
                    {
                        int[] next = PickNextBlockLocked(peer);
                        if (next == null) break;
                        long key = MakeKey(next[0], next[1] / BlockSize);
                        peer.InFlightKeys.Add(key);
                        peer.InFlightTimes[key] = DateTime.UtcNow;
                        requests.Add(next);
                    }
                }
            }

            if (needInterested)
            {
                try { await peer.SendInterestedAsync(sendInterestedVal, ct).ConfigureAwait(false); } catch { return; }
            }
            foreach (int[] req in requests)
            {
                try { await peer.SendRequestAsync(req[0], req[1], req[2], ct).ConfigureAwait(false); } catch { return; }
            }
        }

        int[] PickNextBlockLocked(TorrentPeer peer)
        {
            // 1. Continue already-active pieces that this peer has and that have unrequested blocks
            foreach (PieceWork pw in activePieces.Values)
            {
                if (pw.Verifying || havePieces[pw.Index]) continue;
                if (pw.Index >= peer.HasPiece.Length || !peer.HasPiece[pw.Index]) continue;

                for (int b = 0; b < pw.NumBlocks; b++)
                {
                    if (!pw.HaveBlock[b] && pw.RequestedBy[b] == null)
                    {
                        pw.RequestedBy[b] = peer;
                        pw.RequestedAt[b] = DateTime.UtcNow;
                        int off = b * BlockSize;
                        int len = (int)Math.Min(BlockSize, pw.PieceSize - off);
                        return new[] { pw.Index, off, len };
                    }
                }
            }

            // 2. Start a new piece (rarest-first among connected peers)
            int bestPiece = -1;
            int bestAvail = int.MaxValue;
            int startOffset = rng.Next(meta.PieceCount);
            for (int k = 0; k < meta.PieceCount; k++)
            {
                int p = (startOffset + k) % meta.PieceCount;
                if (havePieces[p] || activePieces.ContainsKey(p)) continue;
                if (p >= peer.HasPiece.Length || !peer.HasPiece[p]) continue;

                int avail = 0;
                for (int i = 0; i < activePeers.Count; i++)
                {
                    TorrentPeer ap = activePeers[i];
                    if (p < ap.HasPiece.Length && ap.HasPiece[p]) avail++;
                }
                if (avail > 0 && avail < bestAvail)
                {
                    bestAvail = avail;
                    bestPiece = p;
                    if (avail == 1) break;
                }
            }

            if (bestPiece >= 0)
            {
                long pSize = meta.GetPieceSize(bestPiece);
                int numBlocks = (int)((pSize + BlockSize - 1) / BlockSize);
                var pw = new PieceWork
                {
                    Index = bestPiece,
                    PieceSize = pSize,
                    NumBlocks = numBlocks,
                    HaveBlock = new bool[numBlocks],
                    RequestedBy = new TorrentPeer[numBlocks],
                    RequestedAt = new DateTime[numBlocks]
                };
                activePieces[bestPiece] = pw;
                pw.RequestedBy[0] = peer;
                pw.RequestedAt[0] = DateTime.UtcNow;
                int len = (int)Math.Min(BlockSize, pSize);
                return new[] { bestPiece, 0, len };
            }

            // 3. Endgame mode: request missing blocks that are currently in-flight on other peers
            foreach (PieceWork pw in activePieces.Values)
            {
                if (pw.Verifying || havePieces[pw.Index]) continue;
                if (pw.Index >= peer.HasPiece.Length || !peer.HasPiece[pw.Index]) continue;

                for (int b = 0; b < pw.NumBlocks; b++)
                {
                    if (pw.HaveBlock[b]) continue;
                    long key = MakeKey(pw.Index, b);
                    if (!peer.InFlightKeys.Contains(key))
                    {
                        int off = b * BlockSize;
                        int len = (int)Math.Min(BlockSize, pw.PieceSize - off);
                        return new[] { pw.Index, off, len };
                    }
                }
            }

            return null;
        }

        void OnBlockReceived(TorrentPeer peer, int pieceIndex, int begin, byte[] block)
        {
            _ = ProcessBlockAsync(peer, pieceIndex, begin, block);
        }

        async Task ProcessBlockAsync(TorrentPeer peer, int pieceIndex, int begin, byte[] block)
        {
            CancellationToken ct = cts.Token;
            if (ct.IsCancellationRequested || meta == null || storage == null) return;
            if (pieceIndex < 0 || pieceIndex >= meta.PieceCount || begin < 0 || begin % BlockSize != 0) return;

            int blockIdx = begin / BlockSize;
            long key = MakeKey(pieceIndex, blockIdx);
            bool shouldWrite = false;

            lock (stateLock)
            {
                peer.InFlightKeys.Remove(key);
                peer.InFlightTimes.Remove(key);
                PieceWork pw;
                if (!havePieces[pieceIndex] && activePieces.TryGetValue(pieceIndex, out pw) && !pw.Verifying)
                {
                    if (blockIdx >= 0 && blockIdx < pw.NumBlocks && !pw.HaveBlock[blockIdx])
                    {
                        long expectedLen = Math.Min(BlockSize, pw.PieceSize - begin);
                        if (block.Length == expectedLen) shouldWrite = true;
                    }
                }
            }

            if (shouldWrite)
            {
                await mgr.Limiter.WaitAsync(block.Length, ct).ConfigureAwait(false);
                long globalOffset = (long)pieceIndex * meta.PieceLength + begin;
                await storage.WriteBlockAsync(globalOffset, block, 0, block.Length, ct).ConfigureAwait(false);

                bool verifyNow = false;
                long pSize = 0;
                bool credited = false;
                List<TorrentPeer> cancelPeers = null;

                lock (stateLock)
                {
                    PieceWork pw;
                    if (!havePieces[pieceIndex] && activePieces.TryGetValue(pieceIndex, out pw) && !pw.Verifying && !pw.HaveBlock[blockIdx])
                    {
                        pw.HaveBlock[blockIdx] = true;
                        pw.HaveCount++;
                        pw.BytesCredited += block.Length;
                        pw.RequestedBy[blockIdx] = null;
                        credited = true;

                        // Cancel duplicate endgame requests on other peers
                        for (int i = 0; i < activePeers.Count; i++)
                        {
                            TorrentPeer other = activePeers[i];
                            if (other != peer && other.InFlightKeys.Remove(key))
                            {
                                other.InFlightTimes.Remove(key);
                                if (cancelPeers == null) cancelPeers = new List<TorrentPeer>();
                                cancelPeers.Add(other);
                            }
                        }

                        if (pw.HaveCount >= pw.NumBlocks)
                        {
                            pw.Verifying = true;
                            verifyNow = true;
                            pSize = pw.PieceSize;
                        }
                    }
                }

                if (credited) CreditSegmentBytes(globalOffset, block.Length);

                if (cancelPeers != null)
                {
                    foreach (TorrentPeer cp in cancelPeers)
                    {
                        try { await cp.SendCancelAsync(pieceIndex, begin, block.Length, ct).ConfigureAwait(false); } catch { }
                    }
                }

                if (verifyNow)
                {
                    await VerifyAndFinalizePieceAsync(pieceIndex, pSize, ct).ConfigureAwait(false);
                }
            }

            await SchedulePeerRequestsAsync(peer, ct).ConfigureAwait(false);
        }

        async Task VerifyAndFinalizePieceAsync(int pieceIndex, long pSize, CancellationToken ct)
        {
            long offset = (long)pieceIndex * meta.PieceLength;
            byte[] pieceData = await storage.ReadRangeAsync(offset, (int)pSize, ct).ConfigureAwait(false);
            bool ok = meta.VerifyPiece(pieceIndex, pieceData, pieceData.Length);

            if (ok)
            {
                bool allDone;
                List<TorrentPeer> peersSnap;
                lock (stateLock)
                {
                    havePieces[pieceIndex] = true;
                    activePieces.Remove(pieceIndex);
                    item.TorrentBitfield = EncodeBitfield(havePieces);
                    allDone = AllPiecesComplete();
                    peersSnap = new List<TorrentPeer>(activePeers);
                }

                // Broadcast HAVE to peers
                foreach (TorrentPeer p in peersSnap)
                {
                    try { await p.SendHaveAsync(pieceIndex, ct).ConfigureAwait(false); } catch { }
                }

                if (allDone && completeTcs != null)
                    completeTcs.TrySetResult(true);
            }
            else
            {
                // Corrupt piece: roll back credited bytes and re-queue
                long rollback = 0;
                List<TorrentPeer> peersSnap;
                lock (stateLock)
                {
                    PieceWork pw;
                    if (activePieces.TryGetValue(pieceIndex, out pw))
                    {
                        rollback = pw.BytesCredited;
                        activePieces.Remove(pieceIndex);
                    }
                    peersSnap = new List<TorrentPeer>(activePeers);
                }
                if (rollback > 0) RollbackSegmentBytes(offset, rollback);

                foreach (TorrentPeer p in peersSnap)
                    _ = SchedulePeerRequestsAsync(p, ct);
            }
        }

        void OnBlockRequested(TorrentPeer peer, int pieceIndex, int begin, int length)
        {
            _ = ServeBlockAsync(peer, pieceIndex, begin, length);
        }

        async Task ServeBlockAsync(TorrentPeer peer, int pieceIndex, int begin, int length)
        {
            CancellationToken ct = cts.Token;
            if (ct.IsCancellationRequested || meta == null || storage == null) return;
            bool has;
            lock (stateLock)
            {
                has = pieceIndex >= 0 && pieceIndex < havePieces.Length && havePieces[pieceIndex];
            }
            if (!has) return;
            long pSize = meta.GetPieceSize(pieceIndex);
            if (begin < 0 || begin + length > pSize) return;

            try
            {
                byte[] buf = await storage.ReadRangeAsync((long)pieceIndex * meta.PieceLength + begin, length, ct).ConfigureAwait(false);
                await peer.SendPieceBlockAsync(pieceIndex, begin, buf, ct).ConfigureAwait(false);
                Interlocked.Add(ref totalUploaded, length);
            }
            catch { }
        }

        async Task MaintenanceLoopAsync(CancellationToken ct)
        {
            while (!ct.IsCancellationRequested)
            {
                try { await Task.Delay(3000, ct).ConfigureAwait(false); }
                catch (OperationCanceledException) { return; }

                List<TorrentPeer> toKick = new List<TorrentPeer>();
                List<TorrentPeer> toSchedule = new List<TorrentPeer>();

                lock (stateLock)
                {
                    DateTime now = DateTime.UtcNow;
                    int donePieces = 0;
                    for (int i = 0; i < havePieces.Length; i++) if (havePieces[i]) donePieces++;
                    item.StatusDetail = "Peers: " + activePeers.Count + "  |  Pieces: " + donePieces + "/" + meta.PieceCount;

                    // Clear timed-out block requests (> 12 s)
                    foreach (PieceWork pw in activePieces.Values)
                    {
                        if (pw.Verifying) continue;
                        for (int b = 0; b < pw.NumBlocks; b++)
                        {
                            if (!pw.HaveBlock[b] && pw.RequestedBy[b] != null && (now - pw.RequestedAt[b]).TotalSeconds > 12)
                            {
                                TorrentPeer stalePeer = pw.RequestedBy[b];
                                long key = MakeKey(pw.Index, b);
                                stalePeer.InFlightKeys.Remove(key);
                                stalePeer.InFlightTimes.Remove(key);
                                pw.RequestedBy[b] = null;
                            }
                        }
                    }

                    foreach (TorrentPeer p in activePeers)
                    {
                        if ((now - p.LastActivity).TotalSeconds > 60) toKick.Add(p);
                        else if (!p.PeerChoking && p.InFlightKeys.Count < MaxPipelinePerPeer) toSchedule.Add(p);
                    }
                }

                foreach (TorrentPeer p in toKick) { try { p.Dispose(); } catch { } }
                foreach (TorrentPeer p in toSchedule) { _ = SchedulePeerRequestsAsync(p, ct); }
            }
        }

        void ReleasePeerRequestsLocked(TorrentPeer peer)
        {
            foreach (long key in peer.InFlightKeys)
            {
                int pIdx = (int)(key >> 32);
                int bIdx = (int)(key & 0xFFFFFFFFL);
                PieceWork pw;
                if (activePieces.TryGetValue(pIdx, out pw) && bIdx >= 0 && bIdx < pw.NumBlocks && pw.RequestedBy[bIdx] == peer)
                    pw.RequestedBy[bIdx] = null;
            }
            peer.InFlightKeys.Clear();
            peer.InFlightTimes.Clear();
        }

        void CloseAllPeers()
        {
            List<TorrentPeer> snap;
            lock (stateLock) { snap = new List<TorrentPeer>(activePeers); activePeers.Clear(); }
            foreach (TorrentPeer p in snap) { try { p.Dispose(); } catch { } }
        }

        // ------------------------------------------------------------------ segment accounting

        void CreditSegmentBytes(long globalOffset, long count)
        {
            for (int i = 0; i < segRanges.Count; i++)
            {
                SegmentRange sr = segRanges[i];
                if (globalOffset >= sr.Start && globalOffset <= sr.End)
                {
                    lock (sr.Seg)
                    {
                        long maxCap = sr.Seg.End - sr.Seg.Start + 1;
                        sr.Seg.Downloaded = Math.Min(maxCap, sr.Seg.Downloaded + count);
                    }
                    return;
                }
            }
        }

        void RollbackSegmentBytes(long globalOffset, long count)
        {
            for (int i = 0; i < segRanges.Count; i++)
            {
                SegmentRange sr = segRanges[i];
                if (globalOffset >= sr.Start && globalOffset <= sr.End)
                {
                    lock (sr.Seg)
                    {
                        sr.Seg.Downloaded = Math.Max(0, sr.Seg.Downloaded - count);
                    }
                    return;
                }
            }
        }

        static long MakeKey(int piece, int block)
        {
            return ((long)piece << 32) | (uint)block;
        }

        static string EncodeBitfield(bool[] bits)
        {
            var bytes = new byte[(bits.Length + 7) / 8];
            for (int i = 0; i < bits.Length; i++)
                if (bits[i]) bytes[i / 8] |= (byte)(1 << (i % 8));
            return Convert.ToBase64String(bytes);
        }

        static bool[] DecodeBitfield(string b64, int pieceCount)
        {
            var bits = new bool[pieceCount];
            if (string.IsNullOrEmpty(b64)) return bits;
            try
            {
                byte[] bytes = Convert.FromBase64String(b64);
                for (int i = 0; i < pieceCount && (i / 8) < bytes.Length; i++)
                    bits[i] = (bytes[i / 8] & (1 << (i % 8))) != 0;
            }
            catch { }
            return bits;
        }

        static async Task IgnoreErrors(Task t)
        {
            try { await t.ConfigureAwait(false); } catch { }
        }
    }
}
