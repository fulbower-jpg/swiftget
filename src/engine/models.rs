use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadStatus {
    Stopped = 0,
    Queued = 1,
    Connecting = 2,
    Downloading = 3,
    Complete = 4,
    Error = 5,
}

impl DownloadStatus {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Queued,
            2 => Self::Connecting,
            3 => Self::Downloading,
            4 => Self::Complete,
            5 => Self::Error,
            _ => Self::Stopped,
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, Self::Connecting | Self::Downloading)
    }
}

impl Serialize for DownloadStatus {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u8(*self as u8)
    }
}

impl<'de> Deserialize<'de> for DownloadStatus {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = u8::deserialize(d)?;
        Ok(Self::from_u8(v))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Segment {
    pub start: u64,
    pub end: u64,
    pub downloaded: u64,
    #[serde(skip)]
    pub assigned: bool,
}

impl Segment {
    pub fn remaining(&self) -> u64 {
        let pos = self.start.saturating_add(self.downloaded);
        if pos > self.end {
            0
        } else {
            self.end - pos + 1
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct PersistedDownloadItem {
    pub id: String,
    pub url: String,
    #[serde(default)]
    pub referer: Option<String>,
    #[serde(default)]
    pub cookie: Option<String>,
    #[serde(default)]
    pub user_agent: Option<String>,
    #[serde(default)]
    pub file_name: String,
    #[serde(default)]
    pub folder: String,
    #[serde(default)]
    pub save_path: Option<String>,
    #[serde(default = "default_total_size")]
    pub total_size: i64,
    #[serde(default)]
    pub supports_range: bool,
    #[serde(default)]
    pub probed: bool,
    #[serde(default = "default_status")]
    pub status: DownloadStatus,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub in_queue: bool,
    #[serde(default)]
    pub added_ticks: i64,
    #[serde(default)]
    pub last_try_ticks: i64,
    #[serde(default)]
    pub segments: Vec<Segment>,

    #[serde(default)]
    pub is_torrent: bool,
    #[serde(default)]
    pub info_hash: Option<String>,
    #[serde(default)]
    pub piece_length: i64,
    #[serde(default)]
    pub piece_count: usize,
    #[serde(default)]
    pub torrent_bitfield: Option<String>,
    #[serde(default)]
    pub torrent_file_path: Option<String>,
    #[serde(default)]
    pub is_multi_file: bool,
}

fn default_total_size() -> i64 {
    -1
}
fn default_status() -> DownloadStatus {
    DownloadStatus::Stopped
}

#[derive(Debug, Clone)]
pub struct DownloadItemInner {
    pub id: String,
    pub url: String,
    pub referer: Option<String>,
    pub cookie: Option<String>,
    pub user_agent: Option<String>,
    pub file_name: String,
    pub folder: String,
    pub save_path: Option<String>,
    pub total_size: i64,
    pub supports_range: bool,
    pub probed: bool,
    pub status: DownloadStatus,
    pub error: Option<String>,
    pub in_queue: bool,
    pub added_ticks: i64,
    pub last_try_ticks: i64,

    pub is_torrent: bool,
    pub info_hash: Option<String>,
    pub piece_length: i64,
    pub piece_count: usize,
    pub torrent_bitfield: Option<String>,
    pub torrent_file_path: Option<String>,
    pub is_multi_file: bool,

    // Runtime-only stats
    pub speed: f64,
    pub last_bytes: u64,
    pub connected_peers: usize,
    pub known_peers: usize,
    pub status_detail: Option<String>,
}

/// Live download item handle. Lock ordering invariant:
/// Always lock `segments` BEFORE locking an individual `Segment`. Never lock `meta` while holding `segments`.
pub struct DownloadItem {
    pub meta: Mutex<DownloadItemInner>,
    pub segments: Mutex<Vec<Arc<Mutex<Segment>>>>,
}

impl DownloadItem {
    pub fn new(id: String, url: String, folder: String, in_queue: bool) -> Arc<Self> {
        Arc::new(Self {
            meta: Mutex::new(DownloadItemInner {
                id,
                url,
                referer: None,
                cookie: None,
                user_agent: None,
                file_name: "download".into(),
                folder,
                save_path: None,
                total_size: -1,
                supports_range: false,
                probed: false,
                status: DownloadStatus::Stopped,
                error: None,
                in_queue,
                added_ticks: super::util::now_dotnet_ticks(),
                last_try_ticks: 0,
                is_torrent: false,
                info_hash: None,
                piece_length: 0,
                piece_count: 0,
                torrent_bitfield: None,
                torrent_file_path: None,
                is_multi_file: false,
                speed: 0.0,
                last_bytes: 0,
                connected_peers: 0,
                known_peers: 0,
                status_detail: None,
            }),
            segments: Mutex::new(Vec::new()),
        })
    }

    pub fn from_persisted(p: PersistedDownloadItem) -> Arc<Self> {
        let status = if p.status != DownloadStatus::Complete && p.status != DownloadStatus::Error {
            DownloadStatus::Stopped
        } else {
            p.status
        };
        let segs: Vec<Arc<Mutex<Segment>>> = p
            .segments
            .into_iter()
            .map(|s| Arc::new(Mutex::new(s)))
            .collect();
        let item = Arc::new(Self {
            meta: Mutex::new(DownloadItemInner {
                id: p.id,
                url: p.url,
                referer: p.referer,
                cookie: p.cookie,
                user_agent: p.user_agent,
                file_name: p.file_name,
                folder: p.folder,
                save_path: p.save_path,
                total_size: p.total_size,
                supports_range: p.supports_range,
                probed: p.probed,
                status,
                error: p.error,
                in_queue: p.in_queue,
                added_ticks: p.added_ticks,
                last_try_ticks: p.last_try_ticks,
                is_torrent: p.is_torrent,
                info_hash: p.info_hash,
                piece_length: p.piece_length,
                piece_count: p.piece_count,
                torrent_bitfield: p.torrent_bitfield,
                torrent_file_path: p.torrent_file_path,
                is_multi_file: p.is_multi_file,
                speed: 0.0,
                last_bytes: 0,
                connected_peers: 0,
                known_peers: 0,
                status_detail: None,
            }),
            segments: Mutex::new(segs),
        });
        let dl = item.get_downloaded();
        item.meta.lock().unwrap().last_bytes = dl;
        item
    }

    pub fn to_persisted(&self) -> PersistedDownloadItem {
        let segs = self.copy_segments();
        let m = self.meta.lock().unwrap();
        PersistedDownloadItem {
            id: m.id.clone(),
            url: m.url.clone(),
            referer: m.referer.clone(),
            cookie: m.cookie.clone(),
            user_agent: m.user_agent.clone(),
            file_name: m.file_name.clone(),
            folder: m.folder.clone(),
            save_path: m.save_path.clone(),
            total_size: m.total_size,
            supports_range: m.supports_range,
            probed: m.probed,
            status: m.status,
            error: m.error.clone(),
            in_queue: m.in_queue,
            added_ticks: m.added_ticks,
            last_try_ticks: m.last_try_ticks,
            segments: segs,
            is_torrent: m.is_torrent,
            info_hash: m.info_hash.clone(),
            piece_length: m.piece_length,
            piece_count: m.piece_count,
            torrent_bitfield: m.torrent_bitfield.clone(),
            torrent_file_path: m.torrent_file_path.clone(),
            is_multi_file: m.is_multi_file,
        }
    }

    pub fn id(&self) -> String {
        self.meta.lock().unwrap().id.clone()
    }

    pub fn status(&self) -> DownloadStatus {
        self.meta.lock().unwrap().status
    }

    pub fn part_path(&self) -> Option<String> {
        self.meta
            .lock()
            .unwrap()
            .save_path
            .as_ref()
            .map(|s| format!("{}.part", s))
    }

    pub fn get_downloaded(&self) -> u64 {
        {
            let m = self.meta.lock().unwrap();
            if m.status == DownloadStatus::Complete {
                return m.total_size.max(0) as u64;
            }
        }
        let segs = self.segments.lock().unwrap();
        let mut sum = 0u64;
        for s in segs.iter() {
            sum += s.lock().unwrap().downloaded;
        }
        sum
    }

    pub fn copy_segments(&self) -> Vec<Segment> {
        let segs = self.segments.lock().unwrap();
        segs.iter().map(|s| s.lock().unwrap().clone()).collect()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Settings {
    pub default_folder: String,
    pub use_category_folders: bool,
    pub max_connections: usize,
    pub max_concurrent: usize,
    pub speed_limit_kbps: u64,
    pub monitor_clipboard: bool,
    pub minimize_to_tray: bool,
    pub show_progress_dialog: bool,
    pub max_torrent_peers: usize,
    pub torrent_port: u16,
    pub enable_dht: bool,
}

impl Default for Settings {
    fn default() -> Self {
        let home = std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        Self {
            default_folder: home.join("Downloads").to_string_lossy().to_string(),
            use_category_folders: true,
            max_connections: 8,
            max_concurrent: 3,
            speed_limit_kbps: 0,
            monitor_clipboard: true,
            minimize_to_tray: true,
            show_progress_dialog: true,
            max_torrent_peers: 40,
            torrent_port: 6881,
            enable_dht: true,
        }
    }
}

impl Settings {
    pub fn clamp(&mut self) {
        self.max_connections = self.max_connections.clamp(1, 32);
        self.max_concurrent = self.max_concurrent.clamp(1, 10);
        if self.default_folder.trim().is_empty() {
            self.default_folder = Self::default().default_folder;
        }
        self.max_torrent_peers = self.max_torrent_peers.clamp(5, 100);
    }
}

pub struct Categories;

impl Categories {
    pub const NAMES: [&'static str; 6] = [
        "Compressed",
        "Documents",
        "Music",
        "Programs",
        "Video",
        "Other",
    ];

    pub fn for_file(file_name: &str) -> &'static str {
        let ext = std::path::Path::new(file_name)
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let map = Self::map();
        map.get(ext.as_str()).copied().unwrap_or("Other")
    }

    pub fn is_known_extension(file_name: &str) -> bool {
        Self::for_file(file_name) != "Other"
    }

    fn map() -> HashMap<&'static str, &'static str> {
        let mut d = HashMap::new();
        for e in ["zip", "rar", "7z", "gz", "tgz", "tar", "bz2", "xz", "zst", "cab"] {
            d.insert(e, "Compressed");
        }
        for e in [
            "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "txt", "rtf", "epub", "mobi",
            "csv", "odt",
        ] {
            d.insert(e, "Documents");
        }
        for e in ["mp3", "wav", "flac", "aac", "ogg", "m4a", "wma", "opus"] {
            d.insert(e, "Music");
        }
        for e in [
            "exe", "msi", "apk", "dmg", "iso", "jar", "bat", "msix", "appx", "deb", "rpm", "img",
            "bin",
        ] {
            d.insert(e, "Programs");
        }
        for e in [
            "mp4", "mkv", "avi", "mov", "wmv", "flv", "webm", "m4v", "3gp", "mpg", "mpeg", "ts",
        ] {
            d.insert(e, "Video");
        }
        d
    }
}
