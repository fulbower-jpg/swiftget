using System;
using System.Collections.Generic;
using System.IO;
using System.Text;

namespace SwiftGet
{
    /// <summary>
    /// Minimal Bencode decoder/encoder (BEP 3).
    /// Values are: long, byte[], List&lt;object&gt;, Dictionary&lt;string, object&gt; (keys decoded as UTF-8, sorted ordinal on encode).
    /// </summary>
    public static class Bencode
    {
        public static object Decode(byte[] data)
        {
            if (data == null || data.Length == 0) throw new FormatException("Empty bencode data.");
            int pos = 0;
            return DecodeAt(data, ref pos);
        }

        public static object Decode(byte[] data, int offset, int length)
        {
            if (data == null || length <= 0 || offset < 0 || offset + length > data.Length)
                throw new FormatException("Invalid bencode slice.");
            int pos = offset;
            return DecodeSlice(data, ref pos, offset + length);
        }

        public static object DecodePrefix(byte[] data, int offset, int length, out int consumed)
        {
            if (data == null || length <= 0 || offset < 0 || offset + length > data.Length)
                throw new FormatException("Invalid bencode slice.");
            int pos = offset;
            object val = DecodeSlice(data, ref pos, offset + length);
            consumed = pos - offset;
            return val;
        }

        /// <summary>
        /// Decodes a bencoded root dictionary and also captures the exact raw byte slice of its "info" value
        /// so SHA-1 info_hash matches the original torrent bytes verbatim.
        /// </summary>
        public static Dictionary<string, object> DecodeTorrent(byte[] data, out byte[] rawInfoBytes)
        {
            rawInfoBytes = null;
            if (data == null || data.Length == 0) throw new FormatException("Empty torrent data.");
            int pos = 0;
            if (data[pos] != (byte)'d') throw new FormatException("Torrent root must be a dictionary.");
            pos++;
            var dict = new Dictionary<string, object>(StringComparer.Ordinal);
            while (pos < data.Length && data[pos] != (byte)'e')
            {
                byte[] keyBytes = DecodeBytes(data, ref pos, data.Length);
                string key = Encoding.UTF8.GetString(keyBytes);
                int valStart = pos;
                object val = DecodeSlice(data, ref pos, data.Length);
                int valEnd = pos;
                if (key == "info" && rawInfoBytes == null)
                {
                    rawInfoBytes = new byte[valEnd - valStart];
                    Buffer.BlockCopy(data, valStart, rawInfoBytes, 0, valEnd - valStart);
                }
                dict[key] = val;
            }
            if (pos >= data.Length || data[pos] != (byte)'e') throw new FormatException("Unterminated torrent dictionary.");
            return dict;
        }

        static object DecodeAt(byte[] data, ref int pos)
        {
            return DecodeSlice(data, ref pos, data.Length);
        }

        static object DecodeSlice(byte[] data, ref int pos, int limit)
        {
            if (pos >= limit) throw new FormatException("Unexpected end of bencode.");
            byte b = data[pos];
            if (b == (byte)'i')
            {
                pos++;
                int end = Array.IndexOf(data, (byte)'e', pos, limit - pos);
                if (end < 0) throw new FormatException("Unterminated bencode integer.");
                string numStr = Encoding.ASCII.GetString(data, pos, end - pos);
                long v;
                if (!long.TryParse(numStr, out v)) throw new FormatException("Invalid bencode integer: " + numStr);
                pos = end + 1;
                return v;
            }
            if (b == (byte)'l')
            {
                pos++;
                var list = new List<object>();
                while (pos < limit && data[pos] != (byte)'e')
                    list.Add(DecodeSlice(data, ref pos, limit));
                if (pos >= limit || data[pos] != (byte)'e') throw new FormatException("Unterminated bencode list.");
                pos++;
                return list;
            }
            if (b == (byte)'d')
            {
                pos++;
                var dict = new Dictionary<string, object>(StringComparer.Ordinal);
                while (pos < limit && data[pos] != (byte)'e')
                {
                    byte[] kb = DecodeBytes(data, ref pos, limit);
                    string k = Encoding.UTF8.GetString(kb);
                    object v = DecodeSlice(data, ref pos, limit);
                    dict[k] = v;
                }
                if (pos >= limit || data[pos] != (byte)'e') throw new FormatException("Unterminated bencode dictionary.");
                pos++;
                return dict;
            }
            if (b >= (byte)'0' && b <= (byte)'9')
            {
                return DecodeBytes(data, ref pos, limit);
            }
            throw new FormatException("Unexpected bencode token at offset " + pos);
        }

        static byte[] DecodeBytes(byte[] data, ref int pos, int limit)
        {
            int colon = Array.IndexOf(data, (byte)':', pos, limit - pos);
            if (colon < 0) throw new FormatException("Invalid bencode string length.");
            string lenStr = Encoding.ASCII.GetString(data, pos, colon - pos);
            int len;
            if (!int.TryParse(lenStr, out len) || len < 0) throw new FormatException("Bad bencode length: " + lenStr);
            pos = colon + 1;
            if (pos + len > limit) throw new FormatException("Truncated bencode string.");
            byte[] buf = new byte[len];
            Buffer.BlockCopy(data, pos, buf, 0, len);
            pos += len;
            return buf;
        }

        public static byte[] Encode(object val)
        {
            using (var ms = new MemoryStream())
            {
                Write(ms, val);
                return ms.ToArray();
            }
        }

        static void Write(MemoryStream ms, object val)
        {
            if (val is long || val is int)
            {
                long n = Convert.ToInt64(val);
                byte[] b = Encoding.ASCII.GetBytes("i" + n.ToString(System.Globalization.CultureInfo.InvariantCulture) + "e");
                ms.Write(b, 0, b.Length);
                return;
            }
            if (val is string)
            {
                byte[] s = Encoding.UTF8.GetBytes((string)val);
                WriteBytes(ms, s);
                return;
            }
            if (val is byte[])
            {
                WriteBytes(ms, (byte[])val);
                return;
            }
            var list = val as System.Collections.IList;
            if (list != null)
            {
                ms.WriteByte((byte)'l');
                foreach (object item in list) Write(ms, item);
                ms.WriteByte((byte)'e');
                return;
            }
            var dict = val as IDictionary<string, object>;
            if (dict != null)
            {
                ms.WriteByte((byte)'d');
                var keys = new List<string>(dict.Keys);
                keys.Sort(StringComparer.Ordinal);
                foreach (string k in keys)
                {
                    WriteBytes(ms, Encoding.UTF8.GetBytes(k));
                    Write(ms, dict[k]);
                }
                ms.WriteByte((byte)'e');
                return;
            }
            throw new ArgumentException("Unsupported bencode type: " + (val == null ? "null" : val.GetType().FullName));
        }

        static void WriteBytes(MemoryStream ms, byte[] b)
        {
            byte[] len = Encoding.ASCII.GetBytes(b.Length.ToString(System.Globalization.CultureInfo.InvariantCulture) + ":");
            ms.Write(len, 0, len.Length);
            ms.Write(b, 0, b.Length);
        }

        // ------------------------------------------------------------------ typed helpers

        public static Dictionary<string, object> AsDict(object o) { return o as Dictionary<string, object>; }
        public static List<object> AsList(object o) { return o as List<object>; }

        public static long GetLong(Dictionary<string, object> d, string key, long fallback = 0)
        {
            object v;
            if (d != null && d.TryGetValue(key, out v) && (v is long || v is int))
                return Convert.ToInt64(v);
            return fallback;
        }

        public static byte[] GetBytes(Dictionary<string, object> d, string key)
        {
            object v;
            if (d != null && d.TryGetValue(key, out v))
            {
                if (v is byte[]) return (byte[])v;
                if (v is string) return Encoding.UTF8.GetBytes((string)v);
            }
            return null;
        }

        public static string GetString(Dictionary<string, object> d, string key)
        {
            byte[] b = GetBytes(d, key);
            return b == null ? null : Encoding.UTF8.GetString(b);
        }
    }
}
