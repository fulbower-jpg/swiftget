use super::bencode::{self, BVal};
use super::util::{self, PathUtil};
use rand::Rng;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct TorrentFileEntry {
    pub relative_path: PathBuf,
    pub length: u64,
    pub offset: u64,
}

#[derive(Debug, Clone)]
pub struct MagnetLink {
    pub info_hash: [u8; 20],
    pub info_hash_hex: String,
    pub display_name: Option<String>,
    pub trackers: Vec<String>,
}

impl MagnetLink {
    pub fn is_magnet(s: &str) -> bool {
        s.trim_start()
            .get(..8)
            .map(|p| p.eq_ignore_ascii_case("magnet:?"))
            .unwrap_or(false)
    }

    pub fn parse(uri: &str) -> Result<Self, String> {
        if !Self::is_magnet(uri) {
            return Err("Not a magnet link".into());
        }
        let trimmed = uri.trim();
        let q = trimmed
            .find('?')
            .ok_or_else(|| "Magnet link has no query".to_string())?;
        let query = &trimmed[q + 1..];

        let mut info_hash: Option<[u8; 20]> = None;
        let mut info_hash_hex = String::new();
        let mut display_name: Option<String> = None;
        let mut trackers: Vec<String> = Vec::new();

        for part in query.split('&') {
            if part.is_empty() {
                continue;
            }
            let (k, v_raw) = match part.find('=') {
                Some(eq) => (&part[..eq], &part[eq + 1..]),
                None => (part, ""),
            };
            let k_low = k.to_ascii_lowercase();
            let v = url::form_urlencoded::parse(format!("x={}", v_raw).as_bytes())
                .next()
                .map(|(_, val)| val.into_owned())
                .unwrap_or_else(|| v_raw.to_string());

            if k_low == "xt"
                && v.len() > 9
                && v[..9].eq_ignore_ascii_case("urn:btih:")
            {
                let h = v[9..].trim();
                if h.len() == 40 {
                    info_hash = Some(util::hex_to_bytes(h)?);
                    info_hash_hex = h.to_ascii_lowercase();
                } else if h.len() == 32 {
                    let dec = util::base32_decode(h)?;
                    if dec.len() == 20 {
                        let mut arr = [0u8; 20];
                        arr.copy_from_slice(&dec);
                        info_hash_hex = util::bytes_to_hex(&arr);
                        info_hash = Some(arr);
                    }
                }
            } else if k_low == "dn" && display_name.is_none() && !v.trim().is_empty() {
                display_name = Some(v);
            } else if k_low == "tr" && !v.trim().is_empty() && !trackers.contains(&v) {
                trackers.push(v);
            }
        }

        let hash = info_hash.ok_or_else(|| {
            "Magnet link does not contain a valid BitTorrent v1 info hash (urn:btih:)".to_string()
        })?;
        Ok(Self {
            info_hash: hash,
            info_hash_hex,
            display_name,
            trackers,
        })
    }
}

#[derive(Debug, Clone)]
pub struct TorrentMeta {
    pub info_hash: [u8; 20],
    pub info_hash_hex: String,
    pub name: String,
    pub piece_length: u64,
    pub pieces: Vec<u8>,
    pub piece_count: usize,
    pub total_size: u64,
    pub is_multi_file: bool,
    pub files: Vec<TorrentFileEntry>,
    pub trackers: Vec<String>,
    pub raw_info_bytes: Vec<u8>,
}

impl TorrentMeta {
    pub fn parse_torrent_bytes(data: &[u8]) -> Result<Self, String> {
        let (root, raw_info) = bencode::decode_torrent(data)?;
        let info_val = bencode::decode(&raw_info)?;
        let mut meta = Self::parse_info_val(&info_val, raw_info)?;

        if let Some(ann) = root.dict_str("announce") {
            let t = ann.trim().to_string();
            if !t.is_empty() && !meta.trackers.contains(&t) {
                meta.trackers.push(t);
            }
        }
        if let Some(tiers) = root.dict_get("announce-list").and_then(|v| v.as_list()) {
            for tier_val in tiers {
                if let Some(tier) = tier_val.as_list() {
                    for tr_val in tier {
                        if let Some(tr) = tr_val.as_str() {
                            let t = tr.trim().to_string();
                            if !t.is_empty() && !meta.trackers.contains(&t) {
                                meta.trackers.push(t);
                            }
                        }
                    }
                }
            }
        }
        Ok(meta)
    }

    pub fn parse_info_bytes(raw_info: Vec<u8>, trackers: &[String]) -> Result<Self, String> {
        let info_val = bencode::decode(&raw_info)?;
        let mut meta = Self::parse_info_val(&info_val, raw_info)?;
        for tr in trackers {
            let t = tr.trim().to_string();
            if !t.is_empty() && !meta.trackers.contains(&t) {
                meta.trackers.push(t);
            }
        }
        Ok(meta)
    }

    fn parse_info_val(info: &BVal, raw_info: Vec<u8>) -> Result<Self, String> {
        let pieces = info
            .dict_bytes("pieces")
            .ok_or_else(|| "Missing 'pieces' in torrent info".to_string())?
            .to_vec();
        if pieces.is_empty() || pieces.len() % 20 != 0 {
            return Err("Invalid torrent 'pieces' hashes".into());
        }
        let piece_length = info
            .dict_int("piece length")
            .filter(|&v| v > 0)
            .ok_or_else(|| "Invalid torrent 'piece length'".to_string())?
            as u64;

        let raw_name = info
            .dict_str("name.utf-8")
            .or_else(|| info.dict_str("name"))
            .unwrap_or_else(|| "torrent".to_string());
        let name = PathUtil::safe_name(&raw_name);

        let info_hash = util::sha1_bytes(&raw_info);
        let info_hash_hex = util::bytes_to_hex(&info_hash);
        let piece_count = pieces.len() / 20;

        let mut files = Vec::new();
        let is_multi_file;
        let total_size;

        if let Some(fl) = info.dict_get("files").and_then(|v| v.as_list()) {
            if fl.is_empty() {
                return Err("Empty multi-file torrent".into());
            }
            is_multi_file = true;
            let mut offset = 0u64;
            for (idx, f) in fl.iter().enumerate() {
                let len = f
                    .dict_int("length")
                    .filter(|&v| v >= 0)
                    .ok_or_else(|| "Invalid file length in torrent".to_string())?
                    as u64;
                let path_list = f
                    .dict_get("path.utf-8")
                    .or_else(|| f.dict_get("path"))
                    .and_then(|v| v.as_list())
                    .ok_or_else(|| "Missing file path in torrent".to_string())?;
                let mut rel = PathBuf::new();
                let mut count = 0usize;
                for seg_val in path_list {
                    if let Some(seg) = seg_val.as_str() {
                        if seg == "." || seg == ".." || seg.trim().is_empty() {
                            continue;
                        }
                        rel.push(PathUtil::safe_name(&seg));
                        count += 1;
                    }
                }
                if count == 0 {
                    rel.push(format!("file_{}", idx));
                }
                files.push(TorrentFileEntry {
                    relative_path: rel,
                    length: len,
                    offset,
                });
                offset += len;
            }
            total_size = offset;
        } else {
            let len = info
                .dict_int("length")
                .filter(|&v| v >= 0)
                .ok_or_else(|| "Missing 'length' in torrent".to_string())?
                as u64;
            is_multi_file = false;
            total_size = len;
            files.push(TorrentFileEntry {
                relative_path: PathBuf::from(&name),
                length: len,
                offset: 0,
            });
        }

        if total_size > 0 {
            let expected = (total_size + piece_length - 1) / piece_length;
            if piece_count as u64 != expected {
                return Err("Torrent piece count mismatch".into());
            }
        }

        Ok(Self {
            info_hash,
            info_hash_hex,
            name,
            piece_length,
            pieces,
            piece_count,
            total_size,
            is_multi_file,
            files,
            trackers: Vec::new(),
            raw_info_bytes: raw_info,
        })
    }

    pub fn to_torrent_file_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.push(b'd');
        if !self.trackers.is_empty() {
            write_bstr(&mut out, "announce");
            write_bstr(&mut out, &self.trackers[0]);
            write_bstr(&mut out, "announce-list");
            out.push(b'l');
            for tr in &self.trackers {
                out.push(b'l');
                write_bstr(&mut out, tr);
                out.push(b'e');
            }
            out.push(b'e');
        }
        write_bstr(&mut out, "info");
        out.extend_from_slice(&self.raw_info_bytes);
        out.push(b'e');
        out
    }

    pub fn get_piece_size(&self, piece_index: usize) -> u64 {
        if piece_index + 1 < self.piece_count {
            self.piece_length
        } else {
            self.total_size
                .saturating_sub((piece_index as u64) * self.piece_length)
        }
    }

    pub fn verify_piece(&self, piece_index: usize, data: &[u8]) -> bool {
        if piece_index >= self.piece_count {
            return false;
        }
        let hash = util::sha1_bytes(data);
        let off = piece_index * 20;
        hash == self.pieces[off..off + 20]
    }
}

fn write_bstr(out: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    out.extend_from_slice(b.len().to_string().as_bytes());
    out.push(b':');
    out.extend_from_slice(b);
}

pub fn is_torrent_source(input: &str) -> bool {
    let s = input.trim();
    if s.is_empty() {
        return false;
    }
    if MagnetLink::is_magnet(s) {
        return true;
    }
    let low = s.to_ascii_lowercase();
    if low.ends_with(".torrent") && Path::new(s).exists() {
        return true;
    }
    if let Ok(u) = url::Url::parse(s) {
        if (u.scheme() == "http" || u.scheme() == "https" || u.scheme() == "file")
            && u.path().to_ascii_lowercase().ends_with(".torrent")
        {
            return true;
        }
    }
    false
}

pub fn new_peer_id() -> [u8; 20] {
    let mut id = [0u8; 20];
    id[..8].copy_from_slice(b"-SG2000-");
    let mut rng = rand::thread_rng();
    for b in &mut id[8..] {
        *b = b'0' + rng.gen_range(0..10);
    }
    id
}
