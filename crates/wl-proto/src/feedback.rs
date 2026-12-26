//! Receiver feedback: NACKs for missing media chunks, acknowledgements for the
//! reliable channels and transport statistics for the adaptive bitrate controller.

use crate::codec::{Reader, Result, Writer};

pub const FEEDBACK_LEN: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Feedback {
    /// Frame the `nack_mask` refers to.
    pub ref_frame_id: u32,
    /// Bit `n` set = chunk `n` of `ref_frame_id` is still missing.
    pub nack_mask: u64,
    /// Received video bitrate measured by the receiver.
    pub recv_kbps: u32,
    /// Loss in per mille over the last reporting interval.
    pub loss_permille: u16,
    /// Round trip time measured by the sender (echoed back).
    pub rtt_ms: u16,
    /// Highest contiguous control id received.
    pub control_ack: u32,
    /// Highest contiguous input id received.
    pub input_ack: u32,
    /// Playback buffer occupancy in milliseconds.
    pub buffer_ms: u16,
    /// Jitter in milliseconds (mean absolute deviation).
    pub jitter_ms: u16,
}

impl Feedback {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::with_capacity(FEEDBACK_LEN);
        w.u32(self.ref_frame_id)
            .u64(self.nack_mask)
            .u32(self.recv_kbps)
            .u16(self.loss_permille)
            .u16(self.rtt_ms)
            .u32(self.control_ack)
            .u32(self.input_ack)
            .u16(self.buffer_ms)
            .u16(self.jitter_ms);
        w.into_vec()
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = Reader::new(buf);
        Ok(Self {
            ref_frame_id: r.u32("fb.frame")?,
            nack_mask: r.u64("fb.nack")?,
            recv_kbps: r.u32("fb.kbps")?,
            loss_permille: r.u16("fb.loss")?,
            rtt_ms: r.u16("fb.rtt")?,
            control_ack: r.u32("fb.ctrl_ack")?,
            input_ack: r.u32("fb.input_ack")?,
            buffer_ms: r.u16("fb.buffer")?,
            jitter_ms: r.u16("fb.jitter")?,
        })
    }

    pub fn nack_len(&self) -> u32 {
        self.nack_mask.count_ones()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_size() {
        let fb = Feedback {
            ref_frame_id: 900,
            nack_mask: 0b1011,
            recv_kbps: 15_000,
            loss_permille: 12,
            rtt_ms: 8,
            control_ack: 55,
            input_ack: 12,
            buffer_ms: 40,
            jitter_ms: 3,
        };
        let buf = fb.encode();
        assert_eq!(buf.len(), FEEDBACK_LEN);
        assert_eq!(Feedback::decode(&buf).unwrap(), fb);
        assert_eq!(fb.nack_len(), 3);
    }
}
