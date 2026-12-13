use super::bencode::{self, BVal};
use super::torrent_tracker;
use rand::Rng;
use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

const DEFAULT_ROUTERS: [&str; 4] = [
    "router.bittorrent.com:6881",
    "dht.transmissionbt.com:6881",
    "router.utorrent.com:6881",
    "dht.aelitis.com:6881",
];

#[derive(Clone)]
struct DhtNode {
    queried: bool,
    distance: [u8; 20],
}

/// Minimal Mainline BitTorrent DHT lookup loop (BEP 5).
pub async fn run_dht_lookup(
    info_hash: [u8; 20],
    listen_port: u16,
    bootstrap_override: Option<Vec<SocketAddr>>,
    peer_tx: mpsc::UnboundedSender<SocketAddr>,
    mut cancel_rx: tokio::sync::watch::Receiver<bool>,
) {
    let mut node_id = [0u8; 20];
    rand::thread_rng().fill(&mut node_id);

    loop {
        if *cancel_rx.borrow() {
            return;
        }
        let _ = search_once(&info_hash, &node_id, listen_port, &bootstrap_override, &peer_tx, &mut cancel_rx).await;

        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(25)) => {},
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() { return; }
            }
        }
    }
}

async fn search_once(
    info_hash: &[u8; 20],
    node_id: &[u8; 20],
    listen_port: u16,
    bootstrap_override: &Option<Vec<SocketAddr>>,
    peer_tx: &mpsc::UnboundedSender<SocketAddr>,
    cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
) -> Result<(), ()> {
    let mut bootstrap = Vec::new();
    if let Some(custom) = bootstrap_override {
        bootstrap.extend(custom.iter().copied());
    } else {
        for r in DEFAULT_ROUTERS {
            if let Ok(mut addrs) = tokio::net::lookup_host(r).await {
                if let Some(v4) = addrs.find(|a| a.is_ipv4()) {
                    bootstrap.push(v4);
                }
            }
        }
    }
    if bootstrap.is_empty() {
        return Ok(());
    }

    let mut nodes: HashMap<SocketAddr, DhtNode> = HashMap::new();
    for ep in bootstrap {
        nodes.insert(
            ep,
            DhtNode {
                queried: false,
                distance: [0xFF; 20],
            },
        );
    }

    let udp = Arc::new(UdpSocket::bind("0.0.0.0:0").await.map_err(|_| ())?);
    let mut tx_counter: u32 = 1;
    let mut recv_buf = vec![0u8; 4096];

    for _wave in 0..8 {
        if *cancel_rx.borrow() {
            return Ok(());
        }

        let mut candidates: Vec<(SocketAddr, [u8; 20])> = nodes
            .iter()
            .filter(|(_, n)| !n.queried)
            .map(|(a, n)| (*a, n.distance))
            .collect();
        candidates.sort_by(|a, b| a.1.cmp(&b.1));
        candidates.truncate(8);

        if candidates.is_empty() {
            break;
        }

        for (addr, _) in &candidates {
            if let Some(n) = nodes.get_mut(addr) {
                n.queried = true;
            }
            let tx = tx_counter.to_le_bytes();
            tx_counter += 1;
            let pkt = build_get_peers(&tx, node_id, info_hash);
            let _ = udp.send_to(&pkt, addr).await;
        }

        // Collect responses for 1200ms
        let deadline = tokio::time::Instant::now() + Duration::from_millis(1200);
        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break;
            }
            tokio::select! {
                res = udp.recv_from(&mut recv_buf) => {
                    if let Ok((n, from)) = res {
                        if let Ok(val) = bencode::decode(&recv_buf[..n]) {
                            if val.dict_str("y").as_deref() == Some("r") {
                                if let Some(r_dict) = val.dict_get("r") {
                                    if let Some(vals) = r_dict.dict_get("values").and_then(|v| v.as_list()) {
                                        let mut found = Vec::new();
                                        for item in vals {
                                            if let Some(b) = item.as_bytes() {
                                                if b.len() == 6 {
                                                    torrent_tracker::parse_compact_peers4(b, &mut found);
                                                }
                                            }
                                        }
                                        for p in found {
                                            let _ = peer_tx.send(p);
                                        }
                                    }

                                    if let Some(cnodes) = r_dict.dict_bytes("nodes") {
                                        for chunk in cnodes.chunks_exact(26) {
                                            if nodes.len() >= 400 { break; }
                                            let port = u16::from_be_bytes([chunk[24], chunk[25]]);
                                            if port == 0 { continue; }
                                            let ip = Ipv4Addr::new(chunk[20], chunk[21], chunk[22], chunk[23]);
                                            let nep = SocketAddr::new(IpAddr::V4(ip), port);
                                            if !nodes.contains_key(&nep) {
                                                let mut nid = [0u8; 20];
                                                nid.copy_from_slice(&chunk[..20]);
                                                nodes.insert(nep, DhtNode {
                                                    queried: false,
                                                    distance: xor_dist(&nid, info_hash),
                                                });
                                            }
                                        }
                                    }

                                    if listen_port > 0 {
                                        if let Some(token) = r_dict.dict_bytes("token") {
                                            if !token.is_empty() {
                                                let ann = build_announce_peer(node_id, info_hash, listen_port, token);
                                                let _ = udp.send_to(&ann, from).await;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                _ = tokio::time::sleep_until(deadline) => { break; }
                _ = cancel_rx.changed() => {
                    if *cancel_rx.borrow() { return Ok(()); }
                }
            }
        }
    }

    Ok(())
}

fn build_get_peers(tx: &[u8], node_id: &[u8; 20], info_hash: &[u8; 20]) -> Vec<u8> {
    let mut args = BTreeMap::new();
    args.insert(b"id".to_vec(), BVal::Bytes(node_id.to_vec()));
    args.insert(b"info_hash".to_vec(), BVal::Bytes(info_hash.to_vec()));

    let mut msg = BTreeMap::new();
    msg.insert(b"t".to_vec(), BVal::Bytes(tx.to_vec()));
    msg.insert(b"y".to_vec(), bencode::bstr("q"));
    msg.insert(b"q".to_vec(), bencode::bstr("get_peers"));
    msg.insert(b"a".to_vec(), BVal::Dict(args));
    bencode::encode(&BVal::Dict(msg))
}

fn build_announce_peer(
    node_id: &[u8; 20],
    info_hash: &[u8; 20],
    port: u16,
    token: &[u8],
) -> Vec<u8> {
    let mut args = BTreeMap::new();
    args.insert(b"id".to_vec(), BVal::Bytes(node_id.to_vec()));
    args.insert(b"implied_port".to_vec(), BVal::Int(0));
    args.insert(b"info_hash".to_vec(), BVal::Bytes(info_hash.to_vec()));
    args.insert(b"port".to_vec(), BVal::Int(port as i64));
    args.insert(b"token".to_vec(), BVal::Bytes(token.to_vec()));

    let mut msg = BTreeMap::new();
    msg.insert(b"t".to_vec(), bencode::bstr("an"));
    msg.insert(b"y".to_vec(), bencode::bstr("q"));
    msg.insert(b"q".to_vec(), bencode::bstr("announce_peer"));
    msg.insert(b"a".to_vec(), BVal::Dict(args));
    bencode::encode(&BVal::Dict(msg))
}

fn xor_dist(a: &[u8; 20], b: &[u8; 20]) -> [u8; 20] {
    let mut d = [0u8; 20];
    for i in 0..20 {
        d[i] = a[i] ^ b[i];
    }
    d
}
