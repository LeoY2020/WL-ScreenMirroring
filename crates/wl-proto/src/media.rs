//! Video/audio chunking plus the lightweight XOR forward error correction.
//!
//! A frame is cut into `chunk_count` chunks of at most `MAX_CHUNK_PAYLOAD` bytes.
//! Data chunks get indices `0..data_count`, parity chunks are appended and cover
//! `group_size` consecutive data chunks each, which lets the receiver repair a
//! single lost chunk per group without a round trip (important for keyframes).

use crate::codec::{ProtocolError, Reader, Result, Writer};
use crate::{MAX_DATAGRAM, MAX_FRAME_BYTES};

/// Plaintext payload available inside one media datagram.
pub const MAX_CHUNK_PAYLOAD: usize = MAX_DATAGRAM - crate::HEADER_LEN - TAG_LEN - MEDIA_HEADER_LEN;
const TAG_LEN: usize = 16;
pub const MEDIA_HEADER_LEN: usize = 20;
/// Data chunks per FEC group.
pub const DEFAULT_GROUP_SIZE: u16 = 8;
/// Sentinel meaning "this descriptor is not encoded on the wire".
const FEC_NONE: u8 = 0xFF;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaStream {
    Video,
    Audio,
}

impl MediaStream {
    pub fn as_u8(self) -> u8 {
        match self {
            MediaStream::Video => 0,
            MediaStream::Audio => 1,
        }
    }

    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(MediaStream::Video),
            1 => Some(MediaStream::Audio),
            _ => None,
        }
    }
}

/// One chunk of an encoded frame.
#[derive(Debug, Clone)]
pub struct MediaChunk {
    pub stream: MediaStream,
    /// 0 = H.264 Annex-B, 1 = HEVC Annex-B, 2 = NV12 raw (debug only).
    pub codec: u8,
    pub frame_id: u32,
    pub chunk_index: u16,
    /// Total chunks of the frame including parity chunks.
    pub chunk_count: u16,
    /// Number of data chunks (chunk indices `0..data_count`).
    pub data_count: u16,
    pub frame_len: u32,
    pub group_size: u16,
    pub keyframe: bool,
    pub is_parity: bool,
    pub payload: Vec<u8>,
}

impl MediaChunk {
    /// Encode the media sub-header (not including the 24 byte packet header).
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::with_capacity(MEDIA_HEADER_LEN + self.payload.len());
        w.u8(self.stream.as_u8())
            .u8(self.codec)
            .u8(if self.is_parity { 1 } else { 0 })
            .u8(if self.keyframe { 1 } else { 0 })
            .u32(self.frame_id)
            .u16(self.chunk_index)
            .u16(self.chunk_count)
            .u16(self.data_count)
            .u16(self.group_size)
            .u32(self.frame_len)
            .bytes(&self.payload);
        w.into_vec()
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        if buf.len() < MEDIA_HEADER_LEN {
            return Err(ProtocolError::Underflow { what: "media header" });
        }
        let mut r = Reader::new(buf);
        let stream = MediaStream::from_u8(r.u8("media.stream")?)
            .ok_or(ProtocolError::Range("media.stream"))?;
        let codec = r.u8("media.codec")?;
        let parity = r.u8("media.parity")? != 0;
        let keyframe = r.u8("media.keyframe")? != 0;
        let frame_id = r.u32("media.frame_id")?;
        let chunk_index = r.u16("media.chunk_index")?;
        let chunk_count = r.u16("media.chunk_count")?;
        let data_count = r.u16("media.data_count")?;
        let group_size = r.u16("media.group_size")?;
        let frame_len = r.u32("media.frame_len")?;
        if chunk_count == 0 || chunk_index >= chunk_count || data_count > chunk_count {
            return Err(ProtocolError::Range("media.chunk_index"));
        }
        if frame_len as usize > MAX_FRAME_BYTES {
            return Err(ProtocolError::TooLarge(frame_len as usize));
        }
        Ok(Self {
            stream,
            codec,
            frame_id,
            chunk_index,
            chunk_count,
            data_count,
            frame_len,
            group_size,
            keyframe,
            is_parity: parity,
            payload: buf[MEDIA_HEADER_LEN..].to_vec(),
        })
    }
}

/// Split an encoded frame into data and parity chunks.
pub fn split_frame(
    stream: MediaStream,
    codec: u8,
    frame_id: u32,
    keyframe: bool,
    frame: &[u8],
    group_size: u16,
) -> Vec<MediaChunk> {
    split_frame_with(stream, codec, frame_id, keyframe, frame, group_size, MAX_CHUNK_PAYLOAD)
}

/// Like [`split_frame`] but with an explicit chunk payload ceiling, used by
/// transports with a small MTU (Bluetooth RFCOMM).
pub fn split_frame_with(
    stream: MediaStream,
    codec: u8,
    frame_id: u32,
    keyframe: bool,
    frame: &[u8],
    group_size: u16,
    max_payload: usize,
) -> Vec<MediaChunk> {
    if frame.is_empty() {
        return Vec::new();
    }
    let max_payload = max_payload.clamp(1, MAX_CHUNK_PAYLOAD);
    let group_size = group_size.max(1) as usize;
    let data_count = frame.len().div_ceil(max_payload);
    // One parity chunk per group, never more than 64 to bound overhead.
    let parity_count = (data_count.div_ceil(group_size)).min(64);
    let chunk_count = data_count + parity_count;
    let mut out = Vec::with_capacity(chunk_count);

    for (i, part) in frame.chunks(max_payload).enumerate() {
        out.push(MediaChunk {
            stream,
            codec,
            frame_id,
            chunk_index: i as u16,
            chunk_count: chunk_count as u16,
            data_count: data_count as u16,
            frame_len: frame.len() as u32,
            group_size: group_size as u16,
            keyframe,
            is_parity: false,
            payload: part.to_vec(),
        });
    }

    for g in 0..parity_count {
        let start = g * group_size;
        let end = (start + group_size).min(data_count);
        if start >= end {
            break;
        }
        let mut parity = vec![0u8; max_payload];
        for i in start..end {
            let chunk = frame.chunks(max_payload).nth(i).unwrap_or(&[]);
            for (p, b) in parity.iter_mut().zip(chunk.iter()) {
                *p ^= *b;
            }
        }
        out.push(MediaChunk {
            stream,
            codec,
            frame_id,
            chunk_index: (data_count + g) as u16,
            chunk_count: chunk_count as u16,
            data_count: data_count as u16,
            frame_len: frame.len() as u32,
            group_size: group_size as u16,
            keyframe,
            is_parity: true,
            payload: parity,
        });
    }

    out
}

/// Reassembles chunks of a frame, repairing single losses with the parity chunks.
pub struct FrameAssembler {
    frame_id: u32,
    data_count: u16,
    frame_len: u32,
    codec: u8,
    keyframe: bool,
    group_size: u16,
    data: Vec<Option<Vec<u8>>>,
    parity: Vec<Option<Vec<u8>>>,
}

impl FrameAssembler {
    pub fn new(chunk: &MediaChunk) -> Self {
        Self {
            frame_id: chunk.frame_id,
            data_count: chunk.data_count,
            frame_len: chunk.frame_len,
            codec: chunk.codec,
            keyframe: chunk.keyframe,
            group_size: chunk.group_size.max(1),
            data: vec![None; chunk.data_count as usize],
            parity: vec![None; chunk.chunk_count.saturating_sub(chunk.data_count) as usize],
        }
    }

    pub fn frame_id(&self) -> u32 {
        self.frame_id
    }

    pub fn codec(&self) -> u8 {
        self.codec
    }

    pub fn is_keyframe(&self) -> bool {
        self.keyframe
    }

    /// Insert a chunk. Returns `Ok(true)` when the frame became complete after this insert.
    pub fn push(&mut self, chunk: &MediaChunk) -> Result<bool> {
        if chunk.frame_id != self.frame_id
            || chunk.chunk_count as usize != self.data.len() + self.parity.len()
        {
            return Err(ProtocolError::Range("chunk does not belong to frame"));
        }
        let already = if chunk.is_parity {
            let slot = chunk.chunk_index as usize - self.data_count as usize;
            let filled = self.parity[slot].is_some();
            if !filled {
                self.parity[slot] = Some(chunk.payload.clone());
            }
            filled
        } else {
            let filled = self.data[chunk.chunk_index as usize].is_some();
            if !filled {
                self.data[chunk.chunk_index as usize] = Some(chunk.payload.clone());
            }
            filled
        };
        if already {
            return Ok(false);
        }
        self.repair();
        Ok(self.is_complete())
    }

    /// Try to rebuild one missing data chunk per group.
    fn repair(&mut self) {
        let group = self.group_size as usize;
        for (g, parity) in self.parity.iter().enumerate() {
            let Some(parity) = parity else { continue };
            let start = g * group;
            let end = (start + group).min(self.data.len());
            if start >= end {
                continue;
            }
            let missing: Vec<usize> =
                (start..end).filter(|i| self.data[*i].is_none()).collect();
            if missing.len() != 1 {
                continue;
            }
            let target = missing[0];
            let mut recovered = parity.clone();
            for i in start..end {
                if i == target {
                    continue;
                }
                if let Some(bytes) = &self.data[i] {
                    for (p, b) in recovered.iter_mut().zip(bytes.iter()) {
                        *p ^= *b;
                    }
                }
            }
            self.data[target] = Some(recovered);
        }
    }

    pub fn is_complete(&self) -> bool {
        self.data.iter().all(|d| d.is_some())
    }

    pub fn missing(&self) -> impl Iterator<Item = u16> + '_ {
        self.data
            .iter()
            .enumerate()
            .filter(|(_, d)| d.is_none())
            .map(|(i, _)| i as u16)
    }

    /// Concatenate the frame. Returns `None` while chunks are still missing.
    pub fn finish(&self) -> Option<Vec<u8>> {
        if !self.is_complete() {
            return None;
        }
        let mut out = Vec::with_capacity(self.frame_len as usize);
        for part in self.data.iter().flatten() {
            out.extend_from_slice(part);
        }
        out.truncate(self.frame_len as usize);
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame_of(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 31 % 251) as u8).collect()
    }

    #[test]
    fn split_and_reassemble_clean() {
        let frame = frame_of(MAX_CHUNK_PAYLOAD * 5 + 77);
        let chunks = split_frame(MediaStream::Video, 0, 42, true, &frame, DEFAULT_GROUP_SIZE);
        assert!(chunks.len() > 5);
        let mut asm = FrameAssembler::new(&chunks[0]);
        for c in &chunks {
            asm.push(c).unwrap();
        }
        assert!(asm.is_complete());
        assert_eq!(asm.finish().unwrap(), frame);
    }

    #[test]
    fn parity_recovers_a_single_loss() {
        let frame = frame_of(MAX_CHUNK_PAYLOAD * 3 + 5);
        let mut chunks = split_frame(MediaStream::Video, 0, 7, false, &frame, DEFAULT_GROUP_SIZE);
        let parity = chunks.pop().expect("parity chunk");
        assert!(parity.is_parity);
        // Drop the second data chunk.
        let lost = chunks.remove(1);
        let mut asm = FrameAssembler::new(&lost);
        for c in &chunks {
            asm.push(c).unwrap();
        }
        assert!(!asm.is_complete());
        asm.push(&parity).unwrap();
        assert!(asm.is_complete(), "parity should have repaired the loss");
        assert_eq!(asm.finish().unwrap(), frame);
    }

    #[test]
    fn two_losses_in_one_group_stay_incomplete() {
        let frame = frame_of(MAX_CHUNK_PAYLOAD * 3);
        let mut chunks = split_frame(MediaStream::Video, 0, 9, false, &frame, DEFAULT_GROUP_SIZE);
        let parity = chunks.pop().unwrap();
        chunks.remove(1);
        chunks.remove(1);
        let mut asm = FrameAssembler::new(&parity);
        for c in &chunks {
            asm.push(c).unwrap();
        }
        asm.push(&parity).unwrap();
        assert!(!asm.is_complete());
        assert_eq!(asm.missing().count(), 2);
    }

    #[test]
    fn chunk_wire_roundtrip() {
        let frame = frame_of(1000);
        let chunks = split_frame(MediaStream::Video, 0, 3, true, &frame, DEFAULT_GROUP_SIZE);
        for c in &chunks {
            let decoded = MediaChunk::decode(&c.encode()).unwrap();
            assert_eq!(decoded.frame_id, c.frame_id);
            assert_eq!(decoded.payload, c.payload);
            assert_eq!(decoded.is_parity, c.is_parity);
            assert!(decoded.encode().len() <= MAX_DATAGRAM - crate::HEADER_LEN - TAG_LEN);
        }
    }
}
