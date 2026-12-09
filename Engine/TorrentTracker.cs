using System;
using System.Collections.Generic;
using System.Net;
using System.Net.Http;
using System.Net.Sockets;
using System.Text;
using System.Threading;
using System.Threading.Tasks;

namespace SwiftGet
{
    public class TrackerResult
    {
        public int IntervalSeconds { get; set; }
        public List<IPEndPoint> Peers { get; set; }
        public string FailureReason { get; set; }

        public TrackerResult()
        {
            IntervalSeconds = 1800;
            Peers = new List<IPEndPoint>();
        }
    }

    public static class TorrentTracker
    {
        public static async Task<TrackerResult> AnnounceAsync(
            HttpClient http,
            string trackerUrl,
            byte[] infoHash,
            byte[] peerId,
            int port,
            long downloaded,
            long left,
            long uploaded,
            string eventName,
            CancellationToken ct)
        {
            Uri uri;
            if (!Uri.TryCreate(trackerUrl, UriKind.Absolute, out uri))
                throw new ArgumentException("Invalid tracker URL: " + trackerUrl);

            if (uri.Scheme == Uri.UriSchemeHttp || uri.Scheme == Uri.UriSchemeHttps)
                return await HttpAnnounceAsync(http, uri, infoHash, peerId, port, downloaded, left, uploaded, eventName, ct).ConfigureAwait(false);

            if (string.Equals(uri.Scheme, "udp", StringComparison.OrdinalIgnoreCase))
                return await UdpAnnounceAsync(uri, infoHash, peerId, port, downloaded, left, uploaded, eventName, ct).ConfigureAwait(false);

            throw new NotSupportedException("Unsupported tracker scheme: " + uri.Scheme);
        }

        static async Task<TrackerResult> HttpAnnounceAsync(
            HttpClient http,
            Uri uri,
            byte[] infoHash,
            byte[] peerId,
            int port,
            long downloaded,
            long left,
            long uploaded,
            string eventName,
            CancellationToken ct)
        {
            var sb = new StringBuilder(uri.AbsoluteUri);
            sb.Append(uri.Query.Length > 0 ? '&' : '?');
            sb.Append("info_hash=").Append(TorrentUtil.UrlEncodeBytes(infoHash));
            sb.Append("&peer_id=").Append(TorrentUtil.UrlEncodeBytes(peerId));
            sb.Append("&port=").Append(port);
            sb.Append("&uploaded=").Append(uploaded);
            sb.Append("&downloaded=").Append(downloaded);
            sb.Append("&left=").Append(Math.Max(0, left));
            sb.Append("&compact=1&numwant=80");
            if (!string.IsNullOrEmpty(eventName))
                sb.Append("&event=").Append(Uri.EscapeDataString(eventName));

            using (var cts = CancellationTokenSource.CreateLinkedTokenSource(ct))
            {
                cts.CancelAfter(12000);
                using (var req = new HttpRequestMessage(HttpMethod.Get, sb.ToString()))
                using (HttpResponseMessage res = await http.SendAsync(req, HttpCompletionOption.ResponseContentRead, cts.Token).ConfigureAwait(false))
                {
                    if (!res.IsSuccessStatusCode)
                        throw new HttpRequestException("Tracker returned " + (int)res.StatusCode);
                    byte[] body = await res.Content.ReadAsByteArrayAsync().ConfigureAwait(false);
                    var dict = Bencode.AsDict(Bencode.Decode(body));
                    if (dict == null) throw new FormatException("Invalid tracker response.");

                    var tr = new TrackerResult();
                    string fail = Bencode.GetString(dict, "failure reason");
                    if (!string.IsNullOrEmpty(fail))
                    {
                        tr.FailureReason = fail;
                        return tr;
                    }
                    long interval = Bencode.GetLong(dict, "interval", 1800);
                    tr.IntervalSeconds = (int)Math.Max(60, Math.Min(7200, interval));

                    object peersObj;
                    if (dict.TryGetValue("peers", out peersObj))
                    {
                        byte[] compact = peersObj as byte[];
                        if (compact != null)
                        {
                            ParseCompactPeers4(compact, 0, compact.Length, tr.Peers);
                        }
                        else
                        {
                            List<object> list = Bencode.AsList(peersObj);
                            if (list != null)
                            {
                                foreach (object po in list)
                                {
                                    var pd = Bencode.AsDict(po);
                                    if (pd == null) continue;
                                    string ipStr = Bencode.GetString(pd, "ip");
                                    int p = (int)Bencode.GetLong(pd, "port", 0);
                                    IPAddress ip;
                                    if (p > 0 && p <= 65535 && IPAddress.TryParse(ipStr, out ip))
                                        tr.Peers.Add(new IPEndPoint(ip, p));
                                }
                            }
                        }
                    }

                    byte[] peers6 = Bencode.GetBytes(dict, "peers6");
                    if (peers6 != null) ParseCompactPeers6(peers6, 0, peers6.Length, tr.Peers);
                    return tr;
                }
            }
        }

        static async Task<TrackerResult> UdpAnnounceAsync(
            Uri uri,
            byte[] infoHash,
            byte[] peerId,
            int port,
            long downloaded,
            long left,
            long uploaded,
            string eventName,
            CancellationToken ct)
        {
            IPAddress[] addrs = await Dns.GetHostAddressesAsync(uri.Host).ConfigureAwait(false);
            IPAddress targetIp = null;
            foreach (IPAddress a in addrs)
                if (a.AddressFamily == AddressFamily.InterNetwork) { targetIp = a; break; }
            if (targetIp == null && addrs.Length > 0) targetIp = addrs[0];
            if (targetIp == null) throw new SocketException((int)SocketError.HostNotFound);

            int trackerPort = uri.Port > 0 ? uri.Port : 80;
            var ep = new IPEndPoint(targetIp, trackerPort);

            using (var udp = new UdpClient(targetIp.AddressFamily))
            {
                udp.Client.SendTimeout = 5000;
                udp.Connect(ep);

                var rnd = new Random();
                int tx1 = rnd.Next();
                byte[] connReq = new byte[16];
                WriteInt64BE(connReq, 0, 0x41727101980L);
                WriteInt32BE(connReq, 8, 0); // connect
                WriteInt32BE(connReq, 12, tx1);

                byte[] connResp = await SendAndReceiveUdpAsync(udp, connReq, 16, 6000, ct).ConfigureAwait(false);
                if (connResp == null || connResp.Length < 16)
                    throw new TimeoutException("UDP tracker connect timed out.");
                int action1 = ReadInt32BE(connResp, 0);
                int rtx1 = ReadInt32BE(connResp, 4);
                if (action1 != 0 || rtx1 != tx1)
                    throw new FormatException("Invalid UDP tracker connect response.");
                long connId = ReadInt64BE(connResp, 8);

                int tx2 = rnd.Next();
                int evCode = 0;
                if (eventName == "completed") evCode = 1;
                else if (eventName == "started") evCode = 2;
                else if (eventName == "stopped") evCode = 3;

                byte[] annReq = new byte[98];
                WriteInt64BE(annReq, 0, connId);
                WriteInt32BE(annReq, 8, 1); // announce
                WriteInt32BE(annReq, 12, tx2);
                Buffer.BlockCopy(infoHash, 0, annReq, 16, 20);
                Buffer.BlockCopy(peerId, 0, annReq, 36, 20);
                WriteInt64BE(annReq, 56, downloaded);
                WriteInt64BE(annReq, 64, Math.Max(0, left));
                WriteInt64BE(annReq, 72, uploaded);
                WriteInt32BE(annReq, 80, evCode);
                WriteInt32BE(annReq, 84, 0); // IP = default
                WriteInt32BE(annReq, 88, rnd.Next()); // key
                WriteInt32BE(annReq, 92, 80); // num_want
                WriteUInt16BE(annReq, 96, (ushort)port);

                byte[] annResp = await SendAndReceiveUdpAsync(udp, annReq, 20, 6000, ct).ConfigureAwait(false);
                if (annResp == null || annResp.Length < 20)
                    throw new TimeoutException("UDP tracker announce timed out.");

                int action2 = ReadInt32BE(annResp, 0);
                int rtx2 = ReadInt32BE(annResp, 4);
                if (action2 == 3)
                {
                    string err = Encoding.UTF8.GetString(annResp, 8, annResp.Length - 8);
                    return new TrackerResult { FailureReason = err };
                }
                if (action2 != 1 || rtx2 != tx2)
                    throw new FormatException("Invalid UDP tracker announce response.");

                int interval = ReadInt32BE(annResp, 8);
                var tr = new TrackerResult
                {
                    IntervalSeconds = Math.Max(60, Math.Min(7200, interval))
                };
                ParseCompactPeers4(annResp, 20, annResp.Length - 20, tr.Peers);
                return tr;
            }
        }

        static async Task<byte[]> SendAndReceiveUdpAsync(UdpClient udp, byte[] packet, int minBytes, int timeoutMs, CancellationToken ct)
        {
            for (int attempt = 0; attempt < 2; attempt++)
            {
                ct.ThrowIfCancellationRequested();
                await udp.SendAsync(packet, packet.Length).ConfigureAwait(false);
                Task<UdpReceiveResult> recvTask = udp.ReceiveAsync();
                Task delayTask = Task.Delay(timeoutMs, ct);
                Task done = await Task.WhenAny(recvTask, delayTask).ConfigureAwait(false);
                if (done == recvTask)
                {
                    byte[] buf = (await recvTask.ConfigureAwait(false)).Buffer;
                    if (buf != null && buf.Length >= minBytes) return buf;
                }
                ct.ThrowIfCancellationRequested();
            }
            return null;
        }

        public static void ParseCompactPeers4(byte[] buf, int offset, int length, List<IPEndPoint> dest)
        {
            int end = offset + length;
            for (int i = offset; i + 6 <= end; i += 6)
            {
                if (buf[i] == 0 && buf[i + 1] == 0 && buf[i + 2] == 0 && buf[i + 3] == 0) continue;
                int port = (buf[i + 4] << 8) | buf[i + 5];
                if (port <= 0) continue;
                var ip = new IPAddress(new[] { buf[i], buf[i + 1], buf[i + 2], buf[i + 3] });
                dest.Add(new IPEndPoint(ip, port));
            }
        }

        public static void ParseCompactPeers6(byte[] buf, int offset, int length, List<IPEndPoint> dest)
        {
            int end = offset + length;
            for (int i = offset; i + 18 <= end; i += 18)
            {
                int port = (buf[i + 16] << 8) | buf[i + 17];
                if (port <= 0) continue;
                var ipBytes = new byte[16];
                Buffer.BlockCopy(buf, i, ipBytes, 0, 16);
                dest.Add(new IPEndPoint(new IPAddress(ipBytes), port));
            }
        }

        internal static void WriteInt32BE(byte[] buf, int off, int v)
        {
            buf[off] = (byte)(v >> 24);
            buf[off + 1] = (byte)(v >> 16);
            buf[off + 2] = (byte)(v >> 8);
            buf[off + 3] = (byte)v;
        }

        internal static void WriteUInt16BE(byte[] buf, int off, ushort v)
        {
            buf[off] = (byte)(v >> 8);
            buf[off + 1] = (byte)v;
        }

        internal static void WriteInt64BE(byte[] buf, int off, long v)
        {
            WriteInt32BE(buf, off, (int)(v >> 32));
            WriteInt32BE(buf, off + 4, (int)v);
        }

        internal static int ReadInt32BE(byte[] buf, int off)
        {
            return (buf[off] << 24) | (buf[off + 1] << 16) | (buf[off + 2] << 8) | buf[off + 3];
        }

        internal static long ReadInt64BE(byte[] buf, int off)
        {
            long hi = (uint)ReadInt32BE(buf, off);
            long lo = (uint)ReadInt32BE(buf, off + 4);
            return (hi << 32) | lo;
        }
    }
}
