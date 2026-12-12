use super::download_job;
use super::models::{Categories, DownloadItem, DownloadStatus, PersistedDownloadItem, Settings};
use super::speed_limiter::SpeedLimiter;
use super::torrent_job;
use super::torrent_meta::{self, MagnetLink, TorrentMeta};
use super::util::PathUtil;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

struct RunningJob {
    cancel_tx: tokio::sync::watch::Sender<bool>,
    handle: JoinHandle<()>,
}

pub struct EngineCtx {
    pub data_dir: PathBuf,
    items_file: PathBuf,
    settings_file: PathBuf,
    save_lock: Mutex<()>,
    pub sync: Mutex<()>,
    pub items: Mutex<Vec<Arc<DownloadItem>>>,
    jobs: Mutex<HashMap<String, RunningJob>>,
    pub settings: Mutex<Settings>,
    pub http: reqwest::Client,
    pub limiter: SpeedLimiter,
    pub dht_bootstrap: Mutex<Option<Vec<SocketAddr>>>,
    completed_tx: Mutex<Option<mpsc::UnboundedSender<Arc<DownloadItem>>>>,
}

impl EngineCtx {
    pub fn resolve_folder(&self, base: &str, file_name: &str) -> PathBuf {
        let s = self.settings.lock().unwrap();
        let root = if base.trim().is_empty() {
            PathBuf::from(&s.default_folder)
        } else {
            PathBuf::from(base)
        };
        if s.use_category_folders {
            root.join(Categories::for_file(file_name))
        } else {
            root
        }
    }

    pub fn is_path_taken(&self, path: &Path) -> bool {
        let target = path.to_string_lossy();
        let items = self.items.lock().unwrap();
        items.iter().any(|it| {
            it.meta
                .lock()
                .unwrap()
                .save_path
                .as_ref()
                .map(|p| p.eq_ignore_ascii_case(&target))
                .unwrap_or(false)
        })
    }

    pub fn save_items(&self) {
        let snap: Vec<PersistedDownloadItem> = {
            let items = self.items.lock().unwrap();
            items.iter().map(|i| i.to_persisted()).collect()
        };
        if let Ok(json) = serde_json::to_string(&snap) {
            let _g = self.save_lock.lock().unwrap();
            let tmp = PathBuf::from(format!("{}.tmp", self.items_file.to_string_lossy()));
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, &self.items_file);
            }
        }
    }

    pub async fn on_job_finished(self: &Arc<Self>, id: &str) {
        {
            let mut jobs = self.jobs.lock().unwrap();
            jobs.remove(id);
        }
        self.save_items();
        self.pump();
    }

    pub fn raise_completed(&self, item: Arc<DownloadItem>) {
        if let Some(ref tx) = *self.completed_tx.lock().unwrap() {
            let _ = tx.send(item);
        }
    }

    pub fn pump(self: &Arc<Self>) {
        let max_conc = self.settings.lock().unwrap().max_concurrent.clamp(1, 10);
        let items_snap: Vec<Arc<DownloadItem>> = self.items.lock().unwrap().clone();
        let mut jobs = self.jobs.lock().unwrap();

        for it in items_snap {
            if jobs.len() >= max_conc {
                break;
            }
            let (id, status, is_torrent) = {
                let m = it.meta.lock().unwrap();
                (m.id.clone(), m.status, m.is_torrent)
            };
            if status != DownloadStatus::Queued || jobs.contains_key(&id) {
                continue;
            }
            it.meta.lock().unwrap().status = DownloadStatus::Connecting;
            let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
            let ctx_c = Arc::clone(self);
            let it_c = Arc::clone(&it);
            let handle = if is_torrent {
                tokio::spawn(torrent_job::run_torrent_job(ctx_c, it_c, cancel_rx))
            } else {
                tokio::spawn(download_job::run_http_job(ctx_c, it_c, cancel_rx))
            };
            jobs.insert(id, RunningJob { cancel_tx, handle });
        }
    }
}

pub struct DownloadManager {
    pub ctx: Arc<EngineCtx>,
    ticker_stop: Mutex<Option<tokio::sync::watch::Sender<bool>>>,
}

impl DownloadManager {
    pub fn new(data_dir: Option<PathBuf>) -> Arc<Self> {
        let dir = data_dir.unwrap_or_else(|| {
            std::env::var_os("APPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."))
                .join("SwiftGet")
        });
        let _ = std::fs::create_dir_all(&dir);
        let items_file = dir.join("downloads.json");
        let settings_file = dir.join("settings.json");

        let http = reqwest::Client::builder()
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36")
            .redirect(reqwest::redirect::Policy::limited(20))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let mut settings = Settings::default();
        if let Ok(raw) = std::fs::read_to_string(&settings_file) {
            if let Ok(loaded) = serde_json::from_str::<Settings>(&raw) {
                settings = loaded;
            }
        }
        settings.clamp();

        let limiter = SpeedLimiter::new();
        limiter.set_limit_kbps(settings.speed_limit_kbps);

        let mut items = Vec::new();
        if let Ok(raw) = std::fs::read_to_string(&items_file) {
            if let Ok(list) = serde_json::from_str::<Vec<PersistedDownloadItem>>(&raw) {
                for p in list {
                    items.push(DownloadItem::from_persisted(p));
                }
            }
        }

        let ctx = Arc::new(EngineCtx {
            data_dir: dir,
            items_file,
            settings_file,
            save_lock: Mutex::new(()),
            sync: Mutex::new(()),
            items: Mutex::new(items),
            jobs: Mutex::new(HashMap::new()),
            settings: Mutex::new(settings),
            http,
            limiter,
            dht_bootstrap: Mutex::new(None),
            completed_tx: Mutex::new(None),
        });

        let (stop_tx, mut stop_rx) = tokio::sync::watch::channel(false);
        let ctx_tick = Arc::clone(&ctx);
        tokio::spawn(async move {
            let mut last = Instant::now();
            let mut count = 0u64;
            let mut iv = tokio::time::interval(Duration::from_millis(500));
            loop {
                tokio::select! {
                    _ = iv.tick() => {
                        let now = Instant::now();
                        let dt = now.duration_since(last).as_secs_f64().max(0.1);
                        last = now;
                        let snap = ctx_tick.items.lock().unwrap().clone();
                        let mut active = 0usize;
                        for it in snap {
                            let is_act = it.status().is_active();
                            if !is_act {
                                it.meta.lock().unwrap().speed = 0.0;
                                continue;
                            }
                            active += 1;
                            let cur = it.get_downloaded();
                            let mut m = it.meta.lock().unwrap();
                            let inst = (cur.saturating_sub(m.last_bytes) as f64) / dt;
                            m.speed = if m.speed <= 0.0 { inst } else { m.speed * 0.7 + inst * 0.3 };
                            m.last_bytes = cur;
                        }
                        count += 1;
                        if count % 6 == 0 && active > 0 {
                            ctx_tick.save_items();
                        }
                    }
                    _ = stop_rx.changed() => {
                        if *stop_rx.borrow() { break; }
                    }
                }
            }
        });

        Arc::new(Self {
            ctx,
            ticker_stop: Mutex::new(Some(stop_tx)),
        })
    }

    pub fn set_completed_listener(&self, tx: mpsc::UnboundedSender<Arc<DownloadItem>>) {
        *self.ctx.completed_tx.lock().unwrap() = Some(tx);
    }

    pub fn set_dht_bootstrap(&self, nodes: Vec<SocketAddr>) {
        *self.ctx.dht_bootstrap.lock().unwrap() = Some(nodes);
    }

    pub fn save_settings(&self) {
        let json = {
            let mut s = self.ctx.settings.lock().unwrap();
            s.clamp();
            self.ctx.limiter.set_limit_kbps(s.speed_limit_kbps);
            serde_json::to_string(&*s).ok()
        };
        if let Some(j) = json {
            let _g = self.ctx.save_lock.lock().unwrap();
            let _ = std::fs::write(&self.ctx.settings_file, j);
        }
        self.ctx.pump();
    }

    pub fn get_items(&self) -> Vec<Arc<DownloadItem>> {
        self.ctx.items.lock().unwrap().clone()
    }

    pub fn active_count(&self) -> usize {
        self.ctx
            .items
            .lock()
            .unwrap()
            .iter()
            .filter(|i| i.status().is_active())
            .count()
    }

    pub fn total_speed(&self) -> f64 {
        self.ctx
            .items
            .lock()
            .unwrap()
            .iter()
            .filter(|i| i.status().is_active())
            .map(|i| i.meta.lock().unwrap().speed)
            .sum()
    }

    pub fn add(
        &self,
        url: &str,
        folder: Option<&str>,
        in_queue: bool,
        referer: Option<&str>,
        cookie: Option<&str>,
        user_agent: Option<&str>,
    ) -> Arc<DownloadItem> {
        let id = new_id_hex();
        let trimmed = url.trim().to_string();
        let base_folder = match folder {
            Some(f) if !f.trim().is_empty() => f.to_string(),
            _ => self.ctx.settings.lock().unwrap().default_folder.clone(),
        };
        let it = DownloadItem::new(id.clone(), trimmed.clone(), base_folder, in_queue);
        let is_torrent = torrent_meta::is_torrent_source(&trimmed);

        let mut guess = "download".to_string();
        if is_torrent {
            let mut m = it.meta.lock().unwrap();
            m.is_torrent = true;
            if MagnetLink::is_magnet(&trimmed) {
                if let Ok(ml) = MagnetLink::parse(&trimmed) {
                    m.info_hash = Some(ml.info_hash_hex.clone());
                    guess = ml
                        .display_name
                        .unwrap_or_else(|| format!("magnet-{}", &ml.info_hash_hex[..8]));
                } else {
                    guess = "magnet-download".to_string();
                }
            } else if Path::new(&trimmed).exists() {
                if let Ok(raw) = std::fs::read(&trimmed) {
                    if let Ok(tm) = TorrentMeta::parse_torrent_bytes(&raw) {
                        let tdir = self.ctx.data_dir.join("torrents");
                        let _ = std::fs::create_dir_all(&tdir);
                        let cached = tdir.join(format!("{}.torrent", id));
                        if std::fs::write(&cached, &raw).is_ok() {
                            m.torrent_file_path = Some(cached.to_string_lossy().to_string());
                        }
                        m.info_hash = Some(tm.info_hash_hex.clone());
                        m.total_size = tm.total_size as i64;
                        m.piece_length = tm.piece_length as i64;
                        m.piece_count = tm.piece_count;
                        m.is_multi_file = tm.is_multi_file;
                        guess = tm.name;
                    }
                }
            } else if let Ok(u) = url::Url::parse(&trimmed) {
                if let Some(last) = u.path_segments().and_then(|s| s.last()) {
                    if !last.trim().is_empty() {
                        guess = last.to_string();
                    }
                }
            }
        } else if let Ok(u) = url::Url::parse(&trimmed) {
            if let Some(last) = u.path_segments().and_then(|s| s.last()) {
                let dec = url::form_urlencoded::parse(format!("x={}", last.replace('+', "%2B")).as_bytes())
                    .next()
                    .map(|(_, v)| v.into_owned())
                    .unwrap_or_else(|| last.to_string());
                if !dec.trim().is_empty() {
                    guess = dec;
                }
            }
        }

        {
            let mut m = it.meta.lock().unwrap();
            m.referer = referer.map(|s| s.to_string());
            m.cookie = cookie.map(|s| s.to_string());
            m.user_agent = user_agent.map(|s| s.to_string());
            m.file_name = PathUtil::safe_name(&guess);
        }

        self.ctx.items.lock().unwrap().push(Arc::clone(&it));
        self.ctx.save_items();
        it
    }

    pub fn start(&self, it: &Arc<DownloadItem>) {
        {
            let mut m = it.meta.lock().unwrap();
            if m.status == DownloadStatus::Complete {
                return;
            }
            if self.ctx.jobs.lock().unwrap().contains_key(&m.id) {
                return;
            }
            m.status = DownloadStatus::Queued;
            m.error = None;
        }
        self.ctx.pump();
    }

    pub fn stop(&self, it: &Arc<DownloadItem>) {
        let id = it.id();
        let jobs = self.ctx.jobs.lock().unwrap();
        if let Some(j) = jobs.get(&id) {
            let _ = j.cancel_tx.send(true);
        } else {
            let mut m = it.meta.lock().unwrap();
            if m.status == DownloadStatus::Queued {
                m.status = DownloadStatus::Stopped;
            }
        }
        drop(jobs);
        self.ctx.save_items();
    }

    pub fn stop_all(&self) {
        {
            let jobs = self.ctx.jobs.lock().unwrap();
            for j in jobs.values() {
                let _ = j.cancel_tx.send(true);
            }
        }
        {
            let items = self.ctx.items.lock().unwrap();
            for it in items.iter() {
                let mut m = it.meta.lock().unwrap();
                if m.status == DownloadStatus::Queued {
                    m.status = DownloadStatus::Stopped;
                }
            }
        }
        self.ctx.save_items();
    }

    pub fn start_queue(&self) {
        for it in self.get_items() {
            let (iq, st) = {
                let m = it.meta.lock().unwrap();
                (m.in_queue, m.status)
            };
            if iq && st != DownloadStatus::Complete {
                self.start(&it);
            }
        }
    }

    pub fn stop_queue(&self) {
        for it in self.get_items() {
            if it.meta.lock().unwrap().in_queue {
                self.stop(&it);
            }
        }
    }

    pub async fn remove_async(&self, it: &Arc<DownloadItem>, delete_file: bool) {
        let id = it.id();
        let handle = {
            let mut jobs = self.ctx.jobs.lock().unwrap();
            jobs.remove(&id).map(|j| {
                let _ = j.cancel_tx.send(true);
                j.handle
            })
        };
        if let Some(h) = handle {
            let _ = h.await;
        }
        self.ctx
            .items
            .lock()
            .unwrap()
            .retain(|x| !Arc::ptr_eq(x, it));

        let (save_path, part_path, t_path) = {
            let m = it.meta.lock().unwrap();
            let pp = m.save_path.as_ref().map(|s| format!("{}.part", s));
            (m.save_path.clone(), pp, m.torrent_file_path.clone())
        };
        if let Some(pp) = part_path {
            delete_file_or_dir(Path::new(&pp));
        }
        if delete_file {
            if let Some(sp) = save_path {
                delete_file_or_dir(Path::new(&sp));
            }
        }
        if let Some(tp) = t_path {
            let _ = std::fs::remove_file(tp);
        }
        self.ctx.save_items();
    }

    pub fn remove_completed(&self) {
        self.ctx
            .items
            .lock()
            .unwrap()
            .retain(|i| i.status() != DownloadStatus::Complete);
        self.ctx.save_items();
    }

    pub fn redownload(&self, it: &Arc<DownloadItem>) {
        let id = it.id();
        if self.ctx.jobs.lock().unwrap().contains_key(&id) {
            return;
        }
        let (sp, pp, st) = {
            let m = it.meta.lock().unwrap();
            let pp = m.save_path.as_ref().map(|s| format!("{}.part", s));
            (m.save_path.clone(), pp, m.status)
        };
        if let Some(p) = pp {
            delete_file_or_dir(Path::new(&p));
        }
        if st == DownloadStatus::Complete {
            if let Some(s) = sp {
                delete_file_or_dir(Path::new(&s));
            }
        }
        it.segments.lock().unwrap().clear();
        {
            let mut m = it.meta.lock().unwrap();
            m.torrent_bitfield = None;
            m.probed = false;
            m.total_size = -1;
            m.save_path = None;
            m.status = DownloadStatus::Stopped;
        }
        self.start(it);
    }

    pub async fn shutdown(&self) {
        self.stop_all();
        if let Some(tx) = self.ticker_stop.lock().unwrap().take() {
            let _ = tx.send(true);
        }
        let handles: Vec<JoinHandle<()>> = {
            let mut jobs = self.ctx.jobs.lock().unwrap();
            jobs.drain()
                .map(|(_, j)| {
                    let _ = j.cancel_tx.send(true);
                    j.handle
                })
                .collect()
        };
        let _ = tokio::time::timeout(Duration::from_secs(4), async {
            for h in handles {
                let _ = h.await;
            }
        })
        .await;
        self.ctx.save_items();
        self.save_settings();
    }
}

fn delete_file_or_dir(p: &Path) {
    if p.is_file() {
        let _ = std::fs::remove_file(p);
    } else if p.is_dir() {
        let _ = std::fs::remove_dir_all(p);
    }
}

fn new_id_hex() -> String {
    use rand::RngCore;
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    super::util::bytes_to_hex(&b)
}
