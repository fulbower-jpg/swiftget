use super::manager::EngineCtx;
use super::models::{DownloadItem, DownloadStatus, Segment};
use super::util::{self, PathUtil};
use reqwest::header::{HeaderMap, HeaderValue, CONTENT_DISPOSITION, CONTENT_RANGE, COOKIE, RANGE, REFERER, USER_AGENT};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const BUF_SIZE: usize = 64 * 1024;
const MIN_SPLIT: u64 = 256 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RETRIES: usize = 8;

enum FetchErr {
    Fatal(String),
    Retryable(String),
    Cancelled,
}

pub async fn run_http_job(
    ctx: Arc<EngineCtx>,
    item: Arc<DownloadItem>,
    mut cancel_rx: tokio::sync::watch::Receiver<bool>,
) {
    let res = run_inner(&ctx, &item, &mut cancel_rx).await;
    {
        let mut m = item.meta.lock().unwrap();
        match res {
            Ok(()) => {
                m.status = DownloadStatus::Complete;
                m.error = None;
            }
            Err(FetchErr::Cancelled) => {
                m.status = DownloadStatus::Stopped;
            }
            Err(FetchErr::Fatal(msg)) | Err(FetchErr::Retryable(msg)) => {
                m.status = DownloadStatus::Error;
                m.error = Some(msg);
            }
        }
        m.speed = 0.0;
    }
    let completed = item.status() == DownloadStatus::Complete;
    ctx.on_job_finished(&item.id()).await;
    if completed {
        ctx.raise_completed(item);
    }
}

async fn run_inner(
    ctx: &Arc<EngineCtx>,
    item: &Arc<DownloadItem>,
    cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
) -> Result<(), FetchErr> {
    let dl_before = item.get_downloaded();
    let probed = {
        let mut m = item.meta.lock().unwrap();
        m.status = DownloadStatus::Connecting;
        m.error = None;
        m.last_try_ticks = util::now_dotnet_ticks();
        m.speed = 0.0;
        m.last_bytes = dl_before;
        m.probed
    };

    if !probed {
        probe(ctx, item, cancel_rx).await?;
    }
    if *cancel_rx.borrow() {
        return Err(FetchErr::Cancelled);
    }

    prepare_segments(ctx, item).map_err(FetchErr::Fatal)?;

    let (total_size, supports_range, part_path) = {
        let m = item.meta.lock().unwrap();
        let save = m
            .save_path
            .as_ref()
            .ok_or_else(|| FetchErr::Fatal("Missing save path".into()))?;
        (m.total_size, m.supports_range, PathBuf::from(format!("{}.part", save)))
    };

    if let Some(parent) = part_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| FetchErr::Fatal(e.to_string()))?;
    }

    if total_size == 0 {
        std::fs::write(&part_path, &[]).map_err(|e| FetchErr::Fatal(e.to_string()))?;
    } else if total_size < 0 {
        item.meta.lock().unwrap().status = DownloadStatus::Downloading;
        download_unknown_size(ctx, item, &part_path, cancel_rx).await?;
    } else {
        item.meta.lock().unwrap().status = DownloadStatus::Downloading;
        download_segmented(ctx, item, &part_path, supports_range, cancel_rx).await?;
        let got = item.get_downloaded();
        if got != total_size as u64 {
            return Err(FetchErr::Fatal(format!(
                "Download incomplete ({} of {} bytes).",
                got, total_size
            )));
        }
    }

    if *cancel_rx.borrow() {
        return Err(FetchErr::Cancelled);
    }
    finish_file(ctx, item).map_err(FetchErr::Fatal)?;
    Ok(())
}

fn build_headers(item: &Arc<DownloadItem>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let m = item.meta.lock().unwrap();
    if let Some(ref r) = m.referer {
        if !r.is_empty() {
            if let Ok(hv) = HeaderValue::from_str(r) {
                headers.insert(REFERER, hv);
            }
        }
    }
    if let Some(ref c) = m.cookie {
        if !c.is_empty() {
            if let Ok(hv) = HeaderValue::from_str(c) {
                headers.insert(COOKIE, hv);
            }
        }
    }
    if let Some(ref ua) = m.user_agent {
        if !ua.is_empty() {
            if let Ok(hv) = HeaderValue::from_str(ua) {
                headers.insert(USER_AGENT, hv);
            }
        }
    }
    headers
}

async fn probe(
    ctx: &Arc<EngineCtx>,
    item: &Arc<DownloadItem>,
    cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
) -> Result<(), FetchErr> {
    let url = item.meta.lock().unwrap().url.clone();
    let mut headers = build_headers(item);
    headers.insert(RANGE, HeaderValue::from_static("bytes=0-0"));

    let res = tokio::select! {
        r = ctx.http.get(&url).headers(headers).send() => r.map_err(|e| FetchErr::Retryable(e.to_string()))?,
        _ = cancel_rx.changed() => return Err(FetchErr::Cancelled),
    };

    let status = res.status();
    let code = status.as_u16();
    let mut total: i64 = -1;
    let mut range = false;

    if code == 206 {
        if let Some(cr) = res.headers().get(CONTENT_RANGE).and_then(|v| v.to_str().ok()) {
            if let Some(slash) = cr.rfind('/') {
                if let Ok(len) = cr[slash + 1..].trim().parse::<i64>() {
                    total = len;
                    range = true;
                }
            }
        }
    } else if code == 416 {
        total = 0;
    } else if status.is_success() {
        total = res
            .content_length()
            .map(|l| l as i64)
            .unwrap_or(-1);
    } else {
        let msg = format!(
            "Server replied: {} {}",
            code,
            status.canonical_reason().unwrap_or("")
        )
        .trim()
        .to_string();
        if (400..500).contains(&code) && code != 408 && code != 429 {
            return Err(FetchErr::Fatal(msg));
        }
        return Err(FetchErr::Retryable(msg));
    }

    let mut name = file_name_from_headers(res.headers());
    if name.is_none() {
        name = file_name_from_url(res.url());
    }
    if name.is_none() {
        if let Ok(u) = url::Url::parse(&url) {
            name = file_name_from_url(&u);
        }
    }
    let safe = PathUtil::safe_name(name.as_deref().unwrap_or("download"));

    let folder_base = item.meta.lock().unwrap().folder.clone();
    let dir = ctx.resolve_folder(&folder_base, &safe);
    std::fs::create_dir_all(&dir).map_err(|e| FetchErr::Fatal(e.to_string()))?;
    let unique = PathUtil::unique(&dir, &safe, |p| ctx.is_path_taken(p));
    let final_name = unique
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&safe)
        .to_string();

    {
        let mut m = item.meta.lock().unwrap();
        m.total_size = total;
        m.supports_range = range;
        m.file_name = final_name;
        m.save_path = Some(unique.to_string_lossy().to_string());
        m.probed = true;
    }
    ctx.save_items();
    Ok(())
}

fn file_name_from_headers(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(CONTENT_DISPOSITION)?.to_str().ok()?;
    // filename*=UTF-8''...
    if let Some(idx) = raw.to_ascii_lowercase().find("filename*=") {
        let rest = &raw[idx + 10..];
        let part = rest.split(';').next().unwrap_or("").trim().trim_matches('"');
        if let Some(q1) = part.find('\'') {
            if let Some(q2) = part[q1 + 1..].find('\'') {
                let encoded = &part[q1 + 1 + q2 + 1..];
                if let Ok(decoded) = url::form_urlencoded::parse(format!("x={}", encoded.replace('+', "%2B")).as_bytes())
                    .next()
                    .map(|(_, v)| v.into_owned())
                    .ok_or(())
                {
                    if !decoded.trim().is_empty() {
                        return Some(decoded);
                    }
                }
            }
        }
    }
    // filename="..." or filename=...
    if let Some(idx) = raw.to_ascii_lowercase().find("filename=") {
        let rest = &raw[idx + 9..];
        let val = rest.split(';').next().unwrap_or("").trim().trim_matches('"').trim();
        if !val.is_empty() {
            return Some(val.to_string());
        }
    }
    None
}

fn file_name_from_url(u: &url::Url) -> Option<String> {
    let last = u.path_segments()?.last().unwrap_or("");
    let decoded = url::form_urlencoded::parse(format!("x={}", last.replace('+', "%2B")).as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or_else(|| last.to_string());
    if decoded.trim().is_empty() {
        u.host_str().map(|s| s.to_string())
    } else {
        Some(decoded)
    }
}

fn prepare_segments(ctx: &Arc<EngineCtx>, item: &Arc<DownloadItem>) -> Result<(), String> {
    let (supports_range, total_size, part_path) = {
        let m = item.meta.lock().unwrap();
        let save = m.save_path.as_ref().ok_or("Missing save path")?;
        (m.supports_range, m.total_size, PathBuf::from(format!("{}.part", save)))
    };

    let max_conn = ctx.settings.lock().unwrap().max_connections.clamp(1, 32);
    let mut segs = item.segments.lock().unwrap();

    let resumable = supports_range
        && total_size > 0
        && !segs.is_empty()
        && part_path.exists()
        && std::fs::metadata(&part_path)
            .map(|md| md.len() >= total_size as u64)
            .unwrap_or(false);

    for s in segs.iter() {
        s.lock().unwrap().assigned = false;
    }
    if resumable {
        return Ok(());
    }

    segs.clear();
    let _ = std::fs::remove_file(&part_path);
    if total_size <= 0 {
        return Ok(());
    }

    let total = total_size as u64;
    let n = if supports_range {
        ((total / (512 * 1024)) as usize).clamp(1, max_conn)
    } else {
        1
    };
    let chunk = total / (n as u64);
    for i in 0..n {
        let start = (i as u64) * chunk;
        let end = if i == n - 1 { total - 1 } else { start + chunk - 1 };
        segs.push(Arc::new(Mutex::new(Segment {
            start,
            end,
            downloaded: 0,
            assigned: false,
        })));
    }
    if let Some(parent) = part_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let f = std::fs::File::create(&part_path).map_err(|e| e.to_string())?;
    f.set_len(total).map_err(|e| e.to_string())?;
    Ok(())
}

fn take_segment(item: &Arc<DownloadItem>, supports_range: bool) -> Option<Arc<Mutex<Segment>>> {
    let mut segs = item.segments.lock().unwrap();
    for s in segs.iter() {
        let mut g = s.lock().unwrap();
        if !g.assigned && g.remaining() > 0 {
            g.assigned = true;
            return Some(Arc::clone(s));
        }
    }
    if !supports_range {
        return None;
    }

    let mut best: Option<Arc<Mutex<Segment>>> = None;
    let mut best_rem = 0u64;
    for s in segs.iter() {
        let r = s.lock().unwrap().remaining();
        if r > best_rem {
            best_rem = r;
            best = Some(Arc::clone(s));
        }
    }
    let best_seg = best?;
    let (new_start, new_end) = {
        let mut g = best_seg.lock().unwrap();
        let pos = g.start + g.downloaded;
        if pos > g.end {
            return None;
        }
        let rem = g.end - pos + 1;
        if rem < 2 * MIN_SPLIT {
            return None;
        }
        let mid = pos + rem / 2;
        let ns = mid;
        let ne = g.end;
        g.end = mid - 1;
        (ns, ne)
    };
    let ns = Arc::new(Mutex::new(Segment {
        start: new_start,
        end: new_end,
        downloaded: 0,
        assigned: true,
    }));
    segs.push(Arc::clone(&ns));
    Some(ns)
}

async fn download_segmented(
    ctx: &Arc<EngineCtx>,
    item: &Arc<DownloadItem>,
    part_path: &Path,
    supports_range: bool,
    cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
) -> Result<(), FetchErr> {
    let workers = if supports_range {
        ctx.settings.lock().unwrap().max_connections.clamp(1, 32)
    } else {
        1
    };

    let (err_tx, mut err_rx) = tokio::sync::mpsc::unbounded_channel::<FetchErr>();
    let (local_cancel_tx, local_cancel_rx) = tokio::sync::watch::channel(false);

    let mut handles = Vec::new();
    for _ in 0..workers {
        let c = Arc::clone(ctx);
        let it = Arc::clone(item);
        let pp = part_path.to_path_buf();
        let etx = err_tx.clone();
        let mut lcrx = local_cancel_rx.clone();
        let mut pcrx = cancel_rx.clone();
        handles.push(tokio::spawn(async move {
            let mut file = match std::fs::OpenOptions::new().write(true).open(&pp) {
                Ok(f) => f,
                Err(e) => {
                    let _ = etx.send(FetchErr::Fatal(format!("Cannot write to disk: {}", e)));
                    return;
                }
            };
            while !*lcrx.borrow() && !*pcrx.borrow() {
                let seg = match take_segment(&it, supports_range) {
                    Some(s) => s,
                    None => break,
                };
                if let Err(e) = download_segment_with_retry(&c, &it, &seg, &mut file, supports_range, &mut lcrx, &mut pcrx).await {
                    let _ = etx.send(e);
                    break;
                }
            }
        }));
    }
    drop(err_tx);

    let mut first_err: Option<FetchErr> = None;
    loop {
        tokio::select! {
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    let _ = local_cancel_tx.send(true);
                    first_err = Some(FetchErr::Cancelled);
                    break;
                }
            }
            maybe_err = err_rx.recv() => {
                match maybe_err {
                    Some(e) => {
                        let _ = local_cancel_tx.send(true);
                        if first_err.is_none() {
                            first_err = Some(e);
                        }
                        break;
                    }
                    None => break,
                }
            }
        }
    }

    for h in handles {
        let _ = h.await;
    }

    if let Some(e) = first_err {
        return Err(e);
    }
    if *cancel_rx.borrow() {
        return Err(FetchErr::Cancelled);
    }
    Ok(())
}

async fn download_segment_with_retry(
    ctx: &Arc<EngineCtx>,
    item: &Arc<DownloadItem>,
    seg: &Arc<Mutex<Segment>>,
    file: &mut std::fs::File,
    ranged: bool,
    local_cancel: &mut tokio::sync::watch::Receiver<bool>,
    parent_cancel: &mut tokio::sync::watch::Receiver<bool>,
) -> Result<(), FetchErr> {
    let mut attempts = 0usize;
    loop {
        if *local_cancel.borrow() || *parent_cancel.borrow() {
            return Err(FetchErr::Cancelled);
        }
        let before = {
            let g = seg.lock().unwrap();
            if g.start + g.downloaded > g.end {
                return Ok(());
            }
            g.downloaded
        };

        match fetch_segment(ctx, item, seg, file, ranged, local_cancel, parent_cancel).await {
            Ok(()) => {
                let done = {
                    let g = seg.lock().unwrap();
                    g.start + g.downloaded > g.end
                };
                if done {
                    return Ok(());
                }
                let now = seg.lock().unwrap().downloaded;
                if now > before {
                    attempts = 0;
                }
                attempts += 1;
                if attempts > MAX_RETRIES {
                    return Err(FetchErr::Retryable("Connection closed before the segment was finished.".into()));
                }
            }
            Err(FetchErr::Cancelled) => return Err(FetchErr::Cancelled),
            Err(FetchErr::Fatal(m)) => return Err(FetchErr::Fatal(m)),
            Err(FetchErr::Retryable(m)) => {
                let now = seg.lock().unwrap().downloaded;
                if now > before {
                    attempts = 0;
                }
                attempts += 1;
                if attempts > MAX_RETRIES {
                    return Err(FetchErr::Retryable(m));
                }
            }
        }

        let wait_ms = (1000u64 * (1u64 << ((attempts - 1).min(4)))).min(10000);
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => {},
            _ = local_cancel.changed() => return Err(FetchErr::Cancelled),
            _ = parent_cancel.changed() => return Err(FetchErr::Cancelled),
        }
    }
}

async fn download_unknown_size(
    ctx: &Arc<EngineCtx>,
    item: &Arc<DownloadItem>,
    part_path: &Path,
    cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
) -> Result<(), FetchErr> {
    let seg = Arc::new(Mutex::new(Segment {
        start: 0,
        end: (i64::MAX / 4) as u64,
        downloaded: 0,
        assigned: true,
    }));
    {
        let mut segs = item.segments.lock().unwrap();
        segs.clear();
        segs.push(Arc::clone(&seg));
    }
    let mut file = std::fs::File::create(part_path).map_err(|e| FetchErr::Fatal(e.to_string()))?;
    let mut dummy_local = cancel_rx.clone();
    let mut parent_c = cancel_rx.clone();
    fetch_segment(ctx, item, &seg, &mut file, false, &mut dummy_local, &mut parent_c).await?;
    let n = seg.lock().unwrap().downloaded;
    item.meta.lock().unwrap().total_size = n as i64;
    Ok(())
}

async fn fetch_segment(
    ctx: &Arc<EngineCtx>,
    item: &Arc<DownloadItem>,
    seg: &Arc<Mutex<Segment>>,
    file: &mut std::fs::File,
    ranged: bool,
    local_cancel: &mut tokio::sync::watch::Receiver<bool>,
    parent_cancel: &mut tokio::sync::watch::Receiver<bool>,
) -> Result<(), FetchErr> {
    let url = item.meta.lock().unwrap().url.clone();
    let (pos, end) = {
        let g = seg.lock().unwrap();
        (g.start + g.downloaded, g.end)
    };

    let mut headers = build_headers(item);
    if ranged {
        if let Ok(hv) = HeaderValue::from_str(&format!("bytes={}-{}", pos, end)) {
            headers.insert(RANGE, hv);
        }
    }

    let mut res = tokio::select! {
        r = ctx.http.get(&url).headers(headers).send() => r.map_err(|e| FetchErr::Retryable(e.to_string()))?,
        _ = local_cancel.changed() => return Err(FetchErr::Cancelled),
        _ = parent_cancel.changed() => return Err(FetchErr::Cancelled),
    };

    let code = res.status().as_u16();
    if !res.status().is_success() {
        let msg = format!(
            "Server replied: {} {}",
            code,
            res.status().canonical_reason().unwrap_or("")
        )
        .trim()
        .to_string();
        if (400..500).contains(&code) && code != 408 && code != 429 {
            return Err(FetchErr::Fatal(msg));
        }
        return Err(FetchErr::Retryable(msg));
    }
    if ranged && pos > 0 && code != 206 {
        return Err(FetchErr::Fatal(
            "The server stopped supporting resume for this link. Use Redownload.".into(),
        ));
    }

    file.seek(SeekFrom::Start(if ranged { pos } else { 0 }))
        .map_err(|e| FetchErr::Fatal(format!("Cannot write to disk: {}", e)))?;

    loop {
        let rem = seg.lock().unwrap().remaining();
        if rem == 0 {
            return Ok(());
        }

        let chunk_opt = tokio::select! {
            c = tokio::time::timeout(READ_TIMEOUT, res.chunk()) => {
                match c {
                    Ok(Ok(opt)) => opt,
                    Ok(Err(e)) => return Err(FetchErr::Retryable(e.to_string())),
                    Err(_) => return Err(FetchErr::Retryable("Read timed out".into())),
                }
            }
            _ = local_cancel.changed() => return Err(FetchErr::Cancelled),
            _ = parent_cancel.changed() => return Err(FetchErr::Cancelled),
        };

        let chunk = match chunk_opt {
            Some(c) if !c.is_empty() => c,
            _ => return Ok(()),
        };

        // Clamp against current segment ownership (another worker may have stolen the tail)
        let mut offset = 0usize;
        while offset < chunk.len() {
            let take = {
                let g = seg.lock().unwrap();
                let r = g.remaining();
                if r == 0 {
                    return Ok(());
                }
                (chunk.len() - offset).min(BUF_SIZE).min(r as usize)
            };
            ctx.limiter.wait(take).await;
            file.write_all(&chunk[offset..offset + take])
                .map_err(|e| FetchErr::Fatal(format!("Cannot write to disk: {}", e)))?;
            {
                let mut g = seg.lock().unwrap();
                g.downloaded += take as u64;
            }
            offset += take;
        }
    }
}

fn finish_file(ctx: &Arc<EngineCtx>, item: &Arc<DownloadItem>) -> Result<(), String> {
    let mut dest = PathBuf::from(
        item.meta
            .lock()
            .unwrap()
            .save_path
            .clone()
            .ok_or("Missing save path")?,
    );
    let part = PathBuf::from(format!("{}.part", dest.to_string_lossy()));
    if dest.exists() {
        let dir = dest.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();
        let name = dest
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("download")
            .to_string();
        dest = PathUtil::unique(&dir, &name, |p| ctx.is_path_taken(p));
        let mut m = item.meta.lock().unwrap();
        m.save_path = Some(dest.to_string_lossy().to_string());
        if let Some(fn_s) = dest.file_name().and_then(|s| s.to_str()) {
            m.file_name = fn_s.to_string();
        }
    }
    std::fs::rename(&part, &dest).map_err(|e| e.to_string())?;
    item.segments.lock().unwrap().clear();
    Ok(())
}
