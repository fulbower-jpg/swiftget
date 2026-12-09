using System;
using System.Collections.Generic;
using System.IO;
using System.Security.Cryptography;
using System.Text;

namespace SwiftGet
{
    public class TorrentFileEntry
    {
        public string RelativePath { get; set; }
        public long Length { get; set; }
        public long Offset { get; set; }
    }

    public class MagnetLink
    {
        public byte[] InfoHash { get; set; }
        public string InfoHashHex { get; set; }
        public string DisplayName { get; set; }
        public List<string> Trackers { get; set; }
        public List<string> WebSeeds { get; set; }

        public MagnetLink()
        {
            Trackers = new List<string>();
            WebSeeds = new List<string>();
        }

        public static bool IsMagnet(string s)
        {
            return s != null && s.TrimStart().StartsWith("magnet:?", StringComparison.OrdinalIgnoreCase);
        }

        public static MagnetLink Parse(string uri)
        {
            if (!IsMagnet(uri)) throw new FormatException("Not a magnet link.");
            string trimmed = uri.Trim();
            int q = trimmed.IndexOf('?');
            if (q < 0) throw new FormatException("Magnet link has no query.");
            string query = trimmed.Substring(q + 1);

            var m = new MagnetLink();
            string[] parts = query.Split('&');
            foreach (string part in parts)
            {
                if (part.Length == 0) continue;
                int eq = part.IndexOf('=');
                string k = eq >= 0 ? part.Substring(0, eq) : part;
                string v = eq >= 0 ? part.Substring(eq + 1) : "";
                k = k.ToLowerInvariant();
                v = Unescape(v);

                if (k == "xt" && v.StartsWith("urn:btih:", StringComparison.OrdinalIgnoreCase))
                {
                    string h = v.Substring(9).Trim();
                    if (h.Length == 40)
                    {
                        m.InfoHash = TorrentUtil.HexToBytes(h);
                        m.InfoHashHex = h.ToLowerInvariant();
                    }
                    else if (h.Length == 32)
                    {
                        m.InfoHash = TorrentUtil.Base32Decode(h);
                        m.InfoHashHex = TorrentUtil.BytesToHex(m.InfoHash);
                    }
                }
                else if (k == "dn" && string.IsNullOrEmpty(m.DisplayName))
                {
                    m.DisplayName = v;
                }
                else if (k == "tr" && !string.IsNullOrWhiteSpace(v))
                {
                    if (!m.Trackers.Contains(v)) m.Trackers.Add(v);
                }
                else if (k == "ws" && !string.IsNullOrWhiteSpace(v))
                {
                    if (!m.WebSeeds.Contains(v)) m.WebSeeds.Add(v);
                }
            }
            if (m.InfoHash == null || m.InfoHash.Length != 20)
                throw new FormatException("Magnet link does not contain a valid BitTorrent v1 info hash (urn:btih:).");
            return m;
        }

        static string Unescape(string s)
        {
            try { return Uri.UnescapeDataString(s.Replace('+', ' ')); }
            catch { return s; }
        }
    }

    public class TorrentMeta
    {
        public byte[] InfoHash { get; set; }
        public string InfoHashHex { get; set; }
        public string Name { get; set; }
        public long PieceLength { get; set; }
        public byte[] Pieces { get; set; }
        public int PieceCount { get; set; }
        public long TotalSize { get; set; }
        public bool IsMultiFile { get; set; }
        public List<TorrentFileEntry> Files { get; set; }
        public List<string> Trackers { get; set; }
        public List<string> WebSeeds { get; set; }
        public byte[] RawInfoBytes { get; set; }

        public TorrentMeta()
        {
            Files = new List<TorrentFileEntry>();
            Trackers = new List<string>();
            WebSeeds = new List<string>();
        }

        public static TorrentMeta ParseTorrentBytes(byte[] data)
        {
            byte[] rawInfo;
            Dictionary<string, object> root = Bencode.DecodeTorrent(data, out rawInfo);
            if (rawInfo == null) throw new FormatException("Torrent file is missing 'info' dictionary.");

            var meta = ParseInfoDict(Bencode.AsDict(Bencode.Decode(rawInfo)), rawInfo);

            string ann = Bencode.GetString(root, "announce");
            if (!string.IsNullOrWhiteSpace(ann) && !meta.Trackers.Contains(ann)) meta.Trackers.Add(ann);

            List<object> annList = Bencode.AsList(root.ContainsKey("announce-list") ? root["announce-list"] : null);
            if (annList != null)
            {
                foreach (object tierObj in annList)
                {
                    List<object> tier = Bencode.AsList(tierObj);
                    if (tier == null) continue;
                    foreach (object trObj in tier)
                    {
                        byte[] tb = trObj as byte[];
                        if (tb == null) continue;
                        string tr = Encoding.UTF8.GetString(tb);
                        if (!string.IsNullOrWhiteSpace(tr) && !meta.Trackers.Contains(tr)) meta.Trackers.Add(tr);
                    }
                }
            }

            object urlList;
            if (root.TryGetValue("url-list", out urlList))
            {
                if (urlList is byte[])
                {
                    string ws = Encoding.UTF8.GetString((byte[])urlList);
                    if (!string.IsNullOrWhiteSpace(ws)) meta.WebSeeds.Add(ws);
                }
                else
                {
                    List<object> wl = Bencode.AsList(urlList);
                    if (wl != null)
                    {
                        foreach (object item in wl)
                        {
                            byte[] wb = item as byte[];
                            if (wb == null) continue;
                            string ws = Encoding.UTF8.GetString(wb);
                            if (!string.IsNullOrWhiteSpace(ws)) meta.WebSeeds.Add(ws);
                        }
                    }
                }
            }
            return meta;
        }

        public static TorrentMeta ParseInfoBytes(byte[] rawInfo, List<string> trackers = null)
        {
            var dict = Bencode.AsDict(Bencode.Decode(rawInfo));
            var meta = ParseInfoDict(dict, rawInfo);
            if (trackers != null)
            {
                foreach (string tr in trackers)
                    if (!string.IsNullOrWhiteSpace(tr) && !meta.Trackers.Contains(tr)) meta.Trackers.Add(tr);
            }
            return meta;
        }

        static TorrentMeta ParseInfoDict(Dictionary<string, object> info, byte[] rawInfo)
        {
            if (info == null) throw new FormatException("Invalid torrent info dictionary.");
            byte[] pieces = Bencode.GetBytes(info, "pieces");
            if (pieces == null || pieces.Length == 0 || pieces.Length % 20 != 0)
                throw new FormatException("Invalid torrent 'pieces' hashes.");
            long pieceLen = Bencode.GetLong(info, "piece length");
            if (pieceLen <= 0) throw new FormatException("Invalid torrent 'piece length'.");

            string name = Bencode.GetString(info, "name.utf-8");
            if (string.IsNullOrWhiteSpace(name)) name = Bencode.GetString(info, "name");
            name = PathUtil.SafeName(name);

            byte[] hash = TorrentUtil.Sha1(rawInfo, 0, rawInfo.Length);
            var meta = new TorrentMeta
            {
                InfoHash = hash,
                InfoHashHex = TorrentUtil.BytesToHex(hash),
                Name = name,
                PieceLength = pieceLen,
                Pieces = pieces,
                PieceCount = pieces.Length / 20,
                RawInfoBytes = rawInfo
            };

            object filesObj;
            if (info.TryGetValue("files", out filesObj))
            {
                List<object> fl = Bencode.AsList(filesObj);
                if (fl == null || fl.Count == 0) throw new FormatException("Empty multi-file torrent.");
                meta.IsMultiFile = true;
                long offset = 0;
                foreach (object fo in fl)
                {
                    Dictionary<string, object> fd = Bencode.AsDict(fo);
                    if (fd == null) continue;
                    long len = Bencode.GetLong(fd, "length", -1);
                    if (len < 0) throw new FormatException("Invalid file length in torrent.");
                    List<object> pathList = Bencode.AsList(fd.ContainsKey("path.utf-8") ? fd["path.utf-8"] : (fd.ContainsKey("path") ? fd["path"] : null));
                    if (pathList == null || pathList.Count == 0) throw new FormatException("Missing file path in torrent.");

                    var segs = new List<string>();
                    foreach (object po in pathList)
                    {
                        byte[] pb = po as byte[];
                        if (pb == null) continue;
                        string seg = Encoding.UTF8.GetString(pb);
                        if (seg == "." || seg == ".." || string.IsNullOrWhiteSpace(seg)) continue;
                        segs.Add(PathUtil.SafeName(seg));
                    }
                    if (segs.Count == 0) segs.Add("file_" + meta.Files.Count);
                    string rel = string.Join(Path.DirectorySeparatorChar.ToString(), segs.ToArray());
                    meta.Files.Add(new TorrentFileEntry { RelativePath = rel, Length = len, Offset = offset });
                    offset += len;
                }
                meta.TotalSize = offset;
            }
            else
            {
                long len = Bencode.GetLong(info, "length", -1);
                if (len < 0) throw new FormatException("Missing 'length' in torrent.");
                meta.IsMultiFile = false;
                meta.TotalSize = len;
                meta.Files.Add(new TorrentFileEntry { RelativePath = name, Length = len, Offset = 0 });
            }

            long expectedPieces = meta.TotalSize == 0 ? 1 : (meta.TotalSize + pieceLen - 1) / pieceLen;
            if (meta.TotalSize > 0 && meta.PieceCount != expectedPieces)
                throw new FormatException("Torrent piece count mismatch.");

            return meta;
        }

        /// <summary>Builds a complete .torrent file byte array (used to persist magnet metadata locally).</summary>
        public byte[] ToTorrentFileBytes()
        {
            if (RawInfoBytes == null) throw new InvalidOperationException("No raw info bytes.");
            using (var ms = new MemoryStream())
            {
                ms.WriteByte((byte)'d');
                if (Trackers.Count > 0)
                {
                    WriteKey(ms, "announce");
                    byte[] ab = Encoding.UTF8.GetBytes(Trackers[0]);
                    byte[] alen = Encoding.ASCII.GetBytes(ab.Length.ToString(System.Globalization.CultureInfo.InvariantCulture) + ":");
                    ms.Write(alen, 0, alen.Length);
                    ms.Write(ab, 0, ab.Length);

                    WriteKey(ms, "announce-list");
                    ms.WriteByte((byte)'l');
                    foreach (string tr in Trackers)
                    {
                        ms.WriteByte((byte)'l');
                        byte[] tb = Encoding.UTF8.GetBytes(tr);
                        byte[] tl = Encoding.ASCII.GetBytes(tb.Length.ToString(System.Globalization.CultureInfo.InvariantCulture) + ":");
                        ms.Write(tl, 0, tl.Length);
                        ms.Write(tb, 0, tb.Length);
                        ms.WriteByte((byte)'e');
                    }
                    ms.WriteByte((byte)'e');
                }
                WriteKey(ms, "info");
                ms.Write(RawInfoBytes, 0, RawInfoBytes.Length);
                ms.WriteByte((byte)'e');
                return ms.ToArray();
            }
        }

        static void WriteKey(MemoryStream ms, string key)
        {
            byte[] kb = Encoding.UTF8.GetBytes(key);
            byte[] kl = Encoding.ASCII.GetBytes(kb.Length.ToString(System.Globalization.CultureInfo.InvariantCulture) + ":");
            ms.Write(kl, 0, kl.Length);
            ms.Write(kb, 0, kb.Length);
        }

        public long GetPieceSize(int pieceIndex)
        {
            if (pieceIndex < PieceCount - 1) return PieceLength;
            long rem = TotalSize - (long)pieceIndex * PieceLength;
            return rem;
        }

        public bool VerifyPiece(int pieceIndex, byte[] data, int length)
        {
            if (pieceIndex < 0 || pieceIndex >= PieceCount) return false;
            byte[] hash = TorrentUtil.Sha1(data, 0, length);
            int off = pieceIndex * 20;
            for (int i = 0; i < 20; i++)
                if (hash[i] != Pieces[off + i]) return false;
            return true;
        }
    }

    public static class TorrentUtil
    {
        public static bool IsTorrentSource(string input)
        {
            if (string.IsNullOrWhiteSpace(input)) return false;
            string s = input.Trim();
            if (MagnetLink.IsMagnet(s)) return true;
            if (s.EndsWith(".torrent", StringComparison.OrdinalIgnoreCase))
            {
                if (File.Exists(s)) return true;
                Uri u;
                if (Uri.TryCreate(s, UriKind.Absolute, out u))
                {
                    if (u.IsFile || u.Scheme == Uri.UriSchemeHttp || u.Scheme == Uri.UriSchemeHttps) return true;
                }
            }
            else
            {
                Uri u;
                if (Uri.TryCreate(s, UriKind.Absolute, out u) &&
                    (u.Scheme == Uri.UriSchemeHttp || u.Scheme == Uri.UriSchemeHttps) &&
                    u.AbsolutePath.EndsWith(".torrent", StringComparison.OrdinalIgnoreCase))
                {
                    return true;
                }
            }
            return false;
        }

        public static byte[] Sha1(byte[] data, int offset, int count)
        {
            using (var sha = SHA1.Create())
                return sha.ComputeHash(data, offset, count);
        }

        public static byte[] NewPeerId()
        {
            var id = new byte[20];
            byte[] prefix = Encoding.ASCII.GetBytes("-SG1000-");
            Buffer.BlockCopy(prefix, 0, id, 0, prefix.Length);
            using (var rng = RandomNumberGenerator.Create())
            {
                var rnd = new byte[12];
                rng.GetBytes(rnd);
                for (int i = 0; i < 12; i++) id[8 + i] = (byte)('0' + (rnd[i] % 10));
            }
            return id;
        }

        public static string BytesToHex(byte[] b)
        {
            var sb = new StringBuilder(b.Length * 2);
            for (int i = 0; i < b.Length; i++) sb.Append(b[i].ToString("x2"));
            return sb.ToString();
        }

        public static byte[] HexToBytes(string hex)
        {
            if (hex == null || hex.Length % 2 != 0) throw new FormatException("Invalid hex string.");
            var b = new byte[hex.Length / 2];
            for (int i = 0; i < b.Length; i++)
                b[i] = Convert.ToByte(hex.Substring(i * 2, 2), 16);
            return b;
        }

        public static byte[] Base32Decode(string s)
        {
            if (string.IsNullOrWhiteSpace(s)) throw new FormatException("Empty base32 string.");
            const string alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
            string clean = s.Trim().TrimEnd('=').ToUpperInvariant();
            var bytes = new List<byte>();
            int buffer = 0, bitsLeft = 0;
            foreach (char c in clean)
            {
                int val = alphabet.IndexOf(c);
                if (val < 0) throw new FormatException("Invalid base32 character: " + c);
                buffer = (buffer << 5) | val;
                bitsLeft += 5;
                if (bitsLeft >= 8)
                {
                    bitsLeft -= 8;
                    bytes.Add((byte)((buffer >> bitsLeft) & 0xFF));
                }
            }
            return bytes.ToArray();
        }

        public static string UrlEncodeBytes(byte[] b)
        {
            var sb = new StringBuilder(b.Length * 3);
            for (int i = 0; i < b.Length; i++)
            {
                byte v = b[i];
                if ((v >= 'a' && v <= 'z') || (v >= 'A' && v <= 'Z') || (v >= '0' && v <= '9') || v == '-' || v == '_' || v == '.' || v == '~')
                    sb.Append((char)v);
                else
                    sb.Append('%').Append(v.ToString("X2"));
            }
            return sb.ToString();
        }
    }
}
