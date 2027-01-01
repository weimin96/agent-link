//! Compact authenticated file-data framing. Metadata is not compressed, and
//! compressed output is bounded by the original chunk budget before allocation.
//! This is an inner Noise plaintext format, never a relay-visible file protocol.
use super::{InnerMessage, MessageBody, MAX_UPLOAD_WINDOW_PART_BYTES};
use devbridge_domain::{DomainError, ErrorCode};
use flate2::{write::DeflateEncoder, Compression, Decompress, FlushDecompress, Status};
use std::io::Write;

const MAGIC: &[u8; 4] = b"DBF1";
const MAX_HEADER: usize = 8 * 1024;
const PREFIX: usize = 11; // magic, codec, header length (u16), raw length (u32)

pub(super) fn is_compact(raw: &[u8]) -> bool {
    raw.starts_with(MAGIC)
}

fn invalid() -> DomainError {
    DomainError::new(ErrorCode::ProtocolViolation, "invalid compact file frame")
}

fn data(msg: &mut InnerMessage) -> Result<&mut Vec<u8>, DomainError> {
    match &mut msg.body {
        MessageBody::TransferChunk(body) => Ok(&mut body.data),
        MessageBody::FilePullResponse(body) => Ok(&mut body.data),
        _ => Err(invalid()),
    }
}

/// The original JSON wire representation stays a Base64 string. In memory
/// BOTH JSON and compact payloads are bytes after transport decoding.
pub(super) mod json_bytes {
    use base64::Engine;
    use serde::{
        de::{Error, Visitor},
        Deserializer, Serializer,
    };
    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&base64::display::Base64Display::new(
            bytes,
            &base64::engine::general_purpose::STANDARD,
        ))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        struct Bytes;
        impl Visitor<'_> for Bytes {
            type Value = Vec<u8>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("bounded base64 file bytes")
            }
            fn visit_str<E: Error>(self, s: &str) -> Result<Self::Value, E> {
                if s.len() > super::super::MAX_BINARY_CHUNK_BYTES.div_ceil(3) * 4 {
                    return Err(E::custom("file chunk too large"));
                }
                let raw = base64::engine::general_purpose::STANDARD
                    .decode(s)
                    .map_err(|_| E::custom("invalid file base64"))?;
                if raw.len() > super::super::MAX_BINARY_CHUNK_BYTES {
                    return Err(E::custom("file chunk too large"));
                }
                Ok(raw)
            }
        }
        d.deserialize_str(Bytes)
    }
}

pub(super) fn encode(mut msg: InnerMessage) -> Result<Vec<u8>, DomainError> {
    let raw = std::mem::take(data(&mut msg)?);
    if raw.len() > MAX_UPLOAD_WINDOW_PART_BYTES {
        return Err(invalid());
    }
    let header = msg.encode()?;
    let encoded_len = raw.len().div_ceil(3) * 4;
    if header.len() > MAX_HEADER || raw.len() + PREFIX >= encoded_len && raw.len() < 256 {
        *data(&mut msg)? = raw;
        return msg.encode();
    }
    // Compress only the file payload, never filenames, session metadata, or
    // adjacent application messages. Small or incompressible data uses raw bytes.
    let mut codec = 0;
    let mut compressed = Vec::new();
    if raw.len() >= 256 {
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(&raw).map_err(|_| invalid())?;
        compressed = encoder.finish().map_err(|_| invalid())?;
        if compressed.len() <= raw.len() * 7 / 8 {
            codec = 1;
        }
    }
    let payload = if codec == 1 { &compressed } else { &raw };
    let mut frame = Vec::with_capacity(PREFIX + header.len() + payload.len());
    frame.extend_from_slice(MAGIC);
    frame.push(codec);
    frame.extend_from_slice(&(header.len() as u16).to_be_bytes());
    frame.extend_from_slice(&(raw.len() as u32).to_be_bytes());
    frame.extend_from_slice(&header);
    frame.extend_from_slice(payload);
    Ok(frame)
}

pub(super) fn decode(frame: &[u8]) -> Result<InnerMessage, DomainError> {
    if frame.len() < PREFIX || frame.len() > PREFIX + MAX_HEADER + MAX_UPLOAD_WINDOW_PART_BYTES {
        return Err(invalid());
    }
    let codec = frame[4];
    let header_len = u16::from_be_bytes([frame[5], frame[6]]) as usize;
    let raw_len = u32::from_be_bytes([frame[7], frame[8], frame[9], frame[10]]) as usize;
    if header_len == 0
        || header_len > MAX_HEADER
        || raw_len > MAX_UPLOAD_WINDOW_PART_BYTES
        || frame.len() < PREFIX + header_len
    {
        return Err(invalid());
    }
    let mut msg: InnerMessage =
        serde_json::from_slice(&frame[PREFIX..PREFIX + header_len]).map_err(|_| invalid())?;
    let field = data(&mut msg)?;
    if !field.is_empty() {
        return Err(invalid());
    }
    let payload = &frame[PREFIX + header_len..];
    *field = match codec {
        0 if payload.len() == raw_len => payload.to_vec(),
        1 if raw_len >= 256 && payload.len() <= raw_len * 7 / 8 => {
            // One extra byte exposes expansion beyond the authenticated declared
            // length; exact compressed consumption rejects truncation/trailing data.
            let mut output = vec![0; raw_len + 1];
            let mut decoder = Decompress::new(false);
            let status = decoder
                .decompress(payload, &mut output, FlushDecompress::Finish)
                .map_err(|_| invalid())?;
            if status != Status::StreamEnd
                || decoder.total_out() != raw_len as u64
                || decoder.total_in() != payload.len() as u64
            {
                return Err(invalid());
            }
            output.truncate(raw_len);
            output
        }
        _ => return Err(invalid()),
    };
    Ok(msg)
}
