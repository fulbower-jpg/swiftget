using System;
using System.Collections.Generic;
using System.Net;
using System.Net.Sockets;
using System.Security.Cryptography;
using System.Text;
using System.Threading;
using System.Threading.Tasks;

namespace SwiftGet
{
    /// <summary>
    /// Minimal Mainline BitTorrent DHT client (BEP 5) used to discover peers for magnet links and trackerless torrents.
    /// </summary>
    public class TorrentDht
    {
        static readonly string[] DefaultRouters =
        {
            "router.bittorrent.com:6881",
            "dht.transmissionbt.com:6881",
            "router.utorrent.com:6881",
            "dht.aelitis.com:6881"
        };

        class DhtNode
        {
            public byte[] Id;
            public IPEndPoint EndPoint;
            public bool Queried;
            public byte[] Distance;
        }

        readonly byte[] infoHash;
        readonly byte[] nodeId;
        readonly int listenPort;
        readonly IPEndPoint[] customBootstrap;
        readonly Action<IPEndPoint> onPeer;

        public TorrentDht(byte[] infoHash, int listenPort, Action<IPEndPoint> onPeer, IPEndPoint[] customBootstrap = null)
        {
            this.infoHash = infoHash;
            this.listenPort = listenPort;
            this.onPeer = onPeer;
            this.customBootstrap = customBootstrap;
            nodeId = new byte[20];
            using (var rng = RandomNumberGenerator.Create()) rng.GetBytes(nodeId);
        }

        public async Task RunAsync(CancellationToken ct)
        {
            while (!ct.IsCancellationRequested)
            {
                try
                {
                    await SearchOnceAsync(ct).ConfigureAwait(false);
                }
                catch (OperationCanceledException) { return; }
                catch { }

                try { await Task.Delay(25000, ct).ConfigureAwait(false); }
                catch (OperationCanceledException) { return; }
            }
        }

        async Task SearchOnceAsync(CancellationToken ct)
        {
            var nodes = new Dictionary<string, DhtNode>();
            var bootstrap = new List<IPEndPoint>();
            if (customBootstrap != null && customBootstrap.Length > 0)
            {
                bootstrap.AddRange(customBootstrap);
            }
            else
            {
                foreach (string r in DefaultRouters)
                {
                    int c = r.LastIndexOf(':');
                    string host = r.Substring(0, c);
                    int port = int.Parse(r.Substring(c + 1));
                    try
                    {
                        IPAddress[] ips = await Dns.GetHostAddressesAsync(host).ConfigureAwait(false);
                        foreach (IPAddress ip in ips)
                        {
                            if (ip.AddressFamily == AddressFamily.InterNetwork)
                            {
                                bootstrap.Add(new IPEndPoint(ip, port));
                                break;
                            }
                        }
                    }
                    catch { }
                }
            }

            if (bootstrap.Count == 0) return;

            foreach (IPEndPoint ep in bootstrap)
                nodes[ep.ToString()] = new DhtNode { EndPoint = ep, Distance = MaxDistance() };

            using (var udp = new UdpClient(new IPEndPoint(IPAddress.Any, 0)))
            {
                try { udp.Client.IOControl(-1744830452, new byte[] { 0, 0, 0, 0 }, null); } catch { }
                int txCounter = 1;
                var pending = new Dictionary<string, DhtNode>();
                var txDone = new HashSet<string>();

                using (ct.Register(() => { try { udp.Close(); } catch { } }))
                {
                    // Start a receiver task
                    var recvCts = CancellationTokenSource.CreateLinkedTokenSource(ct);
                    Task recvLoop = Task.Run(async () =>
                    {
                        while (!recvCts.IsCancellationRequested)
                        {
                            UdpReceiveResult res;
                            try { res = await udp.ReceiveAsync().ConfigureAwait(false); }
                            catch { break; }

                            try
                            {
                                var dict = Bencode.AsDict(Bencode.Decode(res.Buffer));
                                if (dict == null) continue;
                                string y = Bencode.GetString(dict, "y");
                                if (y != "r") continue;
                                byte[] t = Bencode.GetBytes(dict, "t");
                                string txKey = t != null ? Convert.ToBase64String(t) : "";
                                var rDict = Bencode.AsDict(dict.ContainsKey("r") ? dict["r"] : null);
                                if (rDict == null) continue;

                                lock (pending) { txDone.Add(txKey); }

                                // Peers!
                                List<object> vals = Bencode.AsList(rDict.ContainsKey("values") ? rDict["values"] : null);
                                if (vals != null)
                                {
                                    var found = new List<IPEndPoint>();
                                    foreach (object vo in vals)
                                    {
                                        byte[] vb = vo as byte[];
                                        if (vb != null && vb.Length == 6)
                                            TorrentTracker.ParseCompactPeers4(vb, 0, 6, found);
                                    }
                                    foreach (IPEndPoint p in found)
                                    {
                                        try { onPeer(p); } catch { }
                                    }
                                }

                                // Closer nodes!
                                byte[] compactNodes = Bencode.GetBytes(rDict, "nodes");
                                if (compactNodes != null)
                                {
                                    lock (nodes)
                                    {
                                        for (int i = 0; i + 26 <= compactNodes.Length; i += 26)
                                        {
                                            var nid = new byte[20];
                                            Buffer.BlockCopy(compactNodes, i, nid, 0, 20);
                                            int p = (compactNodes[i + 24] << 8) | compactNodes[i + 25];
                                            if (p <= 0) continue;
                                            var ip = new IPAddress(new[] { compactNodes[i + 20], compactNodes[i + 21], compactNodes[i + 22], compactNodes[i + 23] });
                                            var nep = new IPEndPoint(ip, p);
                                            string k = nep.ToString();
                                            if (!nodes.ContainsKey(k) && nodes.Count < 400)
                                            {
                                                nodes[k] = new DhtNode
                                                {
                                                    Id = nid,
                                                    EndPoint = nep,
                                                    Distance = XorDistance(nid, infoHash)
                                                };
                                            }
                                        }
                                    }
                                }

                                // Announce ourselves if we got a write token and have a valid listening port
                                byte[] token = Bencode.GetBytes(rDict, "token");
                                if (token != null && token.Length > 0 && listenPort > 0)
                                {
                                    byte[] ann = BuildAnnouncePeer(nodeId, infoHash, listenPort, token);
                                    try { await udp.SendAsync(ann, ann.Length, res.RemoteEndPoint).ConfigureAwait(false); } catch { }
                                }
                            }
                            catch { }
                        }
                    });

                    // Run up to 8 iterative waves of get_peers
                    for (int wave = 0; wave < 8 && !ct.IsCancellationRequested; wave++)
                    {
                        List<DhtNode> batch;
                        lock (nodes)
                        {
                            var candidates = new List<DhtNode>();
                            foreach (DhtNode n in nodes.Values)
                                if (!n.Queried) candidates.Add(n);
                            candidates.Sort((a, b) => CompareDist(a.Distance, b.Distance));
                            int take = Math.Min(8, candidates.Count);
                            batch = candidates.GetRange(0, take);
                            foreach (DhtNode n in batch) n.Queried = true;
                        }
                        if (batch.Count == 0) break;

                        foreach (DhtNode n in batch)
                        {
                            byte[] tx = BitConverter.GetBytes(txCounter++);
                            byte[] pkt = BuildGetPeers(tx, nodeId, infoHash);
                            try { await udp.SendAsync(pkt, pkt.Length, n.EndPoint).ConfigureAwait(false); } catch { }
                        }

                        try { await Task.Delay(1200, ct).ConfigureAwait(false); }
                        catch (OperationCanceledException) { break; }
                    }

                    recvCts.Cancel();
                    try { udp.Close(); } catch { }
                    try { await recvLoop.ConfigureAwait(false); } catch { }
                }
            }
        }

        static byte[] BuildGetPeers(byte[] tx, byte[] id, byte[] target)
        {
            var args = new Dictionary<string, object>
            {
                { "id", id },
                { "info_hash", target }
            };
            var msg = new Dictionary<string, object>
            {
                { "t", tx },
                { "y", "q" },
                { "q", "get_peers" },
                { "a", args }
            };
            return Bencode.Encode(msg);
        }

        static byte[] BuildAnnouncePeer(byte[] id, byte[] target, int port, byte[] token)
        {
            var args = new Dictionary<string, object>
            {
                { "id", id },
                { "implied_port", 0L },
                { "info_hash", target },
                { "port", (long)port },
                { "token", token }
            };
            var msg = new Dictionary<string, object>
            {
                { "t", Encoding.ASCII.GetBytes("an") },
                { "y", "q" },
                { "q", "announce_peer" },
                { "a", args }
            };
            return Bencode.Encode(msg);
        }

        static byte[] XorDistance(byte[] a, byte[] b)
        {
            var d = new byte[20];
            for (int i = 0; i < 20; i++) d[i] = (byte)(a[i] ^ b[i]);
            return d;
        }

        static byte[] MaxDistance()
        {
            var d = new byte[20];
            for (int i = 0; i < 20; i++) d[i] = 0xFF;
            return d;
        }

        static int CompareDist(byte[] a, byte[] b)
        {
            for (int i = 0; i < 20; i++)
            {
                if (a[i] != b[i]) return a[i].CompareTo(b[i]);
            }
            return 0;
        }
    }
}
