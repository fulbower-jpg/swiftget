use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BVal {
    Int(i64),
    Bytes(Vec<u8>),
    List(Vec<BVal>),
    Dict(BTreeMap<Vec<u8>, BVal>),
}

impl BVal {
    pub fn as_int(&self) -> Option<i64> {
        match self {
            BVal::Int(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            BVal::Bytes(b) => Some(b),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<String> {
        self.as_bytes()
            .map(|b| String::from_utf8_lossy(b).into_owned())
    }

    pub fn as_list(&self) -> Option<&[BVal]> {
        match self {
            BVal::List(l) => Some(l),
            _ => None,
        }
    }

    pub fn as_dict(&self) -> Option<&BTreeMap<Vec<u8>, BVal>> {
        match self {
            BVal::Dict(d) => Some(d),
            _ => None,
        }
    }

    pub fn dict_get(&self, key: &str) -> Option<&BVal> {
        self.as_dict().and_then(|d| d.get(key.as_bytes()))
    }

    pub fn dict_str(&self, key: &str) -> Option<String> {
        self.dict_get(key).and_then(|v| v.as_str())
    }

    pub fn dict_int(&self, key: &str) -> Option<i64> {
        self.dict_get(key).and_then(|v| v.as_int())
    }

    pub fn dict_bytes(&self, key: &str) -> Option<&[u8]> {
        self.dict_get(key).and_then(|v| v.as_bytes())
    }
}

pub fn decode(data: &[u8]) -> Result<BVal, String> {
    let (val, _) = decode_prefix(data)?;
    Ok(val)
}

pub fn decode_prefix(data: &[u8]) -> Result<(BVal, usize), String> {
    if data.is_empty() {
        return Err("Empty bencode data".into());
    }
    let mut pos = 0usize;
    let val = decode_at(data, &mut pos)?;
    Ok((val, pos))
}

/// Decodes a `.torrent` root dictionary and returns both the parsed value and the exact raw byte slice
/// of the `"info"` dictionary so the SHA-1 info_hash matches the original torrent verbatim.
pub fn decode_torrent(data: &[u8]) -> Result<(BVal, Vec<u8>), String> {
    if data.is_empty() || data[0] != b'd' {
        return Err("Torrent root must be a dictionary".into());
    }
    let mut pos = 1usize;
    let mut dict = BTreeMap::new();
    let mut raw_info: Option<Vec<u8>> = None;

    while pos < data.len() && data[pos] != b'e' {
        let key = decode_bytes_raw(data, &mut pos)?;
        let val_start = pos;
        let val = decode_at(data, &mut pos)?;
        let val_end = pos;
        if key == b"info" && raw_info.is_none() {
            raw_info = Some(data[val_start..val_end].to_vec());
        }
        dict.insert(key, val);
    }
    if pos >= data.len() || data[pos] != b'e' {
        return Err("Unterminated torrent dictionary".into());
    }
    let info = raw_info.ok_or_else(|| "Torrent file missing 'info' dictionary".to_string())?;
    Ok((BVal::Dict(dict), info))
}

fn decode_at(data: &[u8], pos: &mut usize) -> Result<BVal, String> {
    if *pos >= data.len() {
        return Err("Unexpected end of bencode".into());
    }
    match data[*pos] {
        b'i' => {
            *pos += 1;
            let rel_end = data[*pos..]
                .iter()
                .position(|&b| b == b'e')
                .ok_or_else(|| "Unterminated bencode integer".to_string())?;
            let num_str = std::str::from_utf8(&data[*pos..*pos + rel_end])
                .map_err(|_| "Invalid UTF-8 in bencode int".to_string())?;
            let v: i64 = num_str
                .parse()
                .map_err(|_| format!("Invalid bencode integer: {}", num_str))?;
            *pos += rel_end + 1;
            Ok(BVal::Int(v))
        }
        b'l' => {
            *pos += 1;
            let mut list = Vec::new();
            while *pos < data.len() && data[*pos] != b'e' {
                list.push(decode_at(data, pos)?);
            }
            if *pos >= data.len() || data[*pos] != b'e' {
                return Err("Unterminated bencode list".into());
            }
            *pos += 1;
            Ok(BVal::List(list))
        }
        b'd' => {
            *pos += 1;
            let mut dict = BTreeMap::new();
            while *pos < data.len() && data[*pos] != b'e' {
                let k = decode_bytes_raw(data, pos)?;
                let v = decode_at(data, pos)?;
                dict.insert(k, v);
            }
            if *pos >= data.len() || data[*pos] != b'e' {
                return Err("Unterminated bencode dictionary".into());
            }
            *pos += 1;
            Ok(BVal::Dict(dict))
        }
        b'0'..=b'9' => Ok(BVal::Bytes(decode_bytes_raw(data, pos)?)),
        _ => Err(format!("Unexpected bencode token at offset {}", *pos)),
    }
}

fn decode_bytes_raw(data: &[u8], pos: &mut usize) -> Result<Vec<u8>, String> {
    let rel_colon = data[*pos..]
        .iter()
        .position(|&b| b == b':')
        .ok_or_else(|| "Invalid bencode string length".to_string())?;
    let len_str = std::str::from_utf8(&data[*pos..*pos + rel_colon])
        .map_err(|_| "Invalid bencode length encoding".to_string())?;
    let len: usize = len_str
        .parse()
        .map_err(|_| format!("Bad bencode length: {}", len_str))?;
    *pos += rel_colon + 1;
    if *pos + len > data.len() {
        return Err("Truncated bencode string".into());
    }
    let slice = data[*pos..*pos + len].to_vec();
    *pos += len;
    Ok(slice)
}

pub fn encode(val: &BVal) -> Vec<u8> {
    let mut out = Vec::new();
    write_val(&mut out, val);
    out
}

fn write_val(out: &mut Vec<u8>, val: &BVal) {
    match val {
        BVal::Int(n) => {
            out.push(b'i');
            out.extend_from_slice(n.to_string().as_bytes());
            out.push(b'e');
        }
        BVal::Bytes(b) => {
            out.extend_from_slice(b.len().to_string().as_bytes());
            out.push(b':');
            out.extend_from_slice(b);
        }
        BVal::List(l) => {
            out.push(b'l');
            for item in l {
                write_val(out, item);
            }
            out.push(b'e');
        }
        BVal::Dict(d) => {
            out.push(b'd');
            for (k, v) in d {
                out.extend_from_slice(k.len().to_string().as_bytes());
                out.push(b':');
                out.extend_from_slice(k);
                write_val(out, v);
            }
            out.push(b'e');
        }
    }
}

pub fn bstr(s: &str) -> BVal {
    BVal::Bytes(s.as_bytes().to_vec())
}
