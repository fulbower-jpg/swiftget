using System;
using System.Collections.Generic;
using System.IO;
using System.Net;
using System.Net.Sockets;
using System.Text;
using System.Threading;
using System.Threading.Tasks;

namespace SwiftGet
{
    public class TorrentPeer : IDisposable
    {
        public readonly IPEndPoint EndPoint;
        readonly byte[] infoHash;
        readonly byte[] ourPeerId;
        readonly int pieceCountHint;
        readonly SemaphoreSlim sendLock = new SemaphoreSlim(1, 1);

        TcpClient client;
        NetworkStream stream;
        bool disposed;

        public bool[] HasPiece;
        public bool PeerChoking = true;
        public bool PeerInterested;
        public bool AmInterested;
        public bool AmChoking = true;
        public bool SupportsExtension;
        public int PeerUtMetadataId;
        public int PeerUtPexId;
        public int PeerMetadataSize;
        public DateTime LastActivity = DateTime.UtcNow;

        // Tracked by TorrentJob under stateLock
        public readonly HashSet<long> InFlightKeys = new HashSet<long>();
        public readonly Dictionary<long, DateTime> InFlightTimes = new Dictionary<long, DateTime>();
        public readonly HashSet<int> MetaInFlight = new HashSet<int>();

        public TorrentPeer(IPEndPoint ep, byte[] infoHash, byte[] ourPeerId, int pieceCountHint)
        {
            EndPoint = ep;
            this.infoHash = infoHash;
            this.ourPeerId = ourPeerId;
            this.pieceCountHint = pieceCountHint;
            HasPiece = pieceCountHint > 0 ? new bool[pieceCountHint] : new bool[0];
        }

        public void EnsurePieceArraySize(int count)
        {
            if (HasPiece.Length < count)
            {
                var next = new bool[count];
                Array.Copy(HasPiece, next, HasPiece.Length);
                HasPiece = next;
            }
        }

        public async Task ConnectOutboundAsync(int metadataSizeKnown, CancellationToken ct)
        {
            client = new TcpClient(EndPoint.AddressFamily);
            using (ct.Register(() => { try { client.Close(); } catch { } }))
            {
                Task conn = client.ConnectAsync(EndPoint.Address, EndPoint.Port);
                Task timeout = Task.Delay(8000, ct);
                Task done = await Task.WhenAny(conn, timeout).ConfigureAwait(false);
                if (done != conn) throw new TimeoutException("Peer connect timeout.");
                await conn.ConfigureAwait(false);

                stream = client.GetStream();
                await PerformHandshakeAsync(metadataSizeKnown, ct).ConfigureAwait(false);
            }
        }

        public async Task AcceptInboundAsync(TcpClient accepted, int metadataSizeKnown, CancellationToken ct)
        {
            client = accepted;
            stream = client.GetStream();
            await PerformHandshakeAsync(metadataSizeKnown, ct).ConfigureAwait(false);
        }

        async Task PerformHandshakeAsync(int metadataSizeKnown, CancellationToken ct)
        {
            byte[] hs = new byte[68];
            hs[0] = 19;
            Encoding.ASCII.GetBytes("BitTorrent protocol", 0, 19, hs, 1);
            hs[25] = 0x10; // BEP 10 Extension Protocol
            hs[27] = 0x01; // BEP 5 DHT
            Buffer.BlockCopy(infoHash, 0, hs, 28, 20);
            Buffer.BlockCopy(ourPeerId, 0, hs, 48, 20);

            await SendRawAsync(hs, ct).ConfigureAwait(false);

            byte[] reply = await ReadExactAsync(68, 12000, ct).ConfigureAwait(false);
            if (reply == null || reply[0] != 19) throw new IOException("Invalid BitTorrent handshake.");
            string proto = Encoding.ASCII.GetString(reply, 1, 19);
            if (proto != "BitTorrent protocol") throw new IOException("Bad protocol string.");
            for (int i = 0; i < 20; i++)
                if (reply[28 + i] != infoHash[i]) throw new IOException("InfoHash mismatch.");

            // Check not connecting to ourselves
            bool sameId = true;
            for (int i = 0; i < 20; i++)
                if (reply[48 + i] != ourPeerId[i]) { sameId = false; break; }
            if (sameId) throw new IOException("Connected to self.");

            SupportsExtension = (reply[25] & 0x10) != 0;
            LastActivity = DateTime.UtcNow;

            if (SupportsExtension)
                await SendExtendedHandshakeAsync(metadataSizeKnown, ct).ConfigureAwait(false);
        }

        public async Task ReadLoopAsync(
            Action<TorrentPeer> onExtHandshake,
            Action<TorrentPeer, int, int, byte[]> onMetadataPiece,
            Action<TorrentPeer, int> onMetadataRequest,
            Action<IPEndPoint> onPexPeer,
            Action<TorrentPeer> onStateChanged,
            Action<TorrentPeer, int, int, byte[]> onBlock,
            Action<TorrentPeer, int, int, int> onBlockRequest,
            CancellationToken ct)
        {
            using (ct.Register(() => { try { client.Close(); } catch { } }))
            {
                while (!ct.IsCancellationRequested && !disposed)
                {
                    byte[] lenBuf = await ReadExactAsync(4, 90000, ct).ConfigureAwait(false);
                    if (lenBuf == null) break;
                    int len = TorrentTracker.ReadInt32BE(lenBuf, 0);
                    LastActivity = DateTime.UtcNow;

                    if (len == 0) continue; // keep-alive
                    if (len < 0 || len > 4 * 1024 * 1024) throw new IOException("Invalid peer message length: " + len);

                    byte[] payload = await ReadExactAsync(len, 30000, ct).ConfigureAwait(false);
                    if (payload == null) break;
                    LastActivity = DateTime.UtcNow;

                    byte msgId = payload[0];
                    switch (msgId)
                    {
                        case 0: // choke
                            PeerChoking = true;
                            onStateChanged(this);
                            break;

                        case 1: // unchoke
                            PeerChoking = false;
                            onStateChanged(this);
                            break;

                        case 2: // interested
                            PeerInterested = true;
                            break;

                        case 3: // not interested
                            PeerInterested = false;
                            break;

                        case 4: // have
                            if (payload.Length >= 5)
                            {
                                int idx = TorrentTracker.ReadInt32BE(payload, 1);
                                if (idx >= 0)
                                {
                                    EnsurePieceArraySize(Math.Max(HasPiece.Length, idx + 1));
                                    HasPiece[idx] = true;
                                    onStateChanged(this);
                                }
                            }
                            break;

                        case 5: // bitfield
                            {
                                int byteLen = payload.Length - 1;
                                int bitCount = Math.Max(HasPiece.Length, byteLen * 8);
                                EnsurePieceArraySize(bitCount);
                                for (int i = 0; i < byteLen; i++)
                                {
                                    byte b = payload[1 + i];
                                    for (int bit = 0; bit < 8; bit++)
                                    {
                                        int p = i * 8 + bit;
                                        if (p < HasPiece.Length && (b & (0x80 >> bit)) != 0)
                                            HasPiece[p] = true;
                                    }
                                }
                                onStateChanged(this);
                            }
                            break;

                        case 6: // request
                            if (payload.Length >= 13 && !AmChoking)
                            {
                                int idx = TorrentTracker.ReadInt32BE(payload, 1);
                                int begin = TorrentTracker.ReadInt32BE(payload, 5);
                                int rlen = TorrentTracker.ReadInt32BE(payload, 9);
                                if (rlen > 0 && rlen <= 32768)
                                    onBlockRequest(this, idx, begin, rlen);
                            }
                            break;

                        case 7: // piece
                            if (payload.Length > 9)
                            {
                                int idx = TorrentTracker.ReadInt32BE(payload, 1);
                                int begin = TorrentTracker.ReadInt32BE(payload, 5);
                                var block = new byte[payload.Length - 9];
                                Buffer.BlockCopy(payload, 9, block, 0, block.Length);
                                onBlock(this, idx, begin, block);
                            }
                            break;

                        case 20: // extended (BEP 10)
                            if (payload.Length >= 2)
                                HandleExtended(payload, onExtHandshake, onMetadataPiece, onMetadataRequest, onPexPeer);
                            break;
                    }
                }
            }
        }

        void HandleExtended(
            byte[] payload,
            Action<TorrentPeer> onExtHandshake,
            Action<TorrentPeer, int, int, byte[]> onMetadataPiece,
            Action<TorrentPeer, int> onMetadataRequest,
            Action<IPEndPoint> onPexPeer)
        {
            byte extId = payload[1];
            if (payload.Length <= 2) return;

            if (extId == 0)
            {
                var dict = Bencode.AsDict(Bencode.Decode(payload, 2, payload.Length - 2));
                if (dict == null) return;
                var m = Bencode.AsDict(dict.ContainsKey("m") ? dict["m"] : null);
                if (m != null)
                {
                    PeerUtMetadataId = (int)Bencode.GetLong(m, "ut_metadata", 0);
                    PeerUtPexId = (int)Bencode.GetLong(m, "ut_pex", 0);
                }
                int msize = (int)Bencode.GetLong(dict, "metadata_size", 0);
                if (msize > 0) PeerMetadataSize = msize;
                onExtHandshake(this);
            }
            else if (extId == 1) // our local ID for ut_metadata
            {
                int consumed;
                var dict = Bencode.AsDict(Bencode.DecodePrefix(payload, 2, payload.Length - 2, out consumed));
                if (dict == null) return;
                long msgType = Bencode.GetLong(dict, "msg_type", -1);
                int piece = (int)Bencode.GetLong(dict, "piece", -1);
                if (msgType == 1 && piece >= 0) // data
                {
                    int totalSize = (int)Bencode.GetLong(dict, "total_size", PeerMetadataSize);
                    int dataOff = 2 + consumed;
                    int dataLen = payload.Length - dataOff;
                    if (dataLen > 0)
                    {
                        var data = new byte[dataLen];
                        Buffer.BlockCopy(payload, dataOff, data, 0, dataLen);
                        onMetadataPiece(this, piece, totalSize, data);
                    }
                }
                else if (msgType == 0 && piece >= 0) // request
                {
                    onMetadataRequest(this, piece);
                }
            }
            else if (extId == 2) // our local ID for ut_pex
            {
                var dict = Bencode.AsDict(Bencode.Decode(payload, 2, payload.Length - 2));
                if (dict == null) return;
                var peers = new List<IPEndPoint>();
                byte[] added = Bencode.GetBytes(dict, "added");
                if (added != null) TorrentTracker.ParseCompactPeers4(added, 0, added.Length, peers);
                byte[] added6 = Bencode.GetBytes(dict, "added6");
                if (added6 != null) TorrentTracker.ParseCompactPeers6(added6, 0, added6.Length, peers);
                foreach (IPEndPoint ep in peers) onPexPeer(ep);
            }
        }

        // ------------------------------------------------------------------ outbound messages

        public Task SendInterestedAsync(bool interested, CancellationToken ct)
        {
            AmInterested = interested;
            return SendSimpleAsync((byte)(interested ? 2 : 3), ct);
        }

        public Task SendUnchokeAsync(CancellationToken ct)
        {
            AmChoking = false;
            return SendSimpleAsync(1, ct);
        }

        public Task SendHaveAsync(int pieceIndex, CancellationToken ct)
        {
            var pkt = new byte[9];
            TorrentTracker.WriteInt32BE(pkt, 0, 5);
            pkt[4] = 4;
            TorrentTracker.WriteInt32BE(pkt, 5, pieceIndex);
            return SendRawAsync(pkt, ct);
        }

        public Task SendBitfieldAsync(bool[] havePieces, CancellationToken ct)
        {
            if (havePieces == null || havePieces.Length == 0) return Task.CompletedTask;
            bool any = false;
            for (int i = 0; i < havePieces.Length; i++) if (havePieces[i]) { any = true; break; }
            if (!any) return Task.CompletedTask;

            int byteLen = (havePieces.Length + 7) / 8;
            var pkt = new byte[5 + byteLen];
            TorrentTracker.WriteInt32BE(pkt, 0, 1 + byteLen);
            pkt[4] = 5;
            for (int i = 0; i < havePieces.Length; i++)
            {
                if (havePieces[i]) pkt[5 + (i / 8)] |= (byte)(0x80 >> (i % 8));
            }
            return SendRawAsync(pkt, ct);
        }

        public Task SendRequestAsync(int pieceIndex, int begin, int length, CancellationToken ct)
        {
            var pkt = new byte[17];
            TorrentTracker.WriteInt32BE(pkt, 0, 13);
            pkt[4] = 6;
            TorrentTracker.WriteInt32BE(pkt, 5, pieceIndex);
            TorrentTracker.WriteInt32BE(pkt, 9, begin);
            TorrentTracker.WriteInt32BE(pkt, 13, length);
            return SendRawAsync(pkt, ct);
        }

        public Task SendCancelAsync(int pieceIndex, int begin, int length, CancellationToken ct)
        {
            var pkt = new byte[17];
            TorrentTracker.WriteInt32BE(pkt, 0, 13);
            pkt[4] = 8;
            TorrentTracker.WriteInt32BE(pkt, 5, pieceIndex);
            TorrentTracker.WriteInt32BE(pkt, 9, begin);
            TorrentTracker.WriteInt32BE(pkt, 13, length);
            return SendRawAsync(pkt, ct);
        }

        public Task SendPieceBlockAsync(int pieceIndex, int begin, byte[] block, CancellationToken ct)
        {
            var pkt = new byte[13 + block.Length];
            TorrentTracker.WriteInt32BE(pkt, 0, 9 + block.Length);
            pkt[4] = 7;
            TorrentTracker.WriteInt32BE(pkt, 5, pieceIndex);
            TorrentTracker.WriteInt32BE(pkt, 9, begin);
            Buffer.BlockCopy(block, 0, pkt, 13, block.Length);
            return SendRawAsync(pkt, ct);
        }

        public Task SendExtendedHandshakeAsync(int metadataSizeKnown, CancellationToken ct)
        {
            var m = new Dictionary<string, object>
            {
                { "ut_metadata", 1L },
                { "ut_pex", 2L }
            };
            var root = new Dictionary<string, object>
            {
                { "m", m },
                { "v", "SwiftGet 1.0" },
                { "reqq", 250L }
            };
            if (metadataSizeKnown > 0) root["metadata_size"] = (long)metadataSizeKnown;
            byte[] body = Bencode.Encode(root);
            return SendExtendedRawAsync(0, body, null, 0, 0, ct);
        }

        public Task SendMetadataRequestAsync(int piece, CancellationToken ct)
        {
            if (PeerUtMetadataId <= 0) return Task.CompletedTask;
            var d = new Dictionary<string, object>
            {
                { "msg_type", 0L },
                { "piece", (long)piece }
            };
            return SendExtendedRawAsync((byte)PeerUtMetadataId, Bencode.Encode(d), null, 0, 0, ct);
        }

        public Task SendMetadataDataAsync(int piece, byte[] rawInfo, CancellationToken ct)
        {
            if (PeerUtMetadataId <= 0 || rawInfo == null) return Task.CompletedTask;
            int off = piece * 16384;
            if (off >= rawInfo.Length) return Task.CompletedTask;
            int len = Math.Min(16384, rawInfo.Length - off);
            var d = new Dictionary<string, object>
            {
                { "msg_type", 1L },
                { "piece", (long)piece },
                { "total_size", (long)rawInfo.Length }
            };
            return SendExtendedRawAsync((byte)PeerUtMetadataId, Bencode.Encode(d), rawInfo, off, len, ct);
        }

        Task SendExtendedRawAsync(byte extId, byte[] header, byte[] tail, int tailOff, int tailLen, CancellationToken ct)
        {
            int total = 2 + header.Length + tailLen;
            var pkt = new byte[4 + total];
            TorrentTracker.WriteInt32BE(pkt, 0, total);
            pkt[4] = 20;
            pkt[5] = extId;
            Buffer.BlockCopy(header, 0, pkt, 6, header.Length);
            if (tail != null && tailLen > 0)
                Buffer.BlockCopy(tail, tailOff, pkt, 6 + header.Length, tailLen);
            return SendRawAsync(pkt, ct);
        }

        Task SendSimpleAsync(byte id, CancellationToken ct)
        {
            var pkt = new byte[5];
            TorrentTracker.WriteInt32BE(pkt, 0, 1);
            pkt[4] = id;
            return SendRawAsync(pkt, ct);
        }

        async Task SendRawAsync(byte[] data, CancellationToken ct)
        {
            if (disposed || stream == null) return;
            await sendLock.WaitAsync(ct).ConfigureAwait(false);
            try
            {
                if (disposed || stream == null) return;
                await stream.WriteAsync(data, 0, data.Length, ct).ConfigureAwait(false);
            }
            finally
            {
                sendLock.Release();
            }
        }

        async Task<byte[]> ReadExactAsync(int count, int timeoutMs, CancellationToken ct)
        {
            var buf = new byte[count];
            int got = 0;
            while (got < count)
            {
                using (var readCts = CancellationTokenSource.CreateLinkedTokenSource(ct))
                {
                    readCts.CancelAfter(timeoutMs);
                    using (readCts.Token.Register(() => { try { client.Close(); } catch { } }))
                    {
                        int n = await stream.ReadAsync(buf, got, count - got, readCts.Token).ConfigureAwait(false);
                        if (n <= 0) return null;
                        got += n;
                    }
                }
            }
            return buf;
        }

        public void Dispose()
        {
            if (disposed) return;
            disposed = true;
            try { if (stream != null) stream.Dispose(); } catch { }
            try { if (client != null) client.Dispose(); } catch { }
            try { sendLock.Dispose(); } catch { }
        }
    }
}
