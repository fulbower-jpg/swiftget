use super::torrent_meta::TorrentMeta;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use tokio::sync::Mutex;

struct FileSlot {
    offset: u64,
    length: u64,
    file: std::fs::File,
}

/// Thread-safe random-access disk storage for single-file and multi-file torrents.
pub struct TorrentStorage {
    slots: Mutex<Vec<FileSlot>>,
}

impl TorrentStorage {
    pub fn open(meta: &TorrentMeta, part_path: &Path) -> std::io::Result<Self> {
        let mut slots = Vec::new();
        if !meta.is_multi_file {
            if let Some(parent) = part_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let f = std::fs::OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .open(part_path)?;
            if f.metadata()?.len() < meta.total_size {
                f.set_len(meta.total_size)?;
            }
            slots.push(FileSlot {
                offset: 0,
                length: meta.total_size,
                file: f,
            });
            return Ok(Self {
                slots: Mutex::new(slots),
            });
        }

        std::fs::create_dir_all(part_path)?;
        let base_canon = part_path.to_path_buf();
        for entry in &meta.files {
            let full = base_canon.join(&entry.relative_path);
            if !full.starts_with(&base_canon) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Unsafe path inside torrent",
                ));
            }
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let f = std::fs::OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .open(&full)?;
            if f.metadata()?.len() < entry.length {
                f.set_len(entry.length)?;
            }
            slots.push(FileSlot {
                offset: entry.offset,
                length: entry.length,
                file: f,
            });
        }
        Ok(Self {
            slots: Mutex::new(slots),
        })
    }

    pub async fn write_block(&self, global_offset: u64, data: &[u8]) -> std::io::Result<()> {
        let mut guard = self.slots.lock().await;
        let mut pos = 0usize;
        while pos < data.len() {
            let target = global_offset + pos as u64;
            let slot = guard
                .iter_mut()
                .find(|s| s.length > 0 && target >= s.offset && target < s.offset + s.length)
                .ok_or_else(|| {
                    std::io::Error::new(std::io::ErrorKind::InvalidInput, "Torrent offset out of range")
                })?;
            let local_off = target - slot.offset;
            let can_write = (data.len() - pos).min((slot.length - local_off) as usize);
            slot.file.seek(SeekFrom::Start(local_off))?;
            slot.file.write_all(&data[pos..pos + can_write])?;
            pos += can_write;
        }
        Ok(())
    }

    pub async fn read_range(&self, global_offset: u64, count: usize) -> std::io::Result<Vec<u8>> {
        let mut guard = self.slots.lock().await;
        let mut buf = vec![0u8; count];
        let mut pos = 0usize;
        while pos < count {
            let target = global_offset + pos as u64;
            let slot = guard
                .iter_mut()
                .find(|s| s.length > 0 && target >= s.offset && target < s.offset + s.length)
                .ok_or_else(|| {
                    std::io::Error::new(std::io::ErrorKind::InvalidInput, "Torrent read out of range")
                })?;
            let local_off = target - slot.offset;
            let can_read = (count - pos).min((slot.length - local_off) as usize);
            slot.file.seek(SeekFrom::Start(local_off))?;
            slot.file.read_exact(&mut buf[pos..pos + can_read])?;
            pos += can_read;
        }
        Ok(buf)
    }

    pub async fn flush(&self) -> std::io::Result<()> {
        let mut guard = self.slots.lock().await;
        for s in guard.iter_mut() {
            s.file.flush()?;
        }
        Ok(())
    }
}
