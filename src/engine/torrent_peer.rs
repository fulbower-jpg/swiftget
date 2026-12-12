use super::bencode::{self, BVal};
use super::torrent_tracker;
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

#[derive(Debug)]
pub enum PeerEvent {
    Connected {
        peer_id: usize,
        tx: mpsc::UnboundedSender<Vec<u8>>,
        supports_ext: bool,
    },
    ExtHandshake {
        peer_id: usize,
        ut_metadata_id: Option<u8>,
        metadata_size: usize,
    },
    MetadataPiece {
        peer_id: usize,
        piece: usize,
        data: Vec<u8>,
    },
    MetadataRequest {
        peer_id: usize,
        piece: usize,
    },
    Choke {
        peer_id: usize,
        choked: bool,
    },
    Have {
        peer_id: usize,
        piece: usize,
    },
    Bitfield {
        peer_id: usize,
        bits: Vec<u8>,
    },
    PieceBlock {
        peer_id: usize,
        piece: usize,
        begin: u32,
        data: Vec<u8>,
    },
    BlockRequest {
        peer_id: usize,
        piece: usize,
        begin: u32,
        length: u32,
    },
    PexPeer {
        addr: SocketAddr,
    },
    Disconnected {
        peer_id: usize,
        addr: SocketAddr,
    },
}

pub async fn run_peer_session(
    peer_id: usize,
    addr: SocketAddr,
    inbound: Option<TcpStream>,
    info_hash: [u8; 20],
    our_peer_id: [u8; 20],
    meta_size_known: usize,
    event_tx: mpsc::UnboundedSender<PeerEvent>,
    mut cancel_rx: tokio::sync::watch::Receiver<bool>,
) {
    let stream = match inbound {
        Some(s) => s,
        None => {
            match tokio::time::timeout(Duration::from_secs(8), TcpStream::connect(addr)).await {
                Ok(Ok(s)) => s,
                _ => {
                    let _ = event_tx.send(PeerEvent::Disconnected { peer_id, addr });
                    return;
                }
            }
        }
    };

    let (mut rd, mut wr) = stream.into_split();

    // Send 68-byte BitTorrent handshake
    let mut hs = [0u8; 68];
    hs[0] = 19;
    hs[1..20].copy_from_slice(b"BitTorrent protocol");
    hs[25] = 0x10; // BEP 10
    hs[27] = 0x01; // BEP 5 DHT
    hs[28..48].copy_from_slice(&info_hash);
    hs[48..68].copy_from_slice(&our_peer_id);

    if wr.write_all(&hs).await.is_err() {
        let _ = event_tx.send(PeerEvent::Disconnected { peer_id, addr });
        return;
    }

    let mut reply = [0u8; 68];
    match tokio::time::timeout(Duration::from_secs(12), rd.read_exact(&mut reply)).await {
        Ok(Ok(_)) => {}
        _ => {
            let _ = event_tx.send(PeerEvent::Disconnected { peer_id, addr });
            return;
        }
    }

    if reply[0] != 19
        || &reply[1..20] != b"BitTorrent protocol"
        || reply[28..48] != info_hash
        || reply[48..68] == our_peer_id
    {
        let _ = event_tx.send(PeerEvent::Disconnected { peer_id, addr });
        return;
    }

    let supports_ext = (reply[25] & 0x10) != 0;
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Vec<u8>>();

    if supports_ext {
        let _ = out_tx.send(build_ext_handshake(meta_size_known));
    }

    let _ = event_tx.send(PeerEvent::Connected {
        peer_id,
        tx: out_tx,
        supports_ext,
    });

    // Writer task
    let mut writer_cancel = cancel_rx.clone();
    let writer_handle = tokio::spawn(async move {
        loop {
            tokio::select! {
                msg = out_rx.recv() => {
                    match msg {
                        Some(bytes) => {
                            if wr.write_all(&bytes).await.is_err() { break; }
                        }
                        None => break,
                    }
                }
                _ = writer_cancel.changed() => {
                    if *writer_cancel.borrow() { break; }
                }
            }
        }
    });

    // Reader loop
    let mut len_buf = [0u8; 4];
    loop {
        if *cancel_rx.borrow() {
            break;
        }
        let rd_res = tokio::select! {
            r = tokio::time::timeout(Duration::from_secs(90), rd.read_exact(&mut len_buf)) => r,
            _ = cancel_rx.changed() => break,
        };
        match rd_res {
            Ok(Ok(_)) => {}
            _ => break,
        }
        let len = i32::from_be_bytes(len_buf);
        if len == 0 {
            continue;
        }
        if len < 0 || len > 4 * 1024 * 1024 {
            break;
        }
        let mut payload = vec![0u8; len as usize];
        let p_res = tokio::select! {
            r = tokio::time::timeout(Duration::from_secs(30), rd.read_exact(&mut payload)) => r,
            _ = cancel_rx.changed() => break,
        };
        match p_res {
            Ok(Ok(_)) => {}
            _ => break,
        }

        let msg_id = payload[0];
        match msg_id {
            0 => {
                let _ = event_tx.send(PeerEvent::Choke { peer_id, choked: true });
            }
            1 => {
                let _ = event_tx.send(PeerEvent::Choke { peer_id, choked: false });
            }
            4 if payload.len() >= 5 => {
                let idx = u32::from_be_bytes(payload[1..5].try_into().unwrap()) as usize;
                let _ = event_tx.send(PeerEvent::Have { peer_id, piece: idx });
            }
            5 => {
                let _ = event_tx.send(PeerEvent::Bitfield {
                    peer_id,
                    bits: payload[1..].to_vec(),
                });
            }
            6 if payload.len() >= 13 => {
                let idx = u32::from_be_bytes(payload[1..5].try_into().unwrap()) as usize;
                let begin = u32::from_be_bytes(payload[5..9].try_into().unwrap());
                let rlen = u32::from_be_bytes(payload[9..13].try_into().unwrap());
                if rlen > 0 && rlen <= 32768 {
                    let _ = event_tx.send(PeerEvent::BlockRequest {
                        peer_id,
                        piece: idx,
                        begin,
                        length: rlen,
                    });
                }
            }
            7 if payload.len() > 9 => {
                let idx = u32::from_be_bytes(payload[1..5].try_into().unwrap()) as usize;
                let begin = u32::from_be_bytes(payload[5..9].try_into().unwrap());
                let _ = event_tx.send(PeerEvent::PieceBlock {
                    peer_id,
                    piece: idx,
                    begin,
                    data: payload[9..].to_vec(),
                });
            }
            20 if payload.len() >= 2 => {
                handle_extended(peer_id, payload[1], &payload[2..], &event_tx);
            }
            _ => {}
        }
    }

    writer_handle.abort();
    let _ = event_tx.send(PeerEvent::Disconnected { peer_id, addr });
}

fn handle_extended(
    peer_id: usize,
    ext_id: u8,
    body: &[u8],
    event_tx: &mpsc::UnboundedSender<PeerEvent>,
) {
    if body.is_empty() {
        return;
    }
    if ext_id == 0 {
        if let Ok(val) = bencode::decode(body) {
            let ut_meta = val
                .dict_get("m")
                .and_then(|m| m.dict_int("ut_metadata"))
                .filter(|&v| v > 0 && v <= 255)
                .map(|v| v as u8);
            let msize = val.dict_int("metadata_size").unwrap_or(0).max(0) as usize;
            let _ = event_tx.send(PeerEvent::ExtHandshake {
                peer_id,
                ut_metadata_id: ut_meta,
                metadata_size: msize,
            });
        }
    } else if ext_id == 1 {
        if let Ok((val, consumed)) = bencode::decode_prefix(body) {
            let msg_type = val.dict_int("msg_type").unwrap_or(-1);
            let piece = val.dict_int("piece").unwrap_or(-1);
            if msg_type == 1 && piece >= 0 && consumed < body.len() {
                let _ = event_tx.send(PeerEvent::MetadataPiece {
                    peer_id,
                    piece: piece as usize,
                    data: body[consumed..].to_vec(),
                });
            } else if msg_type == 0 && piece >= 0 {
                let _ = event_tx.send(PeerEvent::MetadataRequest {
                    peer_id,
                    piece: piece as usize,
                });
            }
        }
    } else if ext_id == 2 {
        if let Ok(val) = bencode::decode(body) {
            let mut peers = Vec::new();
            if let Some(added) = val.dict_bytes("added") {
                torrent_tracker::parse_compact_peers4(added, &mut peers);
            }
            if let Some(added6) = val.dict_bytes("added6") {
                torrent_tracker::parse_compact_peers6(added6, &mut peers);
            }
            for addr in peers {
                let _ = event_tx.send(PeerEvent::PexPeer { addr });
            }
        }
    }
}

pub fn build_simple(id: u8) -> Vec<u8> {
    let mut p = Vec::with_capacity(5);
    p.extend_from_slice(&1i32.to_be_bytes());
    p.push(id);
    p
}

pub fn build_interested(interested: bool) -> Vec<u8> {
    build_simple(if interested { 2 } else { 3 })
}

pub fn build_unchoke() -> Vec<u8> {
    build_simple(1)
}

pub fn build_have(piece: usize) -> Vec<u8> {
    let mut p = Vec::with_capacity(9);
    p.extend_from_slice(&5i32.to_be_bytes());
    p.push(4);
    p.extend_from_slice(&(piece as u32).to_be_bytes());
    p
}

pub fn build_bitfield(have_pieces: &[bool]) -> Option<Vec<u8>> {
    if !have_pieces.iter().any(|&b| b) {
        return None;
    }
    let byte_len = (have_pieces.len() + 7) / 8;
    let mut p = vec![0u8; 5 + byte_len];
    p[0..4].copy_from_slice(&((1 + byte_len) as i32).to_be_bytes());
    p[4] = 5;
    for (i, &has) in have_pieces.iter().enumerate() {
        if has {
            p[5 + (i / 8)] |= 0x80 >> (i % 8);
        }
    }
    Some(p)
}

pub fn build_request(piece: usize, begin: u32, len: u32) -> Vec<u8> {
    let mut p = Vec::with_capacity(17);
    p.extend_from_slice(&13i32.to_be_bytes());
    p.push(6);
    p.extend_from_slice(&(piece as u32).to_be_bytes());
    p.extend_from_slice(&begin.to_be_bytes());
    p.extend_from_slice(&len.to_be_bytes());
    p
}

pub fn build_cancel(piece: usize, begin: u32, len: u32) -> Vec<u8> {
    let mut p = Vec::with_capacity(17);
    p.extend_from_slice(&13i32.to_be_bytes());
    p.push(8);
    p.extend_from_slice(&(piece as u32).to_be_bytes());
    p.extend_from_slice(&begin.to_be_bytes());
    p.extend_from_slice(&len.to_be_bytes());
    p
}

pub fn build_piece_block(piece: usize, begin: u32, block: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(13 + block.len());
    p.extend_from_slice(&((9 + block.len()) as i32).to_be_bytes());
    p.push(7);
    p.extend_from_slice(&(piece as u32).to_be_bytes());
    p.extend_from_slice(&begin.to_be_bytes());
    p.extend_from_slice(block);
    p
}

pub fn build_ext_handshake(meta_size_known: usize) -> Vec<u8> {
    let mut m = BTreeMap::new();
    m.insert(b"ut_metadata".to_vec(), BVal::Int(1));
    m.insert(b"ut_pex".to_vec(), BVal::Int(2));

    let mut root = BTreeMap::new();
    root.insert(b"m".to_vec(), BVal::Dict(m));
    root.insert(b"v".to_vec(), bencode::bstr("SwiftGet 2.0"));
    root.insert(b"reqq".to_vec(), BVal::Int(250));
    if meta_size_known > 0 {
        root.insert(b"metadata_size".to_vec(), BVal::Int(meta_size_known as i64));
    }
    let body = bencode::encode(&BVal::Dict(root));
    build_ext_raw(0, &body, &[])
}

pub fn build_metadata_request(peer_ut_meta_id: u8, piece: usize) -> Vec<u8> {
    let mut d = BTreeMap::new();
    d.insert(b"msg_type".to_vec(), BVal::Int(0));
    d.insert(b"piece".to_vec(), BVal::Int(piece as i64));
    let body = bencode::encode(&BVal::Dict(d));
    build_ext_raw(peer_ut_meta_id, &body, &[])
}

pub fn build_metadata_data(peer_ut_meta_id: u8, piece: usize, raw_info: &[u8]) -> Option<Vec<u8>> {
    let off = piece * 16384;
    if off >= raw_info.len() {
        return None;
    }
    let len = (raw_info.len() - off).min(16384);
    let mut d = BTreeMap::new();
    d.insert(b"msg_type".to_vec(), BVal::Int(1));
    d.insert(b"piece".to_vec(), BVal::Int(piece as i64));
    d.insert(b"total_size".to_vec(), BVal::Int(raw_info.len() as i64));
    let hdr = bencode::encode(&BVal::Dict(d));
    Some(build_ext_raw(peer_ut_meta_id, &hdr, &raw_info[off..off + len]))
}

fn build_ext_raw(ext_id: u8, header: &[u8], tail: &[u8]) -> Vec<u8> {
    let total = 2 + header.len() + tail.len();
    let mut p = Vec::with_capacity(4 + total);
    p.extend_from_slice(&(total as i32).to_be_bytes());
    p.push(20);
    p.push(ext_id);
    p.extend_from_slice(header);
    p.extend_from_slice(tail);
    p
}
