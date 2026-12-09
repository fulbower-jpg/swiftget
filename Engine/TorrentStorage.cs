using System;
using System.Collections.Generic;
using System.IO;
using System.Threading;
using System.Threading.Tasks;

namespace SwiftGet
{
    /// <summary>
    /// Thread-safe random-access disk storage for single-file and multi-file torrents.
    /// Writes into .part (file for single-file torrent, directory for multi-file torrent).
    /// </summary>
    public class TorrentStorage : IDisposable
    {
        class FileSlot
        {
            public string FullPath;
            public long Offset;
            public long Length;
            public FileStream Stream;
        }

        readonly TorrentMeta meta;
        readonly string partPath;
        readonly List<FileSlot> slots = new List<FileSlot>();
        readonly SemaphoreSlim ioLock = new SemaphoreSlim(1, 1);
        bool disposed;

        public TorrentStorage(TorrentMeta meta, string partPath)
        {
            this.meta = meta;
            this.partPath = partPath;
            PrepareFiles();
        }

        void PrepareFiles()
        {
            if (!meta.IsMultiFile)
            {
                string dir = Path.GetDirectoryName(partPath);
                if (!string.IsNullOrEmpty(dir)) Directory.CreateDirectory(dir);
                var fs = new FileStream(partPath, FileMode.OpenOrCreate, FileAccess.ReadWrite, FileShare.Read, 65536, true);
                if (fs.Length < meta.TotalSize) fs.SetLength(meta.TotalSize);
                slots.Add(new FileSlot { FullPath = partPath, Offset = 0, Length = meta.TotalSize, Stream = fs });
                return;
            }

            Directory.CreateDirectory(partPath);
            string baseFull = Path.GetFullPath(partPath);
            if (!baseFull.EndsWith(Path.DirectorySeparatorChar.ToString())) baseFull += Path.DirectorySeparatorChar;

            foreach (TorrentFileEntry entry in meta.Files)
            {
                string full = Path.GetFullPath(Path.Combine(partPath, entry.RelativePath));
                if (!full.StartsWith(baseFull, StringComparison.OrdinalIgnoreCase))
                    throw new IOException("Unsafe file path inside torrent: " + entry.RelativePath);
                string parent = Path.GetDirectoryName(full);
                if (!string.IsNullOrEmpty(parent)) Directory.CreateDirectory(parent);
                var fs = new FileStream(full, FileMode.OpenOrCreate, FileAccess.ReadWrite, FileShare.Read, 65536, true);
                if (fs.Length < entry.Length) fs.SetLength(entry.Length);
                slots.Add(new FileSlot { FullPath = full, Offset = entry.Offset, Length = entry.Length, Stream = fs });
            }
        }

        public async Task WriteBlockAsync(long globalOffset, byte[] data, int dataOffset, int count, CancellationToken ct)
        {
            await ioLock.WaitAsync(ct).ConfigureAwait(false);
            try
            {
                int pos = 0;
                while (pos < count)
                {
                    FileSlot slot = FindSlot(globalOffset + pos);
                    if (slot == null) throw new IOException("Torrent offset out of range.");
                    long localOff = (globalOffset + pos) - slot.Offset;
                    int canWrite = (int)Math.Min(count - pos, slot.Length - localOff);
                    if (canWrite <= 0) throw new IOException("Torrent file slot overrun.");
                    slot.Stream.Seek(localOff, SeekOrigin.Begin);
                    await slot.Stream.WriteAsync(data, dataOffset + pos, canWrite, ct).ConfigureAwait(false);
                    pos += canWrite;
                }
            }
            finally
            {
                ioLock.Release();
            }
        }

        public async Task<byte[]> ReadRangeAsync(long globalOffset, int count, CancellationToken ct)
        {
            var buf = new byte[count];
            await ioLock.WaitAsync(ct).ConfigureAwait(false);
            try
            {
                int pos = 0;
                while (pos < count)
                {
                    FileSlot slot = FindSlot(globalOffset + pos);
                    if (slot == null) throw new IOException("Torrent offset out of range.");
                    long localOff = (globalOffset + pos) - slot.Offset;
                    int canRead = (int)Math.Min(count - pos, slot.Length - localOff);
                    if (canRead <= 0) throw new IOException("Torrent file read overrun.");
                    slot.Stream.Seek(localOff, SeekOrigin.Begin);
                    int got = 0;
                    while (got < canRead)
                    {
                        int n = await slot.Stream.ReadAsync(buf, pos + got, canRead - got, ct).ConfigureAwait(false);
                        if (n <= 0) break;
                        got += n;
                    }
                    if (got < canRead) throw new IOException("Unexpected EOF reading torrent storage.");
                    pos += canRead;
                }
            }
            finally
            {
                ioLock.Release();
            }
            return buf;
        }

        public async Task FlushAsync(CancellationToken ct)
        {
            await ioLock.WaitAsync(ct).ConfigureAwait(false);
            try
            {
                foreach (FileSlot s in slots) await s.Stream.FlushAsync(ct).ConfigureAwait(false);
            }
            finally
            {
                ioLock.Release();
            }
        }

        FileSlot FindSlot(long globalOffset)
        {
            for (int i = 0; i < slots.Count; i++)
            {
                FileSlot s = slots[i];
                if (s.Length > 0 && globalOffset >= s.Offset && globalOffset < s.Offset + s.Length)
                    return s;
            }
            return null;
        }

        public void Dispose()
        {
            if (disposed) return;
            disposed = true;
            foreach (FileSlot s in slots)
            {
                try { s.Stream.Dispose(); } catch { }
            }
            slots.Clear();
            try { ioLock.Dispose(); } catch { }
        }
    }
}
