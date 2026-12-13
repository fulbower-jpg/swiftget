use super::manager::EngineCtx;
use super::models::{DownloadItem, DownloadStatus, Segment};
use super::torrent_dht;
use super::torrent_meta::{self, MagnetLink, TorrentMeta};
use super::torrent_peer::{self, PeerEvent};
use super::torrent_storage::TorrentStorage;
use super::torrent_tracker;
use super::util::{self, PathUtil};
use base64::Engine as _;
use rand::Rng;
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

const BLOCK_SIZE: usize = 16384;
const MAX_PIPELINE: usize = 12;

struct PeerState {
    tx: mpsc::UnboundedSender<Vec<u8>>,
    has_piece: Vec<bool>,
    peer_choking: bool,
    am_interested: bool,
    ut_metadata_id: Option<u8>,
    metadata_size: usize,
    in_flight: HashMap<(usize, usize), Instant>,
    meta_in_flight: HashSet<usize>,
    last_activity: Instant,
}

struct PieceWork {
    index: usize,
    piece_size: u64,
    num_blocks: usize,
    have_block: Vec<bool>,
    have_count: usize,
    requested_by: Vec<Option<usize>>,
    requested_at: Vec<Option<Instant>>,
    bytes_credited: u64,
    verifying: bool,
}

struct SegRange {
    seg: Arc<Mutex<Segment>>,
    start: u64,
    end: u64,
}

pub async fn run_torrent_job(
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
                m.status_detail = None;
                m.error = None;
            }
            Err(JobOutcome::Cancelled) => {
                m.status = DownloadStatus::Stopped;
                m.status_detail = None;
            }
            Err(JobOutcome::Error(msg)) => {
                m.status = DownloadStatus::Error;
                m.error = Some(msg);
                m.status_detail = None;
            }
        }
        m.connected_peers = 0;
        m.speed = 0.0;
    }
    let completed = item.status() == DownloadStatus::Complete;
    ctx.on_job_finished(&item.id()).await;
    if completed {
        ctx.raise_completed(item);
    }
}

enum JobOutcome {
    Cancelled,
    Error(String),
}

async fn run_inner(
    ctx: &Arc<EngineCtx>,
    item: &Arc<DownloadItem>,
    cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
) -> Result<(), JobOutcome> {
    let peer_id = torrent_meta::new_peer_id();
    let dl_before = item.get_downloaded();
    {
        let mut m = item.meta.lock().unwrap();
        m.status = DownloadStatus::Connecting;
        m.error = None;
        m.status_detail = Some("Starting torrent...".into());
        m.last_try_ticks = util::now_dotnet_ticks();
        m.speed = 0.0;
        m.last_bytes = dl_before;
    }

    let (item_id, url, cached_path) = {
        let m = item.meta.lock().unwrap();
        (m.id.clone(), m.url.clone(), m.torrent_file_path.clone())
    };

    let mut meta: Option<TorrentMeta> = load_cached_or_direct_meta(ctx, item, &item_id, &url, cached_path.as_deref(), cancel_rx).await?;
    if *cancel_rx.borrow() {
        return Err(JobOutcome::Cancelled);
    }

    let (info_hash, trackers) = if let Some(ref tm) = meta {
        (tm.info_hash, tm.trackers.clone())
    } else {
        let ml = MagnetLink::parse(&url).map_err(JobOutcome::Error)?;
        {
            let mut m = item.meta.lock().unwrap();
            m.info_hash = Some(ml.info_hash_hex.clone());
            if let Some(dn) = ml.display_name {
                m.file_name = PathUtil::safe_name(&dn);
            }
        }
        (ml.info_hash, ml.trackers)
    };

    let (torrent_port, max_peers, enable_dht) = {
        let s = ctx.settings.lock().unwrap();
        (s.torrent_port, s.max_torrent_peers.max(5), s.enable_dht)
    };

    let listener = if torrent_port > 0 {
        TcpListener::bind(("0.0.0.0", torrent_port)).await.ok()
    } else {
        None
    };
    let actual_port = listener
        .as_ref()
        .and_then(|l| l.local_addr().ok())
        .map(|a| a.port())
        .unwrap_or(0);

    let (swarm_cancel_tx, swarm_cancel_rx) = tokio::sync::watch::channel(false);
    let (event_tx, mut event_rx) = mpsc::unbounded_channel::<PeerEvent>();
    let (disc_tx, mut disc_rx) = mpsc::unbounded_channel::<SocketAddr>();
    let total_uploaded = Arc::new(AtomicU64::new(0));

    // Spawn accept loop
    if let Some(lst) = listener {
        let mut crx = swarm_cancel_rx.clone();
        let etx = event_tx.clone();
        let msize = meta.as_ref().map(|m| m.raw_info_bytes.len()).unwrap_or(0);
        tokio::spawn(async move {
            let mut next_id = 1_000_000usize;
            loop {
                tokio::select! {
                    acc = lst.accept() => {
                        if let Ok((stream, addr)) = acc {
                            next_id += 1;
                            let id = next_id;
                            let e = etx.clone();
                            let c = crx.clone();
                            tokio::spawn(torrent_peer::run_peer_session(id, addr, Some(stream), info_hash, peer_id, msize, e, c));
                        } else {
                            break;
                        }
                    }
                    _ = crx.changed() => { if *crx.borrow() { break; } }
                }
            }
        });
    }

    // Spawn DHT loop
    if enable_dht {
        let boot = ctx.dht_bootstrap.lock().unwrap().clone();
        let dtx = disc_tx.clone();
        let crx = swarm_cancel_rx.clone();
        tokio::spawn(torrent_dht::run_dht_lookup(info_hash, actual_port, boot, dtx, crx));
    }

    // Spawn Tracker loop
    if !trackers.is_empty() {
        let http = ctx.http.clone();
        let trs = trackers.clone();
        let dtx = disc_tx.clone();
        let mut crx = swarm_cancel_rx.clone();
        let it_clone = Arc::clone(item);
        let up_clone = Arc::clone(&total_uploaded);
        let ann_port = if actual_port > 0 { actual_port } else { 6881 };
        tokio::spawn(async move {
            loop {
                if *crx.borrow() {
                    break;
                }
                let dl = it_clone.get_downloaded();
                let total = it_clone.meta.lock().unwrap().total_size;
                let left = if total > 0 { (total as u64).saturating_sub(dl) } else { 1_000_000 };
                let up = up_clone.load(Ordering::Relaxed);
                let mut next_iv = 300u64;
                for tr in &trs {
                    let tr_url = tr.clone();
                    let h = http.clone();
                    let d = dtx.clone();
                    if let Ok(r) = torrent_tracker::announce(&h, &tr_url, &info_hash, &peer_id, ann_port, dl, left, up, Some("started")).await {
                        for p in r.peers {
                            let _ = d.send(p);
                        }
                        if r.interval_seconds > 0 && r.interval_seconds < next_iv {
                            next_iv = r.interval_seconds;
                        }
                    }
                }
                let wait = next_iv.clamp(30, 300);
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(wait)) => {},
                    _ = crx.changed() => { if *crx.borrow() { break; } }
                }
            }
        });
    }

    if meta.is_none() {
        item.meta.lock().unwrap().status_detail = Some("Fetching magnet metadata...".into());
    }

    let mut peer_queue: VecDeque<SocketAddr> = VecDeque::new();
    let mut seen_peers: HashSet<SocketAddr> = HashSet::new();
    let mut last_attempt: HashMap<SocketAddr, Instant> = HashMap::new();
    let mut peers: HashMap<usize, PeerState> = HashMap::new();
    let mut connecting_count: usize = 0;
    let mut next_peer_id: usize = 1;

    // Metadata assembly state
    let mut meta_buf: Vec<u8> = Vec::new();
    let mut meta_have: Vec<bool> = Vec::new();
    let mut meta_piece_count: usize = 0;
    let mut meta_total_size: usize = 0;

    // Download state (initialized once meta is known)
    let mut storage: Option<Arc<TorrentStorage>> = None;
    let mut have_pieces: Vec<bool> = Vec::new();
    let mut active_pieces: HashMap<usize, PieceWork> = HashMap::new();
    let mut seg_ranges: Vec<SegRange> = Vec::new();

    let (verify_tx, mut verify_rx) = mpsc::unbounded_channel::<(usize, bool)>();
    let mut maint_tick = tokio::time::interval(Duration::from_millis(500));

    if let Some(ref tm) = meta {
        let (st, hp, sr) = prepare_download_state(ctx, item, tm).map_err(JobOutcome::Error)?;
        if hp.iter().all(|&b| b) || tm.total_size == 0 {
            let _ = swarm_cancel_tx.send(true);
            drop(st);
            finish_files(ctx, item, tm).map_err(JobOutcome::Error)?;
            return Ok(());
        }
        storage = Some(Arc::new(st));
        have_pieces = hp;
        seg_ranges = sr;
        let mut m = item.meta.lock().unwrap();
        m.status = DownloadStatus::Downloading;
        m.status_detail = Some("Downloading from peers...".into());
    }

    loop {
        if *cancel_rx.borrow() {
            let _ = swarm_cancel_tx.send(true);
            return Err(JobOutcome::Cancelled);
        }

        tokio::select! {
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    let _ = swarm_cancel_tx.send(true);
                    return Err(JobOutcome::Cancelled);
                }
            }
            Some(addr) = disc_rx.recv() => {
                if addr.port() > 0 && seen_peers.insert(addr) {
                    peer_queue.push_back(addr);
                    item.meta.lock().unwrap().known_peers = seen_peers.len();
                }
            }
            Some((p_idx, ok)) = verify_rx.recv() => {
                if let Some(ref tm) = meta {
                    if ok {
                        have_pieces[p_idx] = true;
                        active_pieces.remove(&p_idx);
                        item.meta.lock().unwrap().torrent_bitfield = Some(encode_bitfield(&have_pieces));
                        let pkt = torrent_peer::build_have(p_idx);
                        for ps in peers.values() {
                            let _ = ps.tx.send(pkt.clone());
                        }
                        if have_pieces.iter().all(|&b| b) {
                            let _ = swarm_cancel_tx.send(true);
                            if let Some(st) = storage.take() {
                                let _ = st.flush().await;
                                drop(st);
                            }
                            announce_completed_best_effort(ctx, &info_hash, &peer_id, &trackers, actual_port, tm.total_size, total_uploaded.load(Ordering::Relaxed)).await;
                            finish_files(ctx, item, tm).map_err(JobOutcome::Error)?;
                            return Ok(());
                        }
                    } else if let Some(pw) = active_pieces.remove(&p_idx) {
                        if pw.bytes_credited > 0 {
                            let offset = (p_idx as u64) * tm.piece_length;
                            rollback_segment_bytes(&seg_ranges, offset, pw.bytes_credited);
                        }
                    }
                    schedule_all_peers(&mut peers, &meta, &have_pieces, &mut active_pieces);
                }
            }
            Some(ev) = event_rx.recv() => {
                match ev {
                    PeerEvent::Connected { peer_id: pid, tx, supports_ext: _ } => {
                        connecting_count = connecting_count.saturating_sub(1);
                        let pcount = meta.as_ref().map(|m| m.piece_count).unwrap_or(0);
                        if meta.is_some() {
                            if let Some(bf) = torrent_peer::build_bitfield(&have_pieces) {
                                let _ = tx.send(bf);
                            }
                            let _ = tx.send(torrent_peer::build_unchoke());
                        }
                        peers.insert(pid, PeerState {
                            tx,
                            has_piece: vec![false; pcount],
                            peer_choking: true,
                            am_interested: false,
                            ut_metadata_id: None,
                            metadata_size: 0,
                            in_flight: HashMap::new(),
                            meta_in_flight: HashSet::new(),
                            last_activity: Instant::now(),
                        });
                        item.meta.lock().unwrap().connected_peers = peers.len();
                    }
                    PeerEvent::Disconnected { peer_id: pid, addr } => {
                        if let Some(ps) = peers.remove(&pid) {
                            release_peer_requests(&ps, &mut active_pieces);
                            item.meta.lock().unwrap().connected_peers = peers.len();
                        } else {
                            connecting_count = connecting_count.saturating_sub(1);
                        }
                        if addr.port() > 0 {
                            peer_queue.push_back(addr);
                        }
                    }
                    PeerEvent::ExtHandshake { peer_id: pid, ut_metadata_id, metadata_size } => {
                        if let Some(ps) = peers.get_mut(&pid) {
                            ps.ut_metadata_id = ut_metadata_id;
                            ps.metadata_size = metadata_size;
                            ps.last_activity = Instant::now();
                            if meta.is_none() && ut_metadata_id.is_some() && metadata_size > 0 && metadata_size <= 32 * 1024 * 1024 {
                                if meta_buf.is_empty() {
                                    meta_total_size = metadata_size;
                                    meta_piece_count = (meta_total_size + BLOCK_SIZE - 1) / BLOCK_SIZE;
                                    meta_buf = vec![0u8; meta_total_size];
                                    meta_have = vec![false; meta_piece_count];
                                }
                                request_metadata_pieces(ps, meta_piece_count, &meta_have);
                            }
                        }
                    }
                    PeerEvent::MetadataPiece { peer_id: pid, piece, data } => {
                        if meta.is_none() && !meta_buf.is_empty() && piece < meta_piece_count {
                            if let Some(ps) = peers.get_mut(&pid) {
                                ps.meta_in_flight.remove(&piece);
                                ps.last_activity = Instant::now();
                            }
                            let offset = piece * BLOCK_SIZE;
                            let expected = (meta_total_size - offset).min(BLOCK_SIZE);
                            if data.len() == expected {
                                meta_buf[offset..offset + expected].copy_from_slice(&data);
                                meta_have[piece] = true;
                                let got = meta_have.iter().filter(|&&b| b).count();
                                item.meta.lock().unwrap().status_detail = Some(format!("Fetching metadata ({}/{})...", got, meta_piece_count));
                                if got == meta_piece_count {
                                    if util::sha1_bytes(&meta_buf) == info_hash {
                                        if let Ok(tm) = TorrentMeta::parse_info_bytes(meta_buf.clone(), &trackers) {
                                            save_meta_cache(ctx, item, &item_id, &tm);
                                            let (st, hp, sr) = prepare_download_state(ctx, item, &tm).map_err(JobOutcome::Error)?;
                                            if hp.iter().all(|&b| b) || tm.total_size == 0 {
                                                let _ = swarm_cancel_tx.send(true);
                                                drop(st);
                                                finish_files(ctx, item, &tm).map_err(JobOutcome::Error)?;
                                                return Ok(());
                                            }
                                            storage = Some(Arc::new(st));
                                            have_pieces = hp;
                                            seg_ranges = sr;
                                            for ps in peers.values_mut() {
                                                if ps.has_piece.len() < tm.piece_count {
                                                    ps.has_piece.resize(tm.piece_count, false);
                                                }
                                                if let Some(bf) = torrent_peer::build_bitfield(&have_pieces) {
                                                    let _ = ps.tx.send(bf);
                                                }
                                                let _ = ps.tx.send(torrent_peer::build_unchoke());
                                            }
                                            meta = Some(tm);
                                            let mut m = item.meta.lock().unwrap();
                                            m.status = DownloadStatus::Downloading;
                                            m.status_detail = Some("Downloading from peers...".into());
                                            schedule_all_peers(&mut peers, &meta, &have_pieces, &mut active_pieces);
                                        } else {
                                            meta_have.fill(false);
                                        }
                                    } else {
                                        meta_have.fill(false);
                                    }
                                }
                            }
                            if meta.is_none() {
                                if let Some(ps) = peers.get_mut(&pid) {
                                    request_metadata_pieces(ps, meta_piece_count, &meta_have);
                                }
                            }
                        }
                    }
                    PeerEvent::MetadataRequest { peer_id: pid, piece } => {
                        if let Some(ref tm) = meta {
                            if let Some(ps) = peers.get(&pid) {
                                if let Some(ut_id) = ps.ut_metadata_id {
                                    if let Some(pkt) = torrent_peer::build_metadata_data(ut_id, piece, &tm.raw_info_bytes) {
                                        let _ = ps.tx.send(pkt);
                                    }
                                }
                            }
                        }
                    }
                    PeerEvent::PexPeer { addr } => {
                        if addr.port() > 0 && seen_peers.insert(addr) {
                            peer_queue.push_back(addr);
                            item.meta.lock().unwrap().known_peers = seen_peers.len();
                        }
                    }
                    PeerEvent::Choke { peer_id: pid, choked } => {
                        let avail = if !choked { Some(peers_avail(&peers, &meta)) } else { None };
                        if let Some(ps) = peers.get_mut(&pid) {
                            ps.peer_choking = choked;
                            ps.last_activity = Instant::now();
                            if choked {
                                release_peer_requests(ps, &mut active_pieces);
                            } else if let Some(ref av) = avail {
                                schedule_peer(pid, ps, &meta, &have_pieces, &mut active_pieces, av);
                            }
                        }
                    }
                    PeerEvent::Have { peer_id: pid, piece } => {
                        if let Some(ps) = peers.get_mut(&pid) {
                            if piece >= ps.has_piece.len() {
                                ps.has_piece.resize(piece + 1, false);
                            }
                            ps.has_piece[piece] = true;
                            ps.last_activity = Instant::now();
                        }
                        schedule_all_peers(&mut peers, &meta, &have_pieces, &mut active_pieces);
                    }
                    PeerEvent::Bitfield { peer_id: pid, bits } => {
                        if let Some(ps) = peers.get_mut(&pid) {
                            let needed = bits.len() * 8;
                            if ps.has_piece.len() < needed {
                                ps.has_piece.resize(needed, false);
                            }
                            for (i, &b) in bits.iter().enumerate() {
                                for bit in 0..8 {
                                    if (b & (0x80 >> bit)) != 0 {
                                        ps.has_piece[i * 8 + bit] = true;
                                    }
                                }
                            }
                            ps.last_activity = Instant::now();
                        }
                        schedule_all_peers(&mut peers, &meta, &have_pieces, &mut active_pieces);
                    }
                    PeerEvent::BlockRequest { peer_id: pid, piece, begin, length } => {
                        if let (Some(ref tm), Some(ref st)) = (&meta, &storage) {
                            if piece < have_pieces.len() && have_pieces[piece] {
                                let psize = tm.get_piece_size(piece);
                                if (begin as u64) + (length as u64) <= psize {
                                    if let Some(ps) = peers.get(&pid) {
                                        let tx = ps.tx.clone();
                                        let st_c = Arc::clone(st);
                                        let off = (piece as u64) * tm.piece_length + (begin as u64);
                                        let up_c = Arc::clone(&total_uploaded);
                                        tokio::spawn(async move {
                                            if let Ok(buf) = st_c.read_range(off, length as usize).await {
                                                let _ = tx.send(torrent_peer::build_piece_block(piece, begin, &buf));
                                                up_c.fetch_add(length as u64, Ordering::Relaxed);
                                            }
                                        });
                                    }
                                }
                            }
                        }
                    }
                    PeerEvent::PieceBlock { peer_id: pid, piece, begin, data } => {
                        if let (Some(ref tm), Some(ref st)) = (&meta, &storage) {
                            if piece < tm.piece_count && (begin as usize) % BLOCK_SIZE == 0 {
                                let b_idx = (begin as usize) / BLOCK_SIZE;
                                if let Some(ps) = peers.get_mut(&pid) {
                                    ps.in_flight.remove(&(piece, b_idx));
                                    ps.last_activity = Instant::now();
                                }

                                let should_write = if !have_pieces[piece] {
                                    if let Some(pw) = active_pieces.get(&piece) {
                                        !pw.verifying && b_idx < pw.num_blocks && !pw.have_block[b_idx] && data.len() as u64 == (pw.piece_size - begin as u64).min(BLOCK_SIZE as u64)
                                    } else {
                                        false
                                    }
                                } else {
                                    false
                                };

                                if should_write {
                                    ctx.limiter.wait(data.len()).await;
                                    let global_off = (piece as u64) * tm.piece_length + (begin as u64);
                                    if st.write_block(global_off, &data).await.is_ok() {
                                        if let Some(pw) = active_pieces.get_mut(&piece) {
                                            if !pw.verifying && !pw.have_block[b_idx] {
                                                pw.have_block[b_idx] = true;
                                                pw.have_count += 1;
                                                pw.bytes_credited += data.len() as u64;
                                                pw.requested_by[b_idx] = None;
                                                credit_segment_bytes(&seg_ranges, global_off, data.len() as u64);

                                                // Cancel duplicate endgame requests
                                                for (&other_id, other_ps) in peers.iter_mut() {
                                                    if other_id != pid && other_ps.in_flight.remove(&(piece, b_idx)).is_some() {
                                                        let _ = other_ps.tx.send(torrent_peer::build_cancel(piece, begin, data.len() as u32));
                                                    }
                                                }

                                                if pw.have_count >= pw.num_blocks {
                                                    pw.verifying = true;
                                                    let st_c = Arc::clone(st);
                                                    let tm_c = tm.clone();
                                                    let vtx = verify_tx.clone();
                                                    let psize = pw.piece_size as usize;
                                                    let off = (piece as u64) * tm.piece_length;
                                                    tokio::spawn(async move {
                                                        let ok = match st_c.read_range(off, psize).await {
                                                            Ok(buf) => tm_c.verify_piece(piece, &buf),
                                                            Err(_) => false,
                                                        };
                                                        let _ = vtx.send((piece, ok));
                                                    });
                                                }
                                            }
                                        }
                                    }
                                }
                                schedule_all_peers(&mut peers, &meta, &have_pieces, &mut active_pieces);
                            }
                        }
                    }
                }
            }
            _ = maint_tick.tick() => {
                // Connect queued peers up to max_peers
                let mut tries = peer_queue.len();
                while peers.len() + connecting_count < max_peers && tries > 0 {
                    tries -= 1;
                    if let Some(addr) = peer_queue.pop_front() {
                        if let Some(prev) = last_attempt.get(&addr) {
                            if prev.elapsed() < Duration::from_secs(20) {
                                peer_queue.push_back(addr);
                                continue;
                            }
                        }
                        last_attempt.insert(addr, Instant::now());
                        next_peer_id += 1;
                        let pid = next_peer_id;
                        connecting_count += 1;
                        let etx = event_tx.clone();
                        let crx = swarm_cancel_rx.clone();
                        let msize = meta.as_ref().map(|m| m.raw_info_bytes.len()).unwrap_or(0);
                        tokio::spawn(torrent_peer::run_peer_session(pid, addr, None, info_hash, peer_id, msize, etx, crx));
                    }
                }

                // Stale block timeout cleanup & status text
                let now = Instant::now();
                for pw in active_pieces.values_mut() {
                    if pw.verifying { continue; }
                    for b in 0..pw.num_blocks {
                        if !pw.have_block[b] {
                            if let (Some(pid), Some(t)) = (pw.requested_by[b], pw.requested_at[b]) {
                                if now.duration_since(t) > Duration::from_secs(12) {
                                    if let Some(ps) = peers.get_mut(&pid) {
                                        ps.in_flight.remove(&(pw.index, b));
                                    }
                                    pw.requested_by[b] = None;
                                    pw.requested_at[b] = None;
                                }
                            }
                        }
                    }
                }
                if let Some(ref tm) = meta {
                    let done = have_pieces.iter().filter(|&&b| b).count();
                    item.meta.lock().unwrap().status_detail = Some(format!("Peers: {}  |  Pieces: {}/{}", peers.len(), done, tm.piece_count));
                    schedule_all_peers(&mut peers, &meta, &have_pieces, &mut active_pieces);
                }
            }
        }
    }
}

async fn load_cached_or_direct_meta(
    ctx: &Arc<EngineCtx>,
    item: &Arc<DownloadItem>,
    item_id: &str,
    url: &str,
    cached_path: Option<&str>,
    cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
) -> Result<Option<TorrentMeta>, JobOutcome> {
    if let Some(cp) = cached_path {
        if Path::new(cp).exists() {
            let bytes = std::fs::read(cp).map_err(|e| JobOutcome::Error(e.to_string()))?;
            let tm = TorrentMeta::parse_torrent_bytes(&bytes).map_err(JobOutcome::Error)?;
            return Ok(Some(tm));
        }
    }

    let trimmed = url.trim();
    if MagnetLink::is_magnet(trimmed) {
        return Ok(None);
    }

    let raw = if Path::new(trimmed).exists() {
        std::fs::read(trimmed).map_err(|e| JobOutcome::Error(e.to_string()))?
    } else if let Ok(u) = url::Url::parse(trimmed) {
        if u.scheme() == "file" {
            let p = u.to_file_path().map_err(|_| JobOutcome::Error("Invalid file URL".into()))?;
            std::fs::read(p).map_err(|e| JobOutcome::Error(e.to_string()))?
        } else if u.scheme() == "http" || u.scheme() == "https" {
            item.meta.lock().unwrap().status_detail = Some("Downloading .torrent file...".into());
            let resp = tokio::select! {
                r = tokio::time::timeout(Duration::from_secs(20), ctx.http.get(u).send()) => {
                    r.map_err(|_| JobOutcome::Error("Timed out downloading .torrent".into()))?
                     .map_err(|e| JobOutcome::Error(e.to_string()))?
                }
                _ = cancel_rx.changed() => return Err(JobOutcome::Cancelled),
            };
            if !resp.status().is_success() {
                return Err(JobOutcome::Error(format!("Failed to fetch .torrent: HTTP {}", resp.status())));
            }
            resp.bytes().await.map_err(|e| JobOutcome::Error(e.to_string()))?.to_vec()
        } else {
            return Err(JobOutcome::Error(format!("Torrent file not found: {}", trimmed)));
        }
    } else {
        return Err(JobOutcome::Error(format!("Torrent file not found: {}", trimmed)));
    };

    let tm = TorrentMeta::parse_torrent_bytes(&raw).map_err(JobOutcome::Error)?;
    save_meta_cache_bytes(ctx, item, item_id, &raw);
    Ok(Some(tm))
}

fn save_meta_cache(ctx: &Arc<EngineCtx>, item: &Arc<DownloadItem>, item_id: &str, tm: &TorrentMeta) {
    save_meta_cache_bytes(ctx, item, item_id, &tm.to_torrent_file_bytes());
}

fn save_meta_cache_bytes(ctx: &Arc<EngineCtx>, item: &Arc<DownloadItem>, item_id: &str, bytes: &[u8]) {
    let dir = ctx.data_dir.join("torrents");
    if std::fs::create_dir_all(&dir).is_ok() {
        let p = dir.join(format!("{}.torrent", item_id));
        if std::fs::write(&p, bytes).is_ok() {
            item.meta.lock().unwrap().torrent_file_path = Some(p.to_string_lossy().to_string());
        }
    }
}

fn prepare_download_state(
    ctx: &Arc<EngineCtx>,
    item: &Arc<DownloadItem>,
    tm: &TorrentMeta,
) -> Result<(TorrentStorage, Vec<bool>, Vec<SegRange>), String> {
    let (probed, save_path_opt, folder_base, bitfield_opt) = {
        let mut m = item.meta.lock().unwrap();
        m.info_hash = Some(tm.info_hash_hex.clone());
        m.piece_length = tm.piece_length as i64;
        m.piece_count = tm.piece_count;
        m.total_size = tm.total_size as i64;
        m.is_multi_file = tm.is_multi_file;
        m.supports_range = true;
        (m.probed, m.save_path.clone(), m.folder.clone(), m.torrent_bitfield.clone())
    };

    let save_path = if !probed || save_path_opt.is_none() {
        let name = PathUtil::safe_name(&tm.name);
        let dir = ctx.resolve_folder(&folder_base, &name);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let unique = PathUtil::unique(&dir, &name, |p| ctx.is_path_taken(p));
        let final_name = unique
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&name)
            .to_string();
        let mut m = item.meta.lock().unwrap();
        m.save_path = Some(unique.to_string_lossy().to_string());
        m.file_name = final_name;
        m.probed = true;
        unique
    } else {
        PathBuf::from(save_path_opt.unwrap())
    };

    let part_path = PathBuf::from(format!("{}.part", save_path.to_string_lossy()));
    let mut have_pieces = decode_bitfield(bitfield_opt.as_deref(), tm.piece_count);
    if !part_path.exists() {
        have_pieces = vec![false; tm.piece_count];
        item.meta.lock().unwrap().torrent_bitfield = None;
    }

    let storage = TorrentStorage::open(tm, &part_path).map_err(|e| e.to_string())?;

    let mut seg_ranges = Vec::new();
    {
        let mut segs = item.segments.lock().unwrap();
        segs.clear();
        if tm.total_size > 0 {
            let buckets = tm.piece_count.min(64);
            for b in 0..buckets {
                let p_start = b * tm.piece_count / buckets;
                let p_end = ((b + 1) * tm.piece_count / buckets) - 1;
                let byte_start = (p_start as u64) * tm.piece_length;
                let byte_end = (tm.total_size - 1).min(((p_end as u64) + 1) * tm.piece_length - 1);
                let mut verified_bytes = 0u64;
                for p in p_start..=p_end {
                    if have_pieces[p] {
                        verified_bytes += tm.get_piece_size(p);
                    }
                }
                let seg = Arc::new(Mutex::new(Segment {
                    start: byte_start,
                    end: byte_end,
                    downloaded: verified_bytes,
                    assigned: false,
                }));
                segs.push(Arc::clone(&seg));
                seg_ranges.push(SegRange {
                    seg,
                    start: byte_start,
                    end: byte_end,
                });
            }
        }
    }
    let dl = item.get_downloaded();
    item.meta.lock().unwrap().last_bytes = dl;
    ctx.save_items();
    Ok((storage, have_pieces, seg_ranges))
}

fn finish_files(ctx: &Arc<EngineCtx>, item: &Arc<DownloadItem>, tm: &TorrentMeta) -> Result<(), String> {
    let mut dest = PathBuf::from(
        item.meta
            .lock()
            .unwrap()
            .save_path
            .clone()
            .ok_or_else(|| "Missing save path".to_string())?,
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
    if tm.is_multi_file {
        if part.exists() {
            std::fs::rename(&part, &dest).map_err(|e| e.to_string())?;
        } else {
            std::fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
        }
    } else if part.exists() {
        std::fs::rename(&part, &dest).map_err(|e| e.to_string())?;
    } else {
        std::fs::write(&dest, &[]).map_err(|e| e.to_string())?;
    }
    item.segments.lock().unwrap().clear();
    Ok(())
}

async fn announce_completed_best_effort(
    ctx: &Arc<EngineCtx>,
    info_hash: &[u8; 20],
    peer_id: &[u8; 20],
    trackers: &[String],
    port: u16,
    total_size: u64,
    uploaded: u64,
) {
    let ann_port = if port > 0 { port } else { 6881 };
    let _ = tokio::time::timeout(Duration::from_secs(3), async {
        for tr in trackers {
            let _ = torrent_tracker::announce(
                &ctx.http,
                tr,
                info_hash,
                peer_id,
                ann_port,
                total_size,
                0,
                uploaded,
                Some("completed"),
            )
            .await;
        }
    })
    .await;
}

fn request_metadata_pieces(ps: &mut PeerState, count: usize, have: &[bool]) {
    let ut_id = match ps.ut_metadata_id {
        Some(id) => id,
        None => return,
    };
    for i in 0..count {
        if ps.meta_in_flight.len() >= 4 {
            break;
        }
        if !have[i] && !ps.meta_in_flight.contains(&i) {
            ps.meta_in_flight.insert(i);
            let _ = ps.tx.send(torrent_peer::build_metadata_request(ut_id, i));
        }
    }
}

fn peers_avail(peers: &HashMap<usize, PeerState>, meta: &Option<TorrentMeta>) -> Vec<usize> {
    let count = match meta {
        Some(m) => m.piece_count,
        None => return Vec::new(),
    };
    let mut avail = vec![0usize; count];
    for ps in peers.values() {
        for (i, &has) in ps.has_piece.iter().take(count).enumerate() {
            if has {
                avail[i] += 1;
            }
        }
    }
    avail
}

fn schedule_all_peers(
    peers: &mut HashMap<usize, PeerState>,
    meta: &Option<TorrentMeta>,
    have_pieces: &[bool],
    active_pieces: &mut HashMap<usize, PieceWork>,
) {
    if meta.is_none() || have_pieces.iter().all(|&b| b) {
        return;
    }
    let avail = peers_avail(peers, meta);
    let ids: Vec<usize> = peers.keys().copied().collect();
    for pid in ids {
        if let Some(ps) = peers.get_mut(&pid) {
            schedule_peer(pid, ps, meta, have_pieces, active_pieces, &avail);
        }
    }
}

fn schedule_peer(
    pid: usize,
    ps: &mut PeerState,
    meta: &Option<TorrentMeta>,
    have_pieces: &[bool],
    active_pieces: &mut HashMap<usize, PieceWork>,
    avail: &[usize],
) {
    let tm = match meta {
        Some(m) => m,
        None => return,
    };
    let useful = (0..tm.piece_count.min(ps.has_piece.len())).any(|i| !have_pieces[i] && ps.has_piece[i]);
    if useful != ps.am_interested {
        ps.am_interested = useful;
        let _ = ps.tx.send(torrent_peer::build_interested(useful));
    }
    if ps.peer_choking || !useful {
        return;
    }
    while ps.in_flight.len() < MAX_PIPELINE {
        if let Some((p_idx, off, len)) = pick_next_block(pid, ps, tm, have_pieces, active_pieces, avail) {
            let b_idx = (off as usize) / BLOCK_SIZE;
            ps.in_flight.insert((p_idx, b_idx), Instant::now());
            let _ = ps.tx.send(torrent_peer::build_request(p_idx, off, len));
        } else {
            break;
        }
    }
}

fn pick_next_block(
    pid: usize,
    ps: &PeerState,
    tm: &TorrentMeta,
    have_pieces: &[bool],
    active_pieces: &mut HashMap<usize, PieceWork>,
    avail: &[usize],
) -> Option<(usize, u32, u32)> {
    // 1. Continue existing active pieces
    for pw in active_pieces.values_mut() {
        if pw.verifying || have_pieces[pw.index] { continue; }
        if pw.index >= ps.has_piece.len() || !ps.has_piece[pw.index] { continue; }
        for b in 0..pw.num_blocks {
            if !pw.have_block[b] && pw.requested_by[b].is_none() {
                pw.requested_by[b] = Some(pid);
                pw.requested_at[b] = Some(Instant::now());
                let off = b * BLOCK_SIZE;
                let len = (pw.piece_size - off as u64).min(BLOCK_SIZE as u64) as u32;
                return Some((pw.index, off as u32, len));
            }
        }
    }

    // 2. Start rarest-first new piece
    let start_offset = rand::thread_rng().gen_range(0..tm.piece_count.max(1));
    let mut best_piece: Option<usize> = None;
    let mut best_avail = usize::MAX;
    for k in 0..tm.piece_count {
        let p = (start_offset + k) % tm.piece_count;
        if have_pieces[p] || active_pieces.contains_key(&p) { continue; }
        if p >= ps.has_piece.len() || !ps.has_piece[p] { continue; }
        let av = avail.get(p).copied().unwrap_or(0);
        if av > 0 && av < best_avail {
            best_avail = av;
            best_piece = Some(p);
            if av == 1 { break; }
        }
    }
    if let Some(bp) = best_piece {
        let psize = tm.get_piece_size(bp);
        let num_blocks = ((psize + BLOCK_SIZE as u64 - 1) / BLOCK_SIZE as u64) as usize;
        let mut pw = PieceWork {
            index: bp,
            piece_size: psize,
            num_blocks,
            have_block: vec![false; num_blocks],
            have_count: 0,
            requested_by: vec![None; num_blocks],
            requested_at: vec![None; num_blocks],
            bytes_credited: 0,
            verifying: false,
        };
        pw.requested_by[0] = Some(pid);
        pw.requested_at[0] = Some(Instant::now());
        let len = psize.min(BLOCK_SIZE as u64) as u32;
        active_pieces.insert(bp, pw);
        return Some((bp, 0, len));
    }

    // 3. Endgame mode
    for pw in active_pieces.values() {
        if pw.verifying || have_pieces[pw.index] { continue; }
        if pw.index >= ps.has_piece.len() || !ps.has_piece[pw.index] { continue; }
        for b in 0..pw.num_blocks {
            if !pw.have_block[b] && !ps.in_flight.contains_key(&(pw.index, b)) {
                let off = b * BLOCK_SIZE;
                let len = (pw.piece_size - off as u64).min(BLOCK_SIZE as u64) as u32;
                return Some((pw.index, off as u32, len));
            }
        }
    }
    None
}

fn release_peer_requests(ps: &PeerState, active_pieces: &mut HashMap<usize, PieceWork>) {
    for &(p_idx, b_idx) in ps.in_flight.keys() {
        if let Some(pw) = active_pieces.get_mut(&p_idx) {
            if b_idx < pw.num_blocks {
                pw.requested_by[b_idx] = None;
                pw.requested_at[b_idx] = None;
            }
        }
    }
}

fn credit_segment_bytes(seg_ranges: &[SegRange], global_offset: u64, count: u64) {
    for sr in seg_ranges {
        if global_offset >= sr.start && global_offset <= sr.end {
            let mut s = sr.seg.lock().unwrap();
            let cap = s.end - s.start + 1;
            s.downloaded = (s.downloaded + count).min(cap);
            return;
        }
    }
}

fn rollback_segment_bytes(seg_ranges: &[SegRange], global_offset: u64, count: u64) {
    for sr in seg_ranges {
        if global_offset >= sr.start && global_offset <= sr.end {
            let mut s = sr.seg.lock().unwrap();
            s.downloaded = s.downloaded.saturating_sub(count);
            return;
        }
    }
}

fn encode_bitfield(bits: &[bool]) -> String {
    let mut bytes = vec![0u8; (bits.len() + 7) / 8];
    for (i, &b) in bits.iter().enumerate() {
        if b {
            bytes[i / 8] |= 1 << (i % 8);
        }
    }
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn decode_bitfield(b64: Option<&str>, piece_count: usize) -> Vec<bool> {
    let mut bits = vec![false; piece_count];
    let s = match b64 {
        Some(v) if !v.is_empty() => v,
        _ => return bits,
    };
    if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(s) {
        for i in 0..piece_count {
            let idx = i / 8;
            if idx >= bytes.len() {
                break;
            }
            bits[i] = (bytes[idx] & (1 << (i % 8))) != 0;
        }
    }
    bits
}
