use super::bencode;
use super::util;
use rand::Rng;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;
use tokio::net::UdpSocket;

#[derive(Debug, Clone)]
pub struct TrackerResult {
    pub interval_seconds: u64,
    pub peers: Vec<SocketAddr>,
    pub failure_reason: Option<String>,
}

pub async fn announce(
    http: &reqwest::Client,
    tracker_url: &str,
    info_hash: &[u8; 20],
    peer_id: &[u8; 20],
    port: u16,
    downloaded: u64,
    left: u64,
    uploaded: u64,
    event: Option<&str>,
) -> Result<TrackerResult, String> {
    let uri = url::Url::parse(tracker_url).map_err(|e| format!("Invalid tracker URL: {}", e))?;
    match uri.scheme() {
        "http" | "https" => {
            http_announce(http, &uri, info_hash, peer_id, port, downloaded, left, uploaded, event)
                .await
        }
        "udp" => {
            udp_announce(&uri, info_hash, peer_id, port, downloaded, left, uploaded, event).await
        }
        other => Err(format!("Unsupported tracker scheme: {}", other)),
    }
}

async fn http_announce(
    http: &reqwest::Client,
    uri: &url::Url,
    info_hash: &[u8; 20],
    peer_id: &[u8; 20],
    port: u16,
    downloaded: u64,
    left: u64,
    uploaded: u64,
    event: Option<&str>,
) -> Result<TrackerResult, String> {
    let sep = if uri.query().is_some() { '&' } else { '?' };
    let mut full = format!(
        "{}{}info_hash={}&peer_id={}&port={}&uploaded={}&downloaded={}&left={}&compact=1&numwant=80",
        uri.as_str(),
        sep,
        util::url_encode_bytes(info_hash),
        util::url_encode_bytes(peer_id),
        port,
        uploaded,
        downloaded,
        left
    );
    if let Some(ev) = event {
        if !ev.is_empty() {
            full.push_str("&event=");
            full.push_str(ev);
        }
    }

    let resp = tokio::time::timeout(Duration::from_secs(12), http.get(&full).send())
        .await
        .map_err(|_| "HTTP tracker timeout".to_string())?
        .map_err(|e| format!("HTTP tracker error: {}", e))?;

    if !resp.status().is_success() {
        return Err(format!("Tracker returned HTTP {}", resp.status()));
    }
    let body = tokio::time::timeout(Duration::from_secs(12), resp.bytes())
        .await
        .map_err(|_| "HTTP tracker body timeout".to_string())?
        .map_err(|e| format!("HTTP tracker read error: {}", e))?;

    let val = bencode::decode(&body)?;
    if let Some(fail) = val.dict_str("failure reason") {
        if !fail.is_empty() {
            return Ok(TrackerResult {
                interval_seconds: 1800,
                peers: Vec::new(),
                failure_reason: Some(fail),
            });
        }
    }

    let interval = val.dict_int("interval").unwrap_or(1800).clamp(60, 7200) as u64;
    let mut peers = Vec::new();
    if let Some(p_val) = val.dict_get("peers") {
        if let Some(compact) = p_val.as_bytes() {
            parse_compact_peers4(compact, &mut peers);
        } else if let Some(list) = p_val.as_list() {
            for item in list {
                if let (Some(ip_s), Some(p)) = (item.dict_str("ip"), item.dict_int("port")) {
                    if p > 0 && p <= 65535 {
                        if let Ok(ip) = ip_s.parse::<IpAddr>() {
                            peers.push(SocketAddr::new(ip, p as u16));
                        }
                    }
                }
            }
        }
    }
    if let Some(peers6) = val.dict_bytes("peers6") {
        parse_compact_peers6(peers6, &mut peers);
    }

    Ok(TrackerResult {
        interval_seconds: interval,
        peers,
        failure_reason: None,
    })
}

async fn udp_announce(
    uri: &url::Url,
    info_hash: &[u8; 20],
    peer_id: &[u8; 20],
    port: u16,
    downloaded: u64,
    left: u64,
    uploaded: u64,
    event: Option<&str>,
) -> Result<TrackerResult, String> {
    let host = uri.host_str().ok_or_else(|| "UDP tracker missing host".to_string())?;
    let t_port = uri.port().unwrap_or(80);
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, t_port))
        .await
        .map_err(|e| format!("DNS failed: {}", e))?
        .collect();
    let target = addrs
        .iter()
        .find(|a| a.is_ipv4())
        .or_else(|| addrs.first())
        .copied()
        .ok_or_else(|| "No address for UDP tracker".to_string())?;

    let bind_addr: SocketAddr = if target.is_ipv4() {
        "0.0.0.0:0".parse().unwrap()
    } else {
        "[::]:0".parse().unwrap()
    };
    let udp = UdpSocket::bind(bind_addr)
        .await
        .map_err(|e| format!("UDP bind failed: {}", e))?;
    udp.connect(target)
        .await
        .map_err(|e| format!("UDP connect failed: {}", e))?;

    let (tx1, key_val, tx2) = {
        let mut rng = rand::thread_rng();
        (rng.gen::<i32>(), rng.gen::<i32>(), rng.gen::<i32>())
    };

    let mut conn_req = [0u8; 16];
    conn_req[0..8].copy_from_slice(&0x0000_0417_2710_1980i64.to_be_bytes());
    conn_req[8..12].copy_from_slice(&0i32.to_be_bytes());
    conn_req[12..16].copy_from_slice(&tx1.to_be_bytes());

    let conn_resp = send_recv_udp(&udp, &conn_req, 16).await?;
    let act1 = i32::from_be_bytes(conn_resp[0..4].try_into().unwrap());
    let rtx1 = i32::from_be_bytes(conn_resp[4..8].try_into().unwrap());
    if act1 != 0 || rtx1 != tx1 {
        return Err("Invalid UDP tracker connect response".into());
    }
    let conn_id = i64::from_be_bytes(conn_resp[8..16].try_into().unwrap());

    let ev_code: i32 = match event {
        Some("completed") => 1,
        Some("started") => 2,
        Some("stopped") => 3,
        _ => 0,
    };

    let mut ann_req = [0u8; 98];
    ann_req[0..8].copy_from_slice(&conn_id.to_be_bytes());
    ann_req[8..12].copy_from_slice(&1i32.to_be_bytes());
    ann_req[12..16].copy_from_slice(&tx2.to_be_bytes());
    ann_req[16..36].copy_from_slice(info_hash);
    ann_req[36..56].copy_from_slice(peer_id);
    ann_req[56..64].copy_from_slice(&(downloaded as i64).to_be_bytes());
    ann_req[64..72].copy_from_slice(&(left as i64).to_be_bytes());
    ann_req[72..80].copy_from_slice(&(uploaded as i64).to_be_bytes());
    ann_req[80..84].copy_from_slice(&ev_code.to_be_bytes());
    ann_req[84..88].copy_from_slice(&0i32.to_be_bytes());
    ann_req[88..92].copy_from_slice(&key_val.to_be_bytes());
    ann_req[92..96].copy_from_slice(&80i32.to_be_bytes());
    ann_req[96..98].copy_from_slice(&port.to_be_bytes());

    let ann_resp = send_recv_udp(&udp, &ann_req, 20).await?;
    let act2 = i32::from_be_bytes(ann_resp[0..4].try_into().unwrap());
    let rtx2 = i32::from_be_bytes(ann_resp[4..8].try_into().unwrap());
    if act2 == 3 {
        let msg = String::from_utf8_lossy(&ann_resp[8..]).into_owned();
        return Ok(TrackerResult {
            interval_seconds: 1800,
            peers: Vec::new(),
            failure_reason: Some(msg),
        });
    }
    if act2 != 1 || rtx2 != tx2 {
        return Err("Invalid UDP tracker announce response".into());
    }
    let interval = i32::from_be_bytes(ann_resp[8..12].try_into().unwrap()).clamp(60, 7200) as u64;
    let mut peers = Vec::new();
    parse_compact_peers4(&ann_resp[20..], &mut peers);

    Ok(TrackerResult {
        interval_seconds: interval,
        peers,
        failure_reason: None,
    })
}

async fn send_recv_udp(udp: &UdpSocket, pkt: &[u8], min_len: usize) -> Result<Vec<u8>, String> {
    let mut buf = vec![0u8; 4096];
    for _ in 0..2 {
        udp.send(pkt)
            .await
            .map_err(|e| format!("UDP send failed: {}", e))?;
        if let Ok(Ok(n)) = tokio::time::timeout(Duration::from_secs(6), udp.recv(&mut buf)).await {
            if n >= min_len {
                buf.truncate(n);
                return Ok(buf);
            }
        }
    }
    Err("UDP tracker timed out".into())
}

pub fn parse_compact_peers4(buf: &[u8], dest: &mut Vec<SocketAddr>) {
    for chunk in buf.chunks_exact(6) {
        if chunk[0] == 0 && chunk[1] == 0 && chunk[2] == 0 && chunk[3] == 0 {
            continue;
        }
        let port = u16::from_be_bytes([chunk[4], chunk[5]]);
        if port == 0 {
            continue;
        }
        let ip = Ipv4Addr::new(chunk[0], chunk[1], chunk[2], chunk[3]);
        dest.push(SocketAddr::new(IpAddr::V4(ip), port));
    }
}

pub fn parse_compact_peers6(buf: &[u8], dest: &mut Vec<SocketAddr>) {
    for chunk in buf.chunks_exact(18) {
        let port = u16::from_be_bytes([chunk[16], chunk[17]]);
        if port == 0 {
            continue;
        }
        let mut raw = [0u8; 16];
        raw.copy_from_slice(&chunk[..16]);
        dest.push(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(raw)), port));
    }
}
