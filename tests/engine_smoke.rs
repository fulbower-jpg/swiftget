use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use swiftget::engine::bencode::{self, BVal};
use swiftget::engine::{
    torrent_meta, util, DownloadItem, DownloadManager, DownloadStatus, MagnetLink, TorrentMeta,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};

fn byte_at(i: u64) -> u8 {
    ((i.wrapping_mul(131).wrapping_add((i >> 8).wrapping_mul(7)).wrapping_add(13)) & 0xFF) as u8
}

fn content_is_correct(path: &Path, size: u64) -> bool {
    let data = match std::fs::read(path) {
        Ok(d) => d,
        Err(_) => return false,
    };
    if data.len() as u64 != size {
        return false;
    }
    for (i, &b) in data.iter().enumerate() {
        if b != byte_at(i as u64) {
            return false;
        }
    }
    true
}

struct TestHttpServer {
    port: u16,
    stopped: Arc<AtomicBool>,
}

impl TestHttpServer {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let stopped = Arc::new(AtomicBool::new(false));
        let st_c = Arc::clone(&stopped);
        let flaky_drops = Arc::new(AtomicUsize::new(0));

        tokio::spawn(async move {
            while !st_c.load(Ordering::Relaxed) {
                let (mut sock, _) = match listener.accept().await {
                    Ok(s) => s,
                    Err(_) => break,
                };
                let drops = Arc::clone(&flaky_drops);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let mut got = 0usize;
                    while got < buf.len() {
                        match sock.read(&mut buf[got..]).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => {
                                got += n;
                                if buf[..got].windows(4).any(|w| w == b"\r\n\r\n") {
                                    break;
                                }
                            }
                        }
                    }
                    let head = String::from_utf8_lossy(&buf[..got]);
                    let mut lines = head.lines();
                    let first = lines.next().unwrap_or("");
                    let path = first.split_whitespace().nth(1).unwrap_or("/");
                    let mut range_hdr: Option<String> = None;
                    for l in lines {
                        if l.to_ascii_lowercase().starts_with("range:") {
                            range_hdr = Some(l[6..].trim().to_string());
                        }
                    }

                    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
                    let kind = parts.first().copied().unwrap_or("");
                    let size: u64 = parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);

                    if kind == "missing" {
                        let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                        return;
                    }
                    if kind == "empty" {
                        let _ = sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                        return;
                    }

                    let ranged = matches!(kind, "range" | "named" | "flaky");
                    let mut start = 0u64;
                    let mut end = size.saturating_sub(1);
                    let mut partial = false;
                    if ranged {
                        if let Some(rh) = range_hdr {
                            if let Some(rest) = rh.strip_prefix("bytes=") {
                                let mut sp = rest.split('-');
                                start = sp.next().and_then(|v| v.parse().ok()).unwrap_or(0);
                                if let Some(ev) = sp.next() {
                                    if !ev.is_empty() {
                                        end = end.min(ev.parse().unwrap_or(end));
                                    }
                                }
                                partial = true;
                            }
                        }
                    }

                    let mut hdr = String::new();
                    hdr.push_str(if partial { "HTTP/1.1 206 Partial Content\r\n" } else { "HTTP/1.1 200 OK\r\n" });
                    hdr.push_str("Content-Type: application/octet-stream\r\nConnection: close\r\n");
                    if kind != "unknown" {
                        hdr.push_str(&format!("Content-Length: {}\r\n", end - start + 1));
                    }
                    if ranged {
                        hdr.push_str("Accept-Ranges: bytes\r\n");
                    }
                    if partial {
                        hdr.push_str(&format!("Content-Range: bytes {}-{}/{}\r\n", start, end, size));
                    }
                    if kind == "named" {
                        hdr.push_str("Content-Disposition: attachment; filename=\"my report (final).pdf\"\r\n");
                    }
                    hdr.push_str("\r\n");
                    if sock.write_all(hdr.as_bytes()).await.is_err() {
                        return;
                    }

                    let total = end - start + 1;
                    let mut stop_after = total;
                    if kind == "flaky" && total > 400_000 && drops.fetch_add(1, Ordering::Relaxed) < 6 {
                        stop_after = total * 4 / 10;
                    }

                    let mut chunk = vec![0u8; 32 * 1024];
                    let mut sent = 0u64;
                    while sent < stop_after {
                        let n = (chunk.len() as u64).min(stop_after - sent) as usize;
                        for i in 0..n {
                            chunk[i] = byte_at(start + sent + i as u64);
                        }
                        if sock.write_all(&chunk[..n]).await.is_err() {
                            return;
                        }
                        sent += n as u64;
                    }
                });
            }
        });
        Self { port, stopped }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}/{}", self.port, path)
    }
}

impl Drop for TestHttpServer {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
    }
}

struct TestTorrentSwarm {
    torrent_bytes: Vec<u8>,
    meta: TorrentMeta,
    udp_tracker_url: String,
    dht_port: u16,
    stopped: Arc<AtomicBool>,
}

impl TestTorrentSwarm {
    async fn start(
        name: &str,
        file_sizes: &[u64],
        file_names: Option<&[&str]>,
        piece_length: usize,
        include_bad_peer: bool,
        throttle_ms_per_block: u64,
        tracker_kind: &str,
    ) -> Self {
        let total: u64 = file_sizes.iter().sum();
        let mut raw = vec![0u8; total as usize];
        for (i, b) in raw.iter_mut().enumerate() {
            *b = byte_at(i as u64);
        }
        let raw_data = Arc::new(raw);

        let seeder_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let seeder_port = seeder_listener.local_addr().unwrap().port();

        let bad_listener = if include_bad_peer {
            Some(TcpListener::bind("127.0.0.1:0").await.unwrap())
        } else {
            None
        };
        let bad_port = bad_listener.as_ref().map(|l| l.local_addr().unwrap().port());

        let http_tracker = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http_tracker_port = http_tracker.local_addr().unwrap().port();

        let udp_tracker = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let udp_tracker_port = udp_tracker.local_addr().unwrap().port();

        let dht_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let dht_port = dht_sock.local_addr().unwrap().port();

        let piece_count = ((total as usize) + piece_length - 1) / piece_length;
        let mut pieces = vec![0u8; piece_count * 20];
        for p in 0..piece_count {
            let off = p * piece_length;
            let len = piece_length.min(raw_data.len() - off);
            let h = util::sha1_bytes(&raw_data[off..off + len]);
            pieces[p * 20..p * 20 + 20].copy_from_slice(&h);
        }

        let mut info = BTreeMap::new();
        info.insert(b"name".to_vec(), bencode::bstr(name));
        info.insert(b"piece length".to_vec(), BVal::Int(piece_length as i64));
        info.insert(b"pieces".to_vec(), BVal::Bytes(pieces));
        if let Some(names) = file_names {
            let mut fl = Vec::new();
            for (i, &sz) in file_sizes.iter().enumerate() {
                let mut fd = BTreeMap::new();
                fd.insert(b"length".to_vec(), BVal::Int(sz as i64));
                let parts: Vec<BVal> = names[i].split('/').map(bencode::bstr).collect();
                fd.insert(b"path".to_vec(), BVal::List(parts));
                fl.push(BVal::Dict(fd));
            }
            info.insert(b"files".to_vec(), BVal::List(fl));
        } else {
            info.insert(b"length".to_vec(), BVal::Int(file_sizes[0] as i64));
        }

        let http_tracker_url = format!("http://127.0.0.1:{}/announce", http_tracker_port);
        let udp_tracker_url = format!("udp://127.0.0.1:{}/announce", udp_tracker_port);
        let ann = if tracker_kind == "udp" {
            udp_tracker_url.clone()
        } else {
            http_tracker_url.clone()
        };

        let mut root = BTreeMap::new();
        root.insert(b"announce".to_vec(), bencode::bstr(&ann));
        root.insert(b"info".to_vec(), BVal::Dict(info));
        let torrent_bytes = bencode::encode(&BVal::Dict(root));
        let meta = TorrentMeta::parse_torrent_bytes(&torrent_bytes).unwrap();

        let stopped = Arc::new(AtomicBool::new(false));
        let corrupt_sent = Arc::new(AtomicBool::new(false));

        // Compact peers
        let mut compact_peers = Vec::new();
        if let Some(bp) = bad_port {
            compact_peers.extend_from_slice(&[127, 0, 0, 1]);
            compact_peers.extend_from_slice(&bp.to_be_bytes());
        }
        compact_peers.extend_from_slice(&[127, 0, 0, 1]);
        compact_peers.extend_from_slice(&seeder_port.to_be_bytes());

        // Seeder accept loop
        spawn_peer_accept(
            seeder_listener,
            Arc::clone(&raw_data),
            meta.clone(),
            torrent_meta::new_peer_id(),
            false,
            Arc::clone(&corrupt_sent),
            throttle_ms_per_block,
            Arc::clone(&stopped),
        );
        if let Some(bl) = bad_listener {
            spawn_peer_accept(
                bl,
                Arc::clone(&raw_data),
                meta.clone(),
                torrent_meta::new_peer_id(),
                true,
                Arc::clone(&corrupt_sent),
                throttle_ms_per_block,
                Arc::clone(&stopped),
            );
        }

        // HTTP tracker loop
        {
            let st_c = Arc::clone(&stopped);
            let cp = compact_peers.clone();
            tokio::spawn(async move {
                while !st_c.load(Ordering::Relaxed) {
                    let (mut sock, _) = match http_tracker.accept().await {
                        Ok(s) => s,
                        Err(_) => break,
                    };
                    let cp_c = cp.clone();
                    tokio::spawn(async move {
                        let mut buf = [0u8; 2048];
                        let _ = sock.read(&mut buf).await;
                        let mut d = BTreeMap::new();
                        d.insert(b"interval".to_vec(), BVal::Int(60));
                        d.insert(b"peers".to_vec(), BVal::Bytes(cp_c));
                        let body = bencode::encode(&BVal::Dict(d));
                        let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        let _ = sock.write_all(&body).await;
                    });
                }
            });
        }

        // UDP tracker loop
        {
            let st_c = Arc::clone(&stopped);
            let cp = compact_peers.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                while !st_c.load(Ordering::Relaxed) {
                    if let Ok((n, from)) = udp_tracker.recv_from(&mut buf).await {
                        if n >= 16 {
                            let action = i32::from_be_bytes(buf[8..12].try_into().unwrap());
                            let tx = &buf[12..16];
                            if action == 0 {
                                let mut out = [0u8; 16];
                                out[4..8].copy_from_slice(tx);
                                out[8..16].copy_from_slice(&0x1122334455667788i64.to_be_bytes());
                                let _ = udp_tracker.send_to(&out, from).await;
                            } else if action == 1 && n >= 98 {
                                let mut out = vec![0u8; 20 + cp.len()];
                                out[0..4].copy_from_slice(&1i32.to_be_bytes());
                                out[4..8].copy_from_slice(tx);
                                out[8..12].copy_from_slice(&60i32.to_be_bytes());
                                out[12..16].copy_from_slice(&1i32.to_be_bytes());
                                out[16..20].copy_from_slice(&1i32.to_be_bytes());
                                out[20..].copy_from_slice(&cp);
                                let _ = udp_tracker.send_to(&out, from).await;
                            }
                        }
                    }
                }
            });
        }

        // DHT node loop
        {
            let st_c = Arc::clone(&stopped);
            let cp = compact_peers;
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let nid = b"12345678901234567890".to_vec();
                while !st_c.load(Ordering::Relaxed) {
                    if let Ok((n, from)) = dht_sock.recv_from(&mut buf).await {
                        if let Ok(val) = bencode::decode(&buf[..n]) {
                            if val.dict_str("q").as_deref() == Some("get_peers") {
                                let tx = val.dict_bytes("t").unwrap_or(b"\x01").to_vec();
                                let values: Vec<BVal> = cp.chunks_exact(6).map(|c| BVal::Bytes(c.to_vec())).collect();
                                let mut r = BTreeMap::new();
                                r.insert(b"id".to_vec(), BVal::Bytes(nid.clone()));
                                r.insert(b"token".to_vec(), BVal::Bytes(b"tok".to_vec()));
                                r.insert(b"values".to_vec(), BVal::List(values));
                                let mut msg = BTreeMap::new();
                                msg.insert(b"t".to_vec(), BVal::Bytes(tx));
                                msg.insert(b"y".to_vec(), bencode::bstr("r"));
                                msg.insert(b"r".to_vec(), BVal::Dict(r));
                                let reply = bencode::encode(&BVal::Dict(msg));
                                let _ = dht_sock.send_to(&reply, from).await;
                            }
                        }
                    }
                }
            });
        }

        Self {
            torrent_bytes,
            meta,
            udp_tracker_url,
            dht_port,
            stopped,
        }
    }
}

impl Drop for TestTorrentSwarm {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
    }
}

fn spawn_peer_accept(
    listener: TcpListener,
    raw_data: Arc<Vec<u8>>,
    meta: TorrentMeta,
    pid: [u8; 20],
    is_bad: bool,
    corrupt_sent: Arc<AtomicBool>,
    throttle_ms: u64,
    stopped: Arc<AtomicBool>,
) {
    tokio::spawn(async move {
        while !stopped.load(Ordering::Relaxed) {
            let (sock, _) = match listener.accept().await {
                Ok(s) => s,
                Err(_) => break,
            };
            let rd = Arc::clone(&raw_data);
            let m = meta.clone();
            let cs = Arc::clone(&corrupt_sent);
            let st = Arc::clone(&stopped);
            tokio::spawn(serve_peer(sock, rd, m, pid, is_bad, cs, throttle_ms, st));
        }
    });
}

async fn send_peer_msg(sock: &mut TcpStream, msg_id: u8, ext_id: Option<u8>, body: &[u8]) -> Result<(), ()> {
    let total = 1 + if ext_id.is_some() { 1 } else { 0 } + body.len();
    let mut pkt = Vec::with_capacity(4 + total);
    pkt.extend_from_slice(&(total as i32).to_be_bytes());
    pkt.push(msg_id);
    if let Some(eid) = ext_id {
        pkt.push(eid);
    }
    pkt.extend_from_slice(body);
    sock.write_all(&pkt).await.map_err(|_| ())
}

async fn serve_peer(
    mut sock: TcpStream,
    raw_data: Arc<Vec<u8>>,
    meta: TorrentMeta,
    pid: [u8; 20],
    is_bad: bool,
    corrupt_sent: Arc<AtomicBool>,
    throttle_ms: u64,
    stopped: Arc<AtomicBool>,
) {
    let mut hs_in = [0u8; 68];
    if sock.read_exact(&mut hs_in).await.is_err() {
        return;
    }
    let mut hs_out = [0u8; 68];
    hs_out[0] = 19;
    hs_out[1..20].copy_from_slice(b"BitTorrent protocol");
    hs_out[25] = 0x10;
    hs_out[28..48].copy_from_slice(&meta.info_hash);
    hs_out[48..68].copy_from_slice(&pid);
    if sock.write_all(&hs_out).await.is_err() {
        return;
    }

    let mut m_dict = BTreeMap::new();
    m_dict.insert(b"ut_metadata".to_vec(), BVal::Int(1));
    let mut ext_root = BTreeMap::new();
    ext_root.insert(b"m".to_vec(), BVal::Dict(m_dict));
    ext_root.insert(b"metadata_size".to_vec(), BVal::Int(meta.raw_info_bytes.len() as i64));
    let ext_body = bencode::encode(&BVal::Dict(ext_root));
    if send_peer_msg(&mut sock, 20, Some(0), &ext_body).await.is_err() {
        return;
    }

    let bf_len = (meta.piece_count + 7) / 8;
    let mut bf = vec![0u8; bf_len];
    if is_bad {
        bf[0] = 0x80;
    } else {
        for i in 0..meta.piece_count {
            bf[i / 8] |= 0x80 >> (i % 8);
        }
    }
    if send_peer_msg(&mut sock, 5, None, &bf).await.is_err() {
        return;
    }
    if send_peer_msg(&mut sock, 1, None, &[]).await.is_err() {
        return;
    }

    let mut peer_ut_meta_id = 1u8;
    let mut len_buf = [0u8; 4];
    while !stopped.load(Ordering::Relaxed) {
        if sock.read_exact(&mut len_buf).await.is_err() {
            return;
        }
        let len = i32::from_be_bytes(len_buf);
        if len == 0 {
            continue;
        }
        if len < 0 || len > 2 * 1024 * 1024 {
            return;
        }
        let mut payload = vec![0u8; len as usize];
        if sock.read_exact(&mut payload).await.is_err() {
            return;
        }
        match payload[0] {
            6 if payload.len() >= 13 => {
                let idx = u32::from_be_bytes(payload[1..5].try_into().unwrap()) as usize;
                let begin = u32::from_be_bytes(payload[5..9].try_into().unwrap()) as usize;
                let rlen = u32::from_be_bytes(payload[9..13].try_into().unwrap()) as usize;
                let off = idx * (meta.piece_length as usize) + begin;
                if off + rlen <= raw_data.len() {
                    if throttle_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(throttle_ms)).await;
                    }
                    let mut resp = vec![0u8; 8 + rlen];
                    resp[0..4].copy_from_slice(&(idx as u32).to_be_bytes());
                    resp[4..8].copy_from_slice(&(begin as u32).to_be_bytes());
                    resp[8..].copy_from_slice(&raw_data[off..off + rlen]);
                    if is_bad && idx == 0 && !corrupt_sent.swap(true, Ordering::SeqCst) {
                        resp[8] ^= 0xFF;
                    }
                    if send_peer_msg(&mut sock, 7, None, &resp).await.is_err() {
                        return;
                    }
                }
            }
            20 if payload.len() >= 2 => {
                let eid = payload[1];
                if eid == 0 {
                    if let Ok(d) = bencode::decode(&payload[2..]) {
                        if let Some(id) = d.dict_get("m").and_then(|m| m.dict_int("ut_metadata")) {
                            peer_ut_meta_id = id as u8;
                        }
                    }
                } else if eid == 1 {
                    if let Ok(d) = bencode::decode(&payload[2..]) {
                        if d.dict_int("msg_type") == Some(0) {
                            let p = d.dict_int("piece").unwrap_or(0) as usize;
                            let p_off = p * 16384;
                            if p_off < meta.raw_info_bytes.len() {
                                let p_len = 16384.min(meta.raw_info_bytes.len() - p_off);
                                let mut hdr_d = BTreeMap::new();
                                hdr_d.insert(b"msg_type".to_vec(), BVal::Int(1));
                                hdr_d.insert(b"piece".to_vec(), BVal::Int(p as i64));
                                hdr_d.insert(b"total_size".to_vec(), BVal::Int(meta.raw_info_bytes.len() as i64));
                                let hdr = bencode::encode(&BVal::Dict(hdr_d));
                                let mut body = Vec::with_capacity(hdr.len() + p_len);
                                body.extend_from_slice(&hdr);
                                body.extend_from_slice(&meta.raw_info_bytes[p_off..p_off + p_len]);
                                if send_peer_msg(&mut sock, 20, Some(peer_ut_meta_id), &body).await.is_err() {
                                    return;
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn new_mgr(dir: &Path, conns: usize) -> Arc<DownloadManager> {
    let m = DownloadManager::new(Some(dir.join("data")));
    {
        let mut s = m.ctx.settings.lock().unwrap();
        s.default_folder = dir.join("out").to_string_lossy().to_string();
        s.max_connections = conns;
        s.speed_limit_kbps = 0;
        s.enable_dht = false;
        s.torrent_port = 0;
    }
    m.ctx.limiter.set_limit_kbps(0);
    m
}

async fn wait_for<F: Fn() -> bool>(cond: F, secs: u64) -> bool {
    let start = Instant::now();
    while start.elapsed().as_secs() < secs {
        if cond() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    cond()
}

fn finished(it: &DownloadItem) -> bool {
    matches!(it.status(), DownloadStatus::Complete | DownloadStatus::Error)
}

#[tokio::test]
async fn engine_smoke_suite() {
    let root = std::env::temp_dir().join(format!("swiftget-rs-smoke-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    let srv = TestHttpServer::start().await;

    // 1. Range download, 8 connections
    println!("- 1. range download, 8 connections");
    {
        let dir = root.join("t1");
        let m = new_mgr(&dir, 8);
        let size = 12_000_000u64;
        let it = m.add(&srv.url(&format!("range/{}/movie.mkv", size)), None, false, None, None, None);
        m.start(&it);
        assert!(wait_for(|| finished(&it), 60).await);
        let meta = it.meta.lock().unwrap().clone();
        assert_eq!(meta.status, DownloadStatus::Complete, "range err: {:?}", meta.error);
        assert!(meta.supports_range && meta.total_size == size as i64);
        let sp = PathBuf::from(meta.save_path.unwrap());
        assert!(sp.to_string_lossy().contains("Video"));
        assert!(content_is_correct(&sp, size));
        assert!(!PathBuf::from(format!("{}.part", sp.display())).exists());
        m.shutdown().await;
    }

    // 2. Small file
    {
        let dir = root.join("t2");
        let m = new_mgr(&dir, 8);
        let it = m.add(&srv.url("range/100000/notes.pdf"), None, false, None, None, None);
        m.start(&it);
        assert!(wait_for(|| finished(&it), 30).await);
        let sp = PathBuf::from(it.meta.lock().unwrap().save_path.clone().unwrap());
        assert_eq!(it.status(), DownloadStatus::Complete);
        assert!(sp.to_string_lossy().contains("Documents"));
        assert!(content_is_correct(&sp, 100_000));
        m.shutdown().await;
    }

    // 3. Server without Range
    {
        let dir = root.join("t3");
        let m = new_mgr(&dir, 8);
        let it = m.add(&srv.url("norange/3000000/setup.exe"), None, false, None, None, None);
        m.start(&it);
        assert!(wait_for(|| finished(&it), 30).await);
        let meta = it.meta.lock().unwrap().clone();
        assert_eq!(meta.status, DownloadStatus::Complete);
        assert!(!meta.supports_range);
        assert!(content_is_correct(Path::new(&meta.save_path.unwrap()), 3_000_000));
        m.shutdown().await;
    }

    // 4. Unknown size
    {
        let dir = root.join("t4");
        let m = new_mgr(&dir, 8);
        let it = m.add(&srv.url("unknown/2000000/stream.bin"), None, false, None, None, None);
        m.start(&it);
        assert!(wait_for(|| finished(&it), 30).await);
        let meta = it.meta.lock().unwrap().clone();
        assert_eq!(meta.status, DownloadStatus::Complete);
        assert_eq!(meta.total_size, 2_000_000);
        assert!(content_is_correct(Path::new(&meta.save_path.unwrap()), 2_000_000));
        m.shutdown().await;
    }

    // 5. Content-Disposition file name
    {
        let dir = root.join("t5");
        let m = new_mgr(&dir, 8);
        let it = m.add(&srv.url("named/150000/download?id=7"), None, false, None, None, None);
        m.start(&it);
        assert!(wait_for(|| finished(&it), 30).await);
        assert_eq!(it.status(), DownloadStatus::Complete);
        assert_eq!(it.meta.lock().unwrap().file_name, "my report (final).pdf");
        m.shutdown().await;
    }

    // 6. Empty file
    {
        let dir = root.join("t6");
        let m = new_mgr(&dir, 8);
        let it = m.add(&srv.url("empty/0/blank.txt"), None, false, None, None, None);
        m.start(&it);
        assert!(wait_for(|| finished(&it), 30).await);
        assert_eq!(it.status(), DownloadStatus::Complete);
        let sp = it.meta.lock().unwrap().save_path.clone().unwrap();
        assert_eq!(std::fs::metadata(sp).unwrap().len(), 0);
        m.shutdown().await;
    }

    // 7. 404 Error
    {
        let dir = root.join("t7");
        let m = new_mgr(&dir, 8);
        let it = m.add(&srv.url("missing/0/nothing.zip"), None, false, None, None, None);
        m.start(&it);
        assert!(wait_for(|| finished(&it), 30).await);
        assert_eq!(it.status(), DownloadStatus::Error);
        assert!(it.meta.lock().unwrap().error.as_deref().unwrap_or("").contains("404"));
        m.shutdown().await;
    }

    // 8. Flaky cut-off connections
    println!("- 8. flaky cut-off connections");
    {
        let dir = root.join("t8");
        let m = new_mgr(&dir, 8);
        let size = 16_000_000u64;
        let it = m.add(&srv.url(&format!("flaky/{}/big.zip", size)), None, false, None, None, None);
        m.start(&it);
        assert!(wait_for(|| finished(&it), 90).await);
        assert_eq!(it.status(), DownloadStatus::Complete);
        let sp = it.meta.lock().unwrap().save_path.clone().unwrap();
        assert!(content_is_correct(Path::new(&sp), size));
        m.shutdown().await;
    }

    // 9. Same name twice -> (1)
    {
        let dir = root.join("t9");
        let m = new_mgr(&dir, 4);
        let a = m.add(&srv.url("range/50000/same.zip"), None, false, None, None, None);
        m.start(&a);
        assert!(wait_for(|| finished(&a), 30).await);
        let b = m.add(&srv.url("range/50000/same.zip"), None, false, None, None, None);
        m.start(&b);
        assert!(wait_for(|| finished(&b), 30).await);
        assert_eq!(a.status(), DownloadStatus::Complete);
        assert_eq!(b.status(), DownloadStatus::Complete);
        assert_eq!(b.meta.lock().unwrap().file_name, "same (1).zip");
        m.shutdown().await;
    }

    // 10. Pause, restart app, resume
    println!("- 10. pause, restart, resume");
    {
        let dir = root.join("t10");
        let size = 24_000_000u64;
        let m = new_mgr(&dir, 8);
        m.ctx.settings.lock().unwrap().speed_limit_kbps = 4000;
        m.ctx.limiter.set_limit_kbps(4000);
        let it = m.add(&srv.url(&format!("range/{}/big.zip", size)), None, false, None, None, None);
        m.start(&it);
        assert!(wait_for(|| it.get_downloaded() > 5_000_000, 30).await);
        m.stop(&it);
        assert!(wait_for(|| it.status() == DownloadStatus::Stopped, 10).await);
        let partial = it.get_downloaded();
        assert!(partial > 0 && partial < size);
        m.shutdown().await;

        let m2 = DownloadManager::new(Some(dir.join("data")));
        m2.ctx.settings.lock().unwrap().speed_limit_kbps = 0;
        m2.ctx.limiter.set_limit_kbps(0);
        let it2 = m2.get_items().into_iter().next().unwrap();
        assert_eq!(it2.status(), DownloadStatus::Stopped);
        assert_eq!(it2.get_downloaded(), partial);
        m2.start(&it2);
        assert!(wait_for(|| finished(&it2), 60).await);
        assert_eq!(it2.status(), DownloadStatus::Complete);
        let sp = it2.meta.lock().unwrap().save_path.clone().unwrap();
        assert!(content_is_correct(Path::new(&sp), size));
        m2.shutdown().await;
    }

    // 11. Bencode and Magnet parsing (hex & base32)
    {
        let mut d = BTreeMap::new();
        d.insert(b"num".to_vec(), BVal::Int(42));
        d.insert(b"str".to_vec(), bencode::bstr("hello"));
        let enc = bencode::encode(&BVal::Dict(d));
        let dec = bencode::decode(&enc).unwrap();
        assert_eq!(dec.dict_int("num"), Some(42));
        assert_eq!(dec.dict_str("str").as_deref(), Some("hello"));

        let hex_hash = "0123456789abcdef0123456789abcdef01234567";
        let m_hex = MagnetLink::parse(&format!(
            "magnet:?xt=urn:btih:{}&dn=Test+File&tr=http%3A%2F%2Ft.local%2Fann",
            hex_hash
        ))
        .unwrap();
        assert_eq!(m_hex.info_hash_hex, hex_hash);
        assert_eq!(m_hex.display_name.as_deref(), Some("Test File"));
        assert_eq!(m_hex.trackers.len(), 1);

        let m_b32 = MagnetLink::parse("magnet:?xt=urn:btih:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA").unwrap();
        assert_eq!(m_b32.info_hash_hex, "0000000000000000000000000000000000000000");
    }

    // 12. Single-file .torrent download
    println!("- 12. single-file .torrent");
    {
        let dir = root.join("t12");
        std::fs::create_dir_all(&dir).unwrap();
        let size = 512 * 1024;
        let swarm = TestTorrentSwarm::start("ubuntu-test.iso", &[size], None, 65536, false, 0, "http").await;
        let tpath = dir.join("test.torrent");
        std::fs::write(&tpath, &swarm.torrent_bytes).unwrap();

        let m = new_mgr(&dir, 8);
        let it = m.add(&tpath.to_string_lossy(), None, false, None, None, None);
        assert!(it.meta.lock().unwrap().is_torrent);
        assert_eq!(it.meta.lock().unwrap().total_size, size as i64);
        m.start(&it);
        assert!(wait_for(|| finished(&it), 30).await);
        assert_eq!(it.status(), DownloadStatus::Complete);
        let sp = it.meta.lock().unwrap().save_path.clone().unwrap();
        assert!(content_is_correct(Path::new(&sp), size));
        assert!(!Path::new(&format!("{}.part", sp)).exists());
        m.shutdown().await;
    }

    // 13. Multi-file .torrent with corrupt piece recovery + remove cleanup
    println!("- 13. multi-file .torrent + corrupt recovery");
    {
        let dir = root.join("t13");
        std::fs::create_dir_all(&dir).unwrap();
        let sizes = [180_000u64, 220_000u64];
        let names = ["sub/part1.bin", "part2.bin"];
        let swarm = TestTorrentSwarm::start("BundleFolder", &sizes, Some(&names), 65536, true, 0, "http").await;
        let tpath = dir.join("bundle.torrent");
        std::fs::write(&tpath, &swarm.torrent_bytes).unwrap();

        let m = new_mgr(&dir, 8);
        let it = m.add(&tpath.to_string_lossy(), None, false, None, None, None);
        m.start(&it);
        assert!(wait_for(|| finished(&it), 30).await);
        assert_eq!(it.status(), DownloadStatus::Complete);
        let sp = PathBuf::from(it.meta.lock().unwrap().save_path.clone().unwrap());
        let tcache = PathBuf::from(it.meta.lock().unwrap().torrent_file_path.clone().unwrap());
        let f1 = std::fs::read(sp.join("sub").join("part1.bin")).unwrap();
        let f2 = std::fs::read(sp.join("part2.bin")).unwrap();
        let mut combined = Vec::new();
        combined.extend_from_slice(&f1);
        combined.extend_from_slice(&f2);
        assert_eq!(combined.len(), (sizes[0] + sizes[1]) as usize);
        for (i, &b) in combined.iter().enumerate() {
            assert_eq!(b, byte_at(i as u64));
        }

        m.remove_async(&it, true).await;
        assert!(!sp.exists() && !tcache.exists());
        m.shutdown().await;
    }

    // 14. Magnet via UDP tracker + BEP 9 metadata exchange
    println!("- 14. magnet via UDP tracker + BEP 9");
    {
        let dir = root.join("t14");
        std::fs::create_dir_all(&dir).unwrap();
        let size = 320 * 1024;
        let swarm = TestTorrentSwarm::start("magnet-udp.zip", &[size], None, 65536, false, 0, "udp").await;
        let tr_enc = util::url_encode_bytes(swarm.udp_tracker_url.as_bytes());
        let magnet = format!("magnet:?xt=urn:btih:{}&dn=magnet-udp.zip&tr={}", swarm.meta.info_hash_hex, tr_enc);

        let m = new_mgr(&dir, 8);
        let it = m.add(&magnet, None, false, None, None, None);
        m.start(&it);
        assert!(wait_for(|| finished(&it), 30).await);
        assert_eq!(it.status(), DownloadStatus::Complete);
        let sp = it.meta.lock().unwrap().save_path.clone().unwrap();
        assert!(content_is_correct(Path::new(&sp), size));
        let tcache = it.meta.lock().unwrap().torrent_file_path.clone().unwrap();
        assert!(Path::new(&tcache).exists());
        m.shutdown().await;
    }

    // 15. Magnet via DHT + pause, restart app, resume
    println!("- 15. magnet via DHT + pause/resume");
    {
        let dir = root.join("t15");
        std::fs::create_dir_all(&dir).unwrap();
        let size = 768 * 1024;
        let swarm = TestTorrentSwarm::start("dht-resume.bin", &[size], None, 65536, false, 25, "http").await;
        let magnet = format!("magnet:?xt=urn:btih:{}&dn=dht-resume.bin", swarm.meta.info_hash_hex);

        let dht_addr: SocketAddr = format!("127.0.0.1:{}", swarm.dht_port).parse().unwrap();
        let m = new_mgr(&dir, 8);
        m.ctx.settings.lock().unwrap().enable_dht = true;
        m.set_dht_bootstrap(vec![dht_addr]);

        let it = m.add(&magnet, None, false, None, None, None);
        m.start(&it);
        assert!(
            wait_for(
                || {
                    let ready = {
                        let meta = it.meta.lock().unwrap();
                        meta.probed && meta.torrent_bitfield.is_some()
                    };
                    ready && it.get_downloaded() >= 131072
                },
                20
            )
            .await
        );
        m.stop(&it);
        assert!(wait_for(|| it.status() == DownloadStatus::Stopped, 10).await);
        m.shutdown().await;

        let m2 = DownloadManager::new(Some(dir.join("data")));
        m2.ctx.settings.lock().unwrap().enable_dht = true;
        m2.ctx.settings.lock().unwrap().torrent_port = 0;
        m2.set_dht_bootstrap(vec![dht_addr]);
        let it2 = m2.get_items().into_iter().next().unwrap();
        {
            let meta = it2.meta.lock().unwrap();
            assert!(meta.probed && meta.torrent_bitfield.is_some());
        }
        m2.start(&it2);
        assert!(wait_for(|| finished(&it2), 30).await);
        assert_eq!(it2.status(), DownloadStatus::Complete);
        let sp = it2.meta.lock().unwrap().save_path.clone().unwrap();
        assert!(content_is_correct(Path::new(&sp), size));
        m2.shutdown().await;
    }

    let _ = std::fs::remove_dir_all(&root);
}
