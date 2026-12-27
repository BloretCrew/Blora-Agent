// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Minimal protobuf wire codec for pbbp2.Header and pbbp2.Frame (Feishu WS protocol).

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    pub key: String,
    pub value: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    pub seq_id: u64,
    pub log_id: u64,
    pub service: i32,
    pub method: i32,
    pub headers: Vec<Header>,
    pub payload_encoding: String,
    pub payload_type: String,
    pub payload: Vec<u8>,
    pub log_id_new: String,
}

fn encode_varint(mut value: u64, out: &mut Vec<u8>) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn decode_varint(buf: &[u8], pos: &mut usize) -> Result<u64, String> {
    let mut result: u64 = 0;
    let mut shift = 0u32;
    while *pos < buf.len() && shift < 64 {
        let byte = buf[*pos];
        *pos += 1;
        result |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(result);
        }
        shift += 7;
    }
    Err("varint 解码失败或超出长度".to_owned())
}

fn push_key(field: u32, wire_type: u32, out: &mut Vec<u8>) {
    encode_varint(u64::from((field << 3) | wire_type), out);
}

fn push_bytes(field: u32, bytes: &[u8], out: &mut Vec<u8>) {
    push_key(field, 2, out);
    encode_varint(bytes.len() as u64, out);
    out.extend_from_slice(bytes);
}

fn skip_field(wire_type: u32, buf: &[u8], pos: &mut usize) -> Result<(), String> {
    match wire_type {
        0 => {
            decode_varint(buf, pos)?;
        }
        1 => {
            *pos += 8;
        }
        2 => {
            let len = decode_varint(buf, pos)? as usize;
            *pos += len;
        }
        5 => {
            *pos += 4;
        }
        _ => return Err(format!("不支持的 wire type: {wire_type}")),
    }
    if *pos > buf.len() {
        return Err("字段长度超出缓冲区".to_owned());
    }
    Ok(())
}

impl Header {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        if !self.key.is_empty() {
            push_bytes(1, self.key.as_bytes(), &mut out);
        }
        if !self.value.is_empty() {
            push_bytes(2, self.value.as_bytes(), &mut out);
        }
        out
    }

    fn decode(buf: &[u8]) -> Result<Self, String> {
        let mut pos = 0usize;
        let mut key = String::new();
        let mut value = String::new();
        while pos < buf.len() {
            let tag = decode_varint(buf, &mut pos)? as u32;
            let field = tag >> 3;
            let wire = tag & 7;
            if wire == 2 && (field == 1 || field == 2) {
                let len = decode_varint(buf, &mut pos)? as usize;
                if pos + len > buf.len() {
                    return Err("Header 字段越界".to_owned());
                }
                let text = String::from_utf8_lossy(&buf[pos..pos + len]).into_owned();
                if field == 1 {
                    key = text;
                } else {
                    value = text;
                }
                pos += len;
            } else {
                skip_field(wire, buf, &mut pos)?;
            }
        }
        Ok(Self { key, value })
    }
}

impl Frame {
    pub fn header(&self, key: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|h| h.key == key)
            .map(|h| h.value.as_str())
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64 + self.payload.len());
        // Match protobuf deterministic ordering (all fields serialized).
        push_key(1, 0, &mut out);
        encode_varint(self.seq_id, &mut out);
        push_key(2, 0, &mut out);
        encode_varint(self.log_id, &mut out);
        push_key(3, 0, &mut out);
        encode_varint(self.service as i64 as u64, &mut out);
        push_key(4, 0, &mut out);
        encode_varint(self.method as i64 as u64, &mut out);
        for header in &self.headers {
            push_bytes(5, &header.encode(), &mut out);
        }
        if !self.payload_encoding.is_empty() {
            push_bytes(6, self.payload_encoding.as_bytes(), &mut out);
        }
        if !self.payload_type.is_empty() {
            push_bytes(7, self.payload_type.as_bytes(), &mut out);
        }
        push_bytes(8, &self.payload, &mut out);
        if !self.log_id_new.is_empty() {
            push_bytes(9, self.log_id_new.as_bytes(), &mut out);
        }
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Self, String> {
        let mut pos = 0usize;
        let mut frame = Self::default();
        while pos < buf.len() {
            let tag = decode_varint(buf, &mut pos)? as u32;
            let field = tag >> 3;
            let wire = tag & 7;
            match field {
                1 if wire == 0 => frame.seq_id = decode_varint(buf, &mut pos)?,
                2 if wire == 0 => frame.log_id = decode_varint(buf, &mut pos)?,
                3 if wire == 0 => frame.service = decode_varint(buf, &mut pos)? as i32,
                4 if wire == 0 => frame.method = decode_varint(buf, &mut pos)? as i32,
                5 if wire == 2 => {
                    let len = decode_varint(buf, &mut pos)? as usize;
                    if pos + len > buf.len() {
                        return Err("Frame header 越界".to_owned());
                    }
                    frame.headers.push(Header::decode(&buf[pos..pos + len])?);
                    pos += len;
                }
                6 if wire == 2 => {
                    let len = decode_varint(buf, &mut pos)? as usize;
                    if pos + len > buf.len() {
                        return Err("Frame payload_encoding 越界".to_owned());
                    }
                    frame.payload_encoding =
                        String::from_utf8_lossy(&buf[pos..pos + len]).into_owned();
                    pos += len;
                }
                7 if wire == 2 => {
                    let len = decode_varint(buf, &mut pos)? as usize;
                    if pos + len > buf.len() {
                        return Err("Frame payload_type 越界".to_owned());
                    }
                    frame.payload_type = String::from_utf8_lossy(&buf[pos..pos + len]).into_owned();
                    pos += len;
                }
                8 if wire == 2 => {
                    let len = decode_varint(buf, &mut pos)? as usize;
                    if pos + len > buf.len() {
                        return Err("Frame payload 越界".to_owned());
                    }
                    frame.payload = buf[pos..pos + len].to_vec();
                    pos += len;
                }
                9 if wire == 2 => {
                    let len = decode_varint(buf, &mut pos)? as usize;
                    if pos + len > buf.len() {
                        return Err("Frame LogIDNew 越界".to_owned());
                    }
                    frame.log_id_new = String::from_utf8_lossy(&buf[pos..pos + len]).into_owned();
                    pos += len;
                }
                _ => skip_field(wire, buf, &mut pos)?,
            }
        }
        Ok(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_roundtrip_utf8_and_large_varints() {
        let f = Frame {
            seq_id: u64::MAX - 5,
            log_id: 18446744073709551600,
            service: 123456,
            method: 1,
            headers: vec![
                Header {
                    key: "type".into(),
                    value: "event".into(),
                },
                Header {
                    key: "sum".into(),
                    value: "2".into(),
                },
            ],
            payload_encoding: "utf-8".into(),
            payload_type: "application/json".into(),
            payload: "{\"text\":\"你好世界 👋\"}".as_bytes().to_vec(),
            log_id_new: "trace-abc".into(),
        };
        let bytes = f.encode();
        let decoded = Frame::decode(&bytes).unwrap();
        assert_eq!(decoded, f);
        assert_eq!(decoded.header("type"), Some("event"));
    }
}
