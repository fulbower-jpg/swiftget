using System;
using System.Collections.Generic;
using System.IO;
using System.Net;
using System.Net.Sockets;
using System.Text;
using System.Threading;
using System.Threading.Tasks;
using SwiftGet;

namespace SmokeTests
{
    /// <summary>
    /// Local fake BitTorrent infrastructure for offline EngineSmoke tests:
    /// - Builds single-file or multi-file .torrent bytes from deterministic byte data
    /// - Runs a fake BitTorrent seeder (BEP 3 + BEP 10 + BEP 9 ut_metadata)
    /// - Optionally corrupts the first block sent for piece 0 (to test SHA-1 rejection)
    /// - Runs fake HTTP tracker, UDP tracker (BEP 15), and DHT node (BEP 5)
    /// </summary>
    class TestTorrentSwarm : IDisposable
    {
        public byte[] RawData { get; private set; }
        public byte[] TorrentBytes { get; private set; }
        public TorrentMeta Meta { get; private set; }

        readonly TcpListener seederListener;
        readonly TcpListener badPeerListener;
        readonly TcpListener httpTrackerListener;
        readonly UdpClient udpTracker;
        readonly UdpClient dhtNode;
        readonly byte[] seederId = TorrentUtil.NewPeerId();
        readonly byte[] badPeerId = TorrentUtil.NewPeerId();
        readonly int throttleMsPerBlock;
        volatile bool stopped;
        int corruptSent;

        public int SeederPort { get; private set; }
        public int BadPeerPort { get; private set; }
        public int HttpTrackerPort { get; private set; }
        public int UdpTrackerPort { get; private set; }
        public int DhtPort { get; private set; }

        public string HttpTrackerUrl { get { return "http://127.0.0.1:" + HttpTrackerPort + "/announce"; } }
        public string UdpTrackerUrl { get { return "udp://127.0.0.1:" + UdpTrackerPort + "/announce"; } }

        public TestTorrentSwarm(string name, long[] fileSizes, string[] fileNames, int pieceLength, bool includeBadPeer = false, int throttleMsPerBlock = 0, string trackerKind = "http")
        {
            this.throttleMsPerBlock = throttleMsPerBlock;
            long total = 0;
            foreach (long s in fileSizes) total += s;
            RawData = new byte[total];
            for (long i = 0; i < total; i++) RawData[i] = TestServer.At(i);

            seederListener = new TcpListener(IPAddress.Loopback, 0);
            seederListener.Start();
            SeederPort = ((IPEndPoint)seederListener.LocalEndpoint).Port;

            if (includeBadPeer)
            {
                badPeerListener = new TcpListener(IPAddress.Loopback, 0);
                badPeerListener.Start();
                BadPeerPort = ((IPEndPoint)badPeerListener.LocalEndpoint).Port;
            }

            httpTrackerListener = new TcpListener(IPAddress.Loopback, 0);
            httpTrackerListener.Start();
            HttpTrackerPort = ((IPEndPoint)httpTrackerListener.LocalEndpoint).Port;

            udpTracker = new UdpClient(new IPEndPoint(IPAddress.Loopback, 0));
            UdpTrackerPort = ((IPEndPoint)udpTracker.Client.LocalEndPoint).Port;

            dhtNode = new UdpClient(new IPEndPoint(IPAddress.Loopback, 0));
            DhtPort = ((IPEndPoint)dhtNode.Client.LocalEndPoint).Port;

            // Build .torrent
            int pieceCount = (int)((total + pieceLength - 1) / pieceLength);
            var pieces = new byte[pieceCount * 20];
            for (int p = 0; p < pieceCount; p++)
            {
                int off = p * pieceLength;
                int len = (int)Math.Min(pieceLength, total - off);
                byte[] h = TorrentUtil.Sha1(RawData, off, len);
                Buffer.BlockCopy(h, 0, pieces, p * 20, 20);
            }

            var info = new Dictionary<string, object>
            {
                { "name", name },
                { "piece length", (long)pieceLength },
                { "pieces", pieces }
            };
            if (fileSizes.Length == 1 && fileNames == null)
            {
                info["length"] = fileSizes[0];
            }
            else
            {
                var fl = new List<object>();
                for (int i = 0; i < fileSizes.Length; i++)
                {
                    var pathParts = new List<object>();
                    foreach (string seg in fileNames[i].Split('/')) pathParts.Add(seg);
                    fl.Add(new Dictionary<string, object>
                    {
                        { "length", fileSizes[i] },
                        { "path", pathParts }
                    });
                }
                info["files"] = fl;
            }

            string ann = trackerKind == "udp" ? UdpTrackerUrl : HttpTrackerUrl;
            var root = new Dictionary<string, object>
            {
                { "announce", ann },
                { "info", info }
            };
            TorrentBytes = Bencode.Encode(root);
            Meta = TorrentMeta.ParseTorrentBytes(TorrentBytes);

            Task.Run(new Func<Task>(() => AcceptPeersLoop(seederListener, seederId, false)));
            if (badPeerListener != null)
                Task.Run(new Func<Task>(() => AcceptPeersLoop(badPeerListener, badPeerId, true)));
            Task.Run(new Func<Task>(HttpTrackerLoop));
            Task.Run(new Func<Task>(UdpTrackerLoop));
            Task.Run(new Func<Task>(DhtLoop));
        }

        async Task AcceptPeersLoop(TcpListener lst, byte[] pid, bool isBad)
        {
            while (!stopped)
            {
                TcpClient c;
                try { c = await lst.AcceptTcpClientAsync().ConfigureAwait(false); }
                catch { return; }
                TcpClient cl = c;
                _ = Task.Run(() => ServePeerAsync(cl, pid, isBad));
            }
        }

        async Task ServePeerAsync(TcpClient c, byte[] pid, bool isBad)
        {
            try
            {
                using (c)
                {
                    NetworkStream ns = c.GetStream();
                    byte[] hsIn = await ReadExactAsync(ns, 68).ConfigureAwait(false);
                    if (hsIn == null) return;

                    byte[] hsOut = new byte[68];
                    hsOut[0] = 19;
                    Encoding.ASCII.GetBytes("BitTorrent protocol", 0, 19, hsOut, 1);
                    hsOut[25] = 0x10; // BEP 10
                    Buffer.BlockCopy(Meta.InfoHash, 0, hsOut, 28, 20);
                    Buffer.BlockCopy(pid, 0, hsOut, 48, 20);
                    await ns.WriteAsync(hsOut, 0, 68).ConfigureAwait(false);

                    // Send extended handshake
                    var extBody = Bencode.Encode(new Dictionary<string, object>
                    {
                        { "m", new Dictionary<string, object> { { "ut_metadata", 1L } } },
                        { "metadata_size", (long)Meta.RawInfoBytes.Length }
                    });
                    await SendMsgAsync(ns, 20, 0, extBody).ConfigureAwait(false);

                    // Send full bitfield (or only piece 0 if bad peer)
                    int bfLen = (Meta.PieceCount + 7) / 8;
                    byte[] bf = new byte[bfLen];
                    if (isBad) bf[0] = 0x80;
                    else for (int i = 0; i < Meta.PieceCount; i++) bf[i / 8] |= (byte)(0x80 >> (i % 8));
                    await SendMsgAsync(ns, 5, -1, bf).ConfigureAwait(false);

                    // Unchoke immediately
                    await SendMsgAsync(ns, 1, -1, null).ConfigureAwait(false);

                    int peerUtMetaId = 1;
                    while (!stopped)
                    {
                        byte[] lenBuf = await ReadExactAsync(ns, 4).ConfigureAwait(false);
                        if (lenBuf == null) return;
                        int len = (lenBuf[0] << 24) | (lenBuf[1] << 16) | (lenBuf[2] << 8) | lenBuf[3];
                        if (len == 0) continue;
                        byte[] payload = await ReadExactAsync(ns, len).ConfigureAwait(false);
                        if (payload == null) return;

                        byte id = payload[0];
                        if (id == 6 && payload.Length >= 13) // request
                        {
                            int idx = ReadInt32(payload, 1);
                            int begin = ReadInt32(payload, 5);
                            int rlen = ReadInt32(payload, 9);
                            long off = (long)idx * Meta.PieceLength + begin;
                            if (off + rlen <= RawData.Length)
                            {
                                if (throttleMsPerBlock > 0) await Task.Delay(throttleMsPerBlock).ConfigureAwait(false);
                                var resp = new byte[8 + rlen];
                                WriteInt32(resp, 0, idx);
                                WriteInt32(resp, 4, begin);
                                Buffer.BlockCopy(RawData, (int)off, resp, 8, rlen);
                                if (isBad && idx == 0 && Interlocked.CompareExchange(ref corruptSent, 1, 0) == 0)
                                {
                                    resp[8] ^= 0xFF; // corrupt byte!
                                }
                                await SendMsgAsync(ns, 7, -1, resp).ConfigureAwait(false);
                            }
                        }
                        else if (id == 20 && payload.Length >= 2)
                        {
                            byte extId = payload[1];
                            if (extId == 0)
                            {
                                var d = Bencode.AsDict(Bencode.Decode(payload, 2, payload.Length - 2));
                                var m = Bencode.AsDict(d != null && d.ContainsKey("m") ? d["m"] : null);
                                if (m != null) peerUtMetaId = (int)Bencode.GetLong(m, "ut_metadata", 1);
                            }
                            else if (extId == 1)
                            {
                                var d = Bencode.AsDict(Bencode.Decode(payload, 2, payload.Length - 2));
                                if (d != null && Bencode.GetLong(d, "msg_type", -1) == 0)
                                {
                                    int p = (int)Bencode.GetLong(d, "piece", 0);
                                    int pOff = p * 16384;
                                    if (pOff < Meta.RawInfoBytes.Length)
                                    {
                                        int pLen = Math.Min(16384, Meta.RawInfoBytes.Length - pOff);
                                        byte[] hdr = Bencode.Encode(new Dictionary<string, object>
                                        {
                                            { "msg_type", 1L },
                                            { "piece", (long)p },
                                            { "total_size", (long)Meta.RawInfoBytes.Length }
                                        });
                                        var body = new byte[hdr.Length + pLen];
                                        Buffer.BlockCopy(hdr, 0, body, 0, hdr.Length);
                                        Buffer.BlockCopy(Meta.RawInfoBytes, pOff, body, hdr.Length, pLen);
                                        await SendMsgAsync(ns, 20, peerUtMetaId, body).ConfigureAwait(false);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            catch { }
        }

        async Task HttpTrackerLoop()
        {
            while (!stopped)
            {
                TcpClient c;
                try { c = await httpTrackerListener.AcceptTcpClientAsync().ConfigureAwait(false); }
                catch { return; }
                try
                {
                    using (c)
                    {
                        NetworkStream ns = c.GetStream();
                        var buf = new byte[4096];
                        await ns.ReadAsync(buf, 0, buf.Length).ConfigureAwait(false);
                        byte[] peers = BuildCompactPeers();
                        byte[] body = Bencode.Encode(new Dictionary<string, object>
                        {
                            { "interval", 60L },
                            { "peers", peers }
                        });
                        string hdr = "HTTP/1.1 200 OK\r\nContent-Length: " + body.Length + "\r\nConnection: close\r\n\r\n";
                        byte[] hb = Encoding.ASCII.GetBytes(hdr);
                        await ns.WriteAsync(hb, 0, hb.Length).ConfigureAwait(false);
                        await ns.WriteAsync(body, 0, body.Length).ConfigureAwait(false);
                    }
                }
                catch { }
            }
        }

        async Task UdpTrackerLoop()
        {
            while (!stopped)
            {
                UdpReceiveResult res;
                try { res = await udpTracker.ReceiveAsync().ConfigureAwait(false); }
                catch { return; }
                try
                {
                    byte[] b = res.Buffer;
                    if (b.Length >= 16)
                    {
                        int action = ReadInt32(b, 8);
                        int tx = ReadInt32(b, 12);
                        if (action == 0)
                        {
                            var outBuf = new byte[16];
                            WriteInt32(outBuf, 0, 0);
                            WriteInt32(outBuf, 4, tx);
                            WriteInt32(outBuf, 8, 0x11223344);
                            WriteInt32(outBuf, 12, 0x55667788);
                            await udpTracker.SendAsync(outBuf, outBuf.Length, res.RemoteEndPoint).ConfigureAwait(false);
                        }
                        else if (action == 1 && b.Length >= 98)
                        {
                            byte[] peers = BuildCompactPeers();
                            var outBuf = new byte[20 + peers.Length];
                            WriteInt32(outBuf, 0, 1);
                            WriteInt32(outBuf, 4, tx);
                            WriteInt32(outBuf, 8, 60);
                            WriteInt32(outBuf, 12, 1);
                            WriteInt32(outBuf, 16, 1);
                            Buffer.BlockCopy(peers, 0, outBuf, 20, peers.Length);
                            await udpTracker.SendAsync(outBuf, outBuf.Length, res.RemoteEndPoint).ConfigureAwait(false);
                        }
                    }
                }
                catch { }
            }
        }

        async Task DhtLoop()
        {
            byte[] nid = Encoding.ASCII.GetBytes("12345678901234567890");
            while (!stopped)
            {
                UdpReceiveResult res;
                try { res = await dhtNode.ReceiveAsync().ConfigureAwait(false); }
                catch { return; }
                try
                {
                    var d = Bencode.AsDict(Bencode.Decode(res.Buffer));
                    if (d == null) continue;
                    string q = Bencode.GetString(d, "q");
                    byte[] tx = Bencode.GetBytes(d, "t") ?? new byte[] { 1 };
                    if (q == "get_peers")
                    {
                        byte[] peers = BuildCompactPeers();
                        var values = new List<object>();
                        for (int i = 0; i + 6 <= peers.Length; i += 6)
                        {
                            var one = new byte[6];
                            Buffer.BlockCopy(peers, i, one, 0, 6);
                            values.Add(one);
                        }
                        byte[] reply = Bencode.Encode(new Dictionary<string, object>
                        {
                            { "t", tx },
                            { "y", "r" },
                            { "r", new Dictionary<string, object>
                                {
                                    { "id", nid },
                                    { "token", Encoding.ASCII.GetBytes("tok") },
                                    { "values", values }
                                }
                            }
                        });
                        await dhtNode.SendAsync(reply, reply.Length, res.RemoteEndPoint).ConfigureAwait(false);
                    }
                }
                catch { }
            }
        }

        byte[] BuildCompactPeers()
        {
            var list = new List<byte>();
            if (badPeerListener != null) AddCompactPeer(list, BadPeerPort);
            AddCompactPeer(list, SeederPort);
            return list.ToArray();
        }

        static void AddCompactPeer(List<byte> list, int port)
        {
            list.Add(127); list.Add(0); list.Add(0); list.Add(1);
            list.Add((byte)(port >> 8));
            list.Add((byte)port);
        }

        static async Task SendMsgAsync(NetworkStream ns, byte msgId, int extId, byte[] body)
        {
            int bodyLen = body == null ? 0 : body.Length;
            int total = 1 + (extId >= 0 ? 1 : 0) + bodyLen;
            var pkt = new byte[4 + total];
            WriteInt32(pkt, 0, total);
            pkt[4] = msgId;
            int off = 5;
            if (extId >= 0) pkt[off++] = (byte)extId;
            if (body != null && bodyLen > 0) Buffer.BlockCopy(body, 0, pkt, off, bodyLen);
            await ns.WriteAsync(pkt, 0, pkt.Length).ConfigureAwait(false);
        }

        static async Task<byte[]> ReadExactAsync(NetworkStream ns, int count)
        {
            var buf = new byte[count];
            int got = 0;
            while (got < count)
            {
                int n = await ns.ReadAsync(buf, got, count - got).ConfigureAwait(false);
                if (n <= 0) return null;
                got += n;
            }
            return buf;
        }

        static int ReadInt32(byte[] b, int o) { return (b[o] << 24) | (b[o + 1] << 16) | (b[o + 2] << 8) | b[o + 3]; }
        static void WriteInt32(byte[] b, int o, int v) { b[o] = (byte)(v >> 24); b[o + 1] = (byte)(v >> 16); b[o + 2] = (byte)(v >> 8); b[o + 3] = (byte)v; }

        public void Dispose()
        {
            stopped = true;
            try { seederListener.Stop(); } catch { }
            try { if (badPeerListener != null) badPeerListener.Stop(); } catch { }
            try { httpTrackerListener.Stop(); } catch { }
            try { udpTracker.Close(); } catch { }
            try { dhtNode.Close(); } catch { }
        }
    }
}
