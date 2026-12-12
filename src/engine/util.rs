use sha1::{Digest, Sha1};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub struct Fmt;

impl Fmt {
    pub fn size(b: i64) -> String {
        if b < 0 {
            return String::new();
        }
        let units = ["B", "KB", "MB", "GB", "TB"];
        let mut v = b as f64;
        let mut i = 0;
        while v >= 1024.0 && i < units.len() - 1 {
            v /= 1024.0;
            i += 1;
        }
        if i == 0 {
            format!("{} B", b)
        } else if v >= 100.0 {
            format!("{:.0} {}", v, units[i])
        } else {
            let s = format!("{:.2}", v);
            let trimmed = s.trim_end_matches('0').trim_end_matches('.');
            format!("{} {}", trimmed, units[i])
        }
    }

    pub fn speed(bps: f64) -> String {
        if bps < 1.0 {
            String::new()
        } else {
            format!("{}/s", Self::size(bps as i64))
        }
    }

    pub fn time(secs: f64) -> String {
        if !secs.is_finite() || secs < 0.0 {
            return String::new();
        }
        let s = secs as u64;
        if s < 60 {
            format!("{} sec", s)
        } else if s < 3600 {
            format!("{} min {} sec", s / 60, s % 60)
        } else if s < 86400 {
            format!("{} h {} min", s / 3600, (s % 3600) / 60)
        } else {
            format!("{} d {} h", s / 86400, (s % 86400) / 3600)
        }
    }
}

pub struct PathUtil;

impl PathUtil {
    pub fn safe_name(name: &str) -> String {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return "download".to_string();
        }
        let bad = ['<', '>', ':', '"', '/', '\\', '|', '?', '*'];
        let mut out = String::with_capacity(trimmed.len());
        for c in trimmed.chars() {
            if (c as u32) < 32 || bad.contains(&c) {
                out.push('_');
            } else {
                out.push(c);
            }
        }
        let r = out.trim().trim_end_matches('.').to_string();
        if r.is_empty() {
            "download".to_string()
        } else if r.chars().count() > 180 {
            let skip = r.chars().count() - 180;
            r.chars().skip(skip).collect()
        } else {
            r
        }
    }

    pub fn unique<F>(dir: &Path, file_name: &str, taken: F) -> PathBuf
    where
        F: Fn(&Path) -> bool,
    {
        let p = Path::new(file_name);
        let stem = p
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("download");
        let ext = p
            .extension()
            .and_then(|s| s.to_str())
            .map(|e| format!(".{}", e))
            .unwrap_or_default();

        let mut candidate = dir.join(file_name);
        let mut n = 1usize;
        loop {
            let part = PathBuf::from(format!("{}.part", candidate.to_string_lossy()));
            if !candidate.exists() && !part.exists() && !taken(&candidate) {
                return candidate;
            }
            candidate = dir.join(format!("{} ({}){}", stem, n, ext));
            n += 1;
        }
    }
}

pub fn sha1_bytes(data: &[u8]) -> [u8; 20] {
    let mut hasher = Sha1::new();
    hasher.update(data);
    let res = hasher.finalize();
    let mut out = [0u8; 20];
    out.copy_from_slice(&res);
    out
}

pub fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

pub fn hex_to_bytes(hex: &str) -> Result<[u8; 20], String> {
    if hex.len() != 40 {
        return Err("Info hash hex must be 40 characters".into());
    }
    let mut out = [0u8; 20];
    for i in 0..20 {
        let byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)
            .map_err(|_| "Invalid hex character in info hash".to_string())?;
        out[i] = byte;
    }
    Ok(out)
}

pub fn base32_decode(s: &str) -> Result<Vec<u8>, String> {
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let clean = s.trim().trim_end_matches('=').to_ascii_uppercase();
    if clean.is_empty() {
        return Err("Empty base32 string".into());
    }
    let mut out = Vec::new();
    let mut buffer: u32 = 0;
    let mut bits_left = 0u32;
    for b in clean.bytes() {
        let val = alphabet
            .iter()
            .position(|&c| c == b)
            .ok_or_else(|| format!("Invalid base32 character: {}", b as char))? as u32;
        buffer = (buffer << 5) | val;
        bits_left += 5;
        if bits_left >= 8 {
            bits_left -= 8;
            out.push(((buffer >> bits_left) & 0xFF) as u8);
        }
    }
    Ok(out)
}

pub fn url_encode_bytes(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 3);
    for &v in bytes {
        if v.is_ascii_alphanumeric() || v == b'-' || v == b'_' || v == b'.' || v == b'~' {
            s.push(v as char);
        } else {
            s.push_str(&format!("%{:02X}", v));
        }
    }
    s
}

/// Convert current UTC time to .NET DateTime ticks for compatibility with downloads.json.
pub fn now_dotnet_ticks() -> i64 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    ((secs + 62_135_596_800.0) * 10_000_000.0) as i64
}

pub fn format_dotnet_ticks(ticks: i64) -> String {
    if ticks <= 0 {
        return String::new();
    }
    let unix_secs = (ticks / 10_000_000) - 62_135_596_800;
    if unix_secs <= 0 {
        return String::new();
    }
    // Simple UTC date formatting (YYYY-MM-DD HH:MM:SS) without extra chrono crate
    let days_since_epoch = unix_secs / 86400;
    let rem = unix_secs % 86400;
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;

    // Civil from days (Howard Hinnant algorithm)
    let z = days_since_epoch + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };

    let months = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mon_name = months[(m - 1).clamp(0, 11) as usize];
    format!("{} {:02} {:02}:{:02}:{:02} {}", mon_name, d, hh, mm, ss, year)
}
