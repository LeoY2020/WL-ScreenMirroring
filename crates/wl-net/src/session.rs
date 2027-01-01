//! Established session: encrypted media/control channels over one UDP socket.

use std::collections::BTreeMap;
use std::io;
use std::time::{Duration, Instant};

use log::{debug, warn};
use wl_proto::control::ControlMessage;
use wl_proto::feedback::Feedback;
use wl_proto::header::flags;
use wl_proto::input::InputEvent;
use wl_proto::media::{
    split_frame_with, FrameAssembler, MediaChunk, MediaStream, DEFAULT_GROUP_SIZE,
};
use wl_proto::{PacketHeader, PacketType, TrafficKeys, TransportCipher, Writer, MAX_DATAGRAM};

use crate::reliability::{ReliableReceiver, ReliableSender};
use crate::socket::PacketIo;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionConfig {
    /// Data chunks per FEC group.
    pub group_size: u16,
    pub reliable_retry_ms: u64,
    pub max_reliable_tries: u32,
    /// How many encoded frames are kept for NACK repair.
    pub frame_cache: usize,
    /// Target video bitrate requested by the sender (kbit/s).
    pub target_kbps: u32,
    /// 单个媒体分片的最大明文负载（蓝牙 RFCOMM 的 MTU 很小，需要调低）。
    pub max_chunk_payload: usize,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            group_size: DEFAULT_GROUP_SIZE,
            reliable_retry_ms: 60,
            max_reliable_tries: 12,
            frame_cache: 24,
            target_kbps: 8_000,
            max_chunk_payload: wl_proto::media::MAX_CHUNK_PAYLOAD,
        }
    }
}

impl SessionConfig {
    /// 蓝牙应急链路：RFCOMM 的 L2CAP MTU 通常只有 1 KB 左右，且带宽极低。
    pub fn bluetooth() -> Self {
        Self {
            group_size: 4,
            max_reliable_tries: 9,
            frame_cache: 12,
            target_kbps: 400,
            max_chunk_payload: 600,
            ..Self::default()
        }
    }
}

/// A fully reassembled encoded frame.
#[derive(Debug, Clone)]
pub struct VideoFrame {
    pub frame_id: u32,
    pub keyframe: bool,
    pub codec: u8,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone)]
pub enum NetEvent {
    Control(ControlMessage),
    Video(VideoFrame),
    Audio(VideoFrame),
    Input(InputEvent),
    Feedback(Feedback),
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SessionStats {
    pub rtt_ms: u16,
    pub recv_kbps: u32,
    pub loss_permille: u16,
    pub frames_sent: u32,
    pub frames_received: u32,
    pub frames_dropped: u32,
    pub bytes_sent: u64,
    pub bytes_received: u64,
}

pub struct NetSession {
    io: PacketIo,
    cipher: TransportCipher,
    session: u32,
    cfg: SessionConfig,
    control_tx: ReliableSender,
    control_rx: ReliableReceiver,
    input_tx: ReliableSender,
    input_rx: ReliableReceiver,
    next_frame_id: u32,
    sent_chunks: BTreeMap<u32, Vec<MediaChunk>>,
    assemblers: BTreeMap<u32, FrameAssembler>,
    /// Newest frame id we have seen, used to drop stale assemblers.
    newest_frame_id: u32,
    last_nack_at: Instant,
    last_ping_at: Instant,
    last_stats_at: Instant,
    stats: SessionStats,
    last_feedback: Feedback,
    /// Bytes received since `last_stats_at`.
    window_bytes: u64,
    /// Chunks expected/received since the last feedback.
    window_expected: u32,
    window_received: u32,
    pub closed: Option<String>,
}

impl NetSession {
    pub fn new(io: PacketIo, keys: TrafficKeys, session: u32, cfg: SessionConfig) -> Self {
        let cipher = TransportCipher::new(keys.send, keys.recv);
        let now = Instant::now();
        Self {
            io,
            cipher,
            session,
            cfg,
            control_tx: ReliableSender::new(
                Duration::from_millis(cfg.reliable_retry_ms),
                cfg.max_reliable_tries,
            ),
            control_rx: ReliableReceiver::new(),
            input_tx: ReliableSender::new(
                Duration::from_millis(cfg.reliable_retry_ms),
                cfg.max_reliable_tries,
            ),
            input_rx: ReliableReceiver::new(),
            next_frame_id: 1,
            sent_chunks: BTreeMap::new(),
            assemblers: BTreeMap::new(),
            newest_frame_id: 0,
            last_nack_at: now - Duration::from_millis(50),
            last_ping_at: now,
            last_stats_at: now,
            stats: SessionStats::default(),
            last_feedback: Feedback::default(),
            window_bytes: 0,
            window_expected: 0,
            window_received: 0,
            closed: None,
        }
    }

    pub fn session_id(&self) -> u32 {
        self.session
    }

    pub fn stats(&self) -> SessionStats {
        self.stats
    }

    pub fn last_feedback(&self) -> Feedback {
        self.last_feedback
    }

    pub fn cfg(&self) -> &SessionConfig {
        &self.cfg
    }

    pub fn set_target_kbps(&mut self, kbps: u32) {
        self.cfg.target_kbps = kbps;
    }

    pub fn local_addr(&self) -> io::Result<std::net::SocketAddr> {
        self.io.local_addr()
    }

    fn now_ms(&self) -> u32 {
        self.io.now_ms()
    }

    fn seal_send(&mut self, ptype: PacketType, aux: u32, extra_flags: u8, plain: &[u8]) -> io::Result<()> {
        let seq = self.io.next_seq();
        let mut header = PacketHeader::new(ptype, seq, self.now_ms());
        header.session = self.session;
        header.aux = aux;
        header.flags = extra_flags | flags::ENCRYPTED;
        let mut hw = Writer::with_capacity(wl_proto::HEADER_LEN);
        header.encode(&mut hw);
        let aad = hw.as_slice().to_vec();
        let sealed = self
            .cipher
            .seal(seq, &aad, plain)
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
        let n = self.io.send_raw(&header, &sealed)?;
        self.stats.bytes_sent += n as u64;
        Ok(())
    }

    pub fn send_control(&mut self, msg: ControlMessage) -> io::Result<()> {
        let payload = msg.encode();
        let id = self.control_tx.push(payload.clone(), Instant::now());
        self.seal_send(PacketType::Control, id, flags::RELIABLE, &payload)
    }

    pub fn send_input(&mut self, ev: InputEvent) -> io::Result<()> {
        let payload = ev.encode();
        let id = self.input_tx.push(payload.clone(), Instant::now());
        self.seal_send(PacketType::Input, id, flags::RELIABLE, &payload)
    }

    /// Split and send one encoded frame. Returns the frame id.
    pub fn send_frame(
        &mut self,
        stream: MediaStream,
        codec: u8,
        keyframe: bool,
        data: &[u8],
    ) -> io::Result<u32> {
        let frame_id = self.next_frame_id;
        self.next_frame_id = self.next_frame_id.wrapping_add(1).max(1);
        let ptype = match stream {
            MediaStream::Video => PacketType::MediaVideo,
            MediaStream::Audio => PacketType::MediaAudio,
        };
        let chunks = split_frame_with(
            stream,
            codec,
            frame_id,
            keyframe,
            data,
            self.cfg.group_size,
            self.cfg.max_chunk_payload,
        );
        for chunk in &chunks {
            self.transmit_chunk(ptype, chunk, false)?;
        }
        self.stats.frames_sent += 1;
        if self.sent_chunks.len() >= self.cfg.frame_cache {
            let oldest = *self.sent_chunks.keys().next().unwrap();
            self.sent_chunks.remove(&oldest);
        }
        self.sent_chunks.insert(frame_id, chunks);
        Ok(frame_id)
    }

    fn transmit_chunk(&mut self, ptype: PacketType, chunk: &MediaChunk, retransmit: bool) -> io::Result<()> {
        let mut extra = 0u8;
        if chunk.keyframe {
            extra |= flags::KEYFRAME;
        }
        if chunk.is_parity {
            extra |= flags::FEC_PARITY;
        }
        if retransmit {
            extra |= flags::RETRANSMIT;
        }
        let payload = chunk.encode();
        if payload.len() + wl_proto::HEADER_LEN + 16 > MAX_DATAGRAM {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "chunk too large for MTU"));
        }
        self.seal_send(ptype, chunk.frame_id, extra, &payload)
    }

    fn send_feedback(&mut self, fb: Feedback) -> io::Result<()> {
        self.seal_send(PacketType::Feedback, 0, 0, &fb.encode())
    }

    /// Drain incoming datagrams and return the resulting events.
    pub fn poll(&mut self) -> io::Result<Vec<NetEvent>> {
        let mut events = Vec::new();
        let mut budget = 512;
        while budget > 0 {
            budget -= 1;
            let Some((header, from, payload)) = self.io.recv()? else { break };
            if self.io.peer().map(|p| p != from).unwrap_or(false) {
                debug!("ignoring packet from unexpected address {from}");
                continue;
            }
            self.stats.bytes_received += (payload.len() + wl_proto::HEADER_LEN) as u64;
            self.window_bytes += (payload.len() + wl_proto::HEADER_LEN) as u64;
            let ptype = match header.packet_type() {
                Ok(t) => t,
                Err(e) => {
                    debug!("bad packet type: {e}");
                    continue;
                }
            };
            match ptype {
                PacketType::Ping => {
                    let mut pong = PacketHeader::new(PacketType::Pong, self.io.next_seq(), self.now_ms());
                    pong.session = self.session;
                    pong.aux = header.aux;
                    let _ = self.io.send_raw(&pong, &[]);
                }
                PacketType::Pong => {
                    let sent = header.aux;
                    let rtt = self.now_ms().saturating_sub(sent);
                    self.stats.rtt_ms = rtt.min(u16::MAX as u32) as u16;
                }
                PacketType::Bye => {
                    self.closed = Some(String::from_utf8_lossy(&payload).into_owned());
                    events.push(NetEvent::Control(ControlMessage::Stop {
                        reason: self.closed.clone().unwrap_or_default(),
                    }));
                }
                _ => {
                    if header.session != self.session {
                        continue;
                    }
                    let plain = match self.cipher.open(header.seq, &header_bytes(&header), &payload) {
                        Ok(p) => p,
                        Err(e) => {
                            debug!("dropping packet ({}): {e}", header.seq);
                            continue;
                        }
                    };
                    match ptype {
                        PacketType::Control => {
                            for msg in self.control_rx.insert(header.aux, plain) {
                                match ControlMessage::decode(&msg) {
                                    Ok(m) => events.push(NetEvent::Control(m)),
                                    Err(e) => warn!("bad control message: {e}"),
                                }
                            }
                        }
                        PacketType::Input => {
                            for ev in self.input_rx.insert(header.aux, plain) {
                                match InputEvent::decode(&ev) {
                                    Ok(e2) => events.push(NetEvent::Input(e2)),
                                    Err(e) => warn!("bad input event: {e}"),
                                }
                            }
                        }
                        PacketType::Feedback => match Feedback::decode(&plain) {
                            Ok(fb) => {
                                self.last_feedback = fb;
                                self.control_tx.ack(fb.control_ack);
                                self.input_tx.ack(fb.input_ack);
                                self.stats.loss_permille = fb.loss_permille;
                                self.stats.recv_kbps = fb.recv_kbps;
                                if fb.rtt_ms > 0 {
                                    self.stats.rtt_ms = fb.rtt_ms;
                                }
                                self.repair_from_feedback(fb)?;
                                events.push(NetEvent::Feedback(fb));
                            }
                            Err(e) => warn!("bad feedback: {e}"),
                        },
                        PacketType::MediaVideo | PacketType::MediaAudio => {
                            if let Some(ev) = self.on_media_chunk(&plain, header.aux)? {
                                events.push(ev);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        Ok(events)
    }

    fn on_media_chunk(&mut self, payload: &[u8], frame_id: u32) -> io::Result<Option<NetEvent>> {
        let chunk = match MediaChunk::decode(payload) {
            Ok(c) => c,
            Err(e) => {
                warn!("bad media chunk: {e}");
                return Ok(None);
            }
        };
        if chunk.frame_id != frame_id {
            return Ok(None);
        }
        let stream = chunk.stream;
        if frame_id > self.newest_frame_id {
            self.newest_frame_id = frame_id;
            // Drop stale incomplete frames.
            let keep: Vec<u32> = self.assemblers.keys().copied().filter(|f| *f + 12 >= frame_id).collect();
            let drop_ids: Vec<u32> =
                self.assemblers.keys().copied().filter(|f| !keep.contains(f)).collect();
            for id in drop_ids {
                self.assemblers.remove(&id);
                self.stats.frames_dropped += 1;
            }
        }
        let assembler = self
            .assemblers
            .entry(frame_id)
            .or_insert_with(|| FrameAssembler::new(&chunk));
        self.window_expected += 1;
        match assembler.push(&chunk) {
            Ok(true) => {}
            Ok(false) => return Ok(None),
            Err(e) => {
                warn!("chunk rejected: {e}");
                return Ok(None);
            }
        }
        self.window_received += 1;
        let frame = assembler.finish();
        let keyframe = assembler.is_keyframe();
        let codec = assembler.codec();
        self.assemblers.remove(&frame_id);
        let Some(data) = frame else {
            self.stats.frames_dropped += 1;
            return Ok(None);
        };
        self.stats.frames_received += 1;
        let vf = VideoFrame { frame_id, keyframe, codec, data };
        Ok(Some(match stream {
            MediaStream::Video => NetEvent::Video(vf),
            MediaStream::Audio => NetEvent::Audio(vf),
        }))
    }

    /// Respond to a NACK with the cached chunks.
    fn repair_from_feedback(&mut self, fb: Feedback) -> io::Result<()> {
        if fb.nack_mask == 0 {
            return Ok(());
        }
        let Some(chunks) = self.sent_chunks.get(&fb.ref_frame_id).cloned() else {
            return Ok(());
        };
        for (i, chunk) in chunks.iter().enumerate().take(64) {
            if fb.nack_mask & (1u64 << i) == 0 {
                continue;
            }
            let ptype = match chunk.stream {
                MediaStream::Video => PacketType::MediaVideo,
                MediaStream::Audio => PacketType::MediaAudio,
            };
            self.transmit_chunk(ptype, chunk, true)?;
        }
        Ok(())
    }

    /// Timers: retransmits, keepalive, NACKs and statistics.
    pub fn tick(&mut self) -> io::Result<()> {
        let now = Instant::now();

        for (id, payload, _) in self.control_tx.take_due(now) {
            self.seal_send(PacketType::Control, id, flags::RELIABLE, &payload)?;
        }
        for (id, payload, _) in self.input_tx.take_due(now) {
            self.seal_send(PacketType::Input, id, flags::RELIABLE, &payload)?;
        }

        if now.duration_since(self.last_ping_at) >= Duration::from_millis(500) {
            self.last_ping_at = now;
            let mut ping = PacketHeader::new(PacketType::Ping, self.io.next_seq(), self.now_ms());
            ping.session = self.session;
            ping.aux = self.now_ms();
            let _ = self.io.send_raw(&ping, &[]);
        }

        if now.duration_since(self.last_nack_at) >= Duration::from_millis(6) {
            self.last_nack_at = now;
            if let Some(fb) = self.pending_nack() {
                let _ = self.send_feedback(fb);
            }
        }

        if now.duration_since(self.last_stats_at) >= Duration::from_millis(500) {
            let elapsed = now.duration_since(self.last_stats_at).as_secs_f32().max(0.001);
            self.stats.recv_kbps = (self.window_bytes as f32 * 8.0 / elapsed / 1000.0) as u32;
            if self.window_expected > 0 {
                let lost = self.window_expected.saturating_sub(self.window_received);
                self.stats.loss_permille =
                    ((lost as f32 / self.window_expected as f32) * 1000.0) as u16;
            }
            self.last_stats_at = now;
            self.window_bytes = 0;
            self.window_expected = 0;
            self.window_received = 0;
            let fb = Feedback {
                ref_frame_id: self.newest_frame_id,
                nack_mask: 0,
                recv_kbps: self.stats.recv_kbps,
                loss_permille: self.stats.loss_permille,
                rtt_ms: self.stats.rtt_ms,
                control_ack: self.control_rx.ack(),
                input_ack: self.input_rx.ack(),
                buffer_ms: 0,
                jitter_ms: 0,
            };
            self.last_feedback = fb;
            let _ = self.send_feedback(fb);
        }
        Ok(())
    }

    fn pending_nack(&self) -> Option<Feedback> {
        let (frame_id, assembler) = self.assemblers.iter().next_back()?;
        let mut mask = 0u64;
        for idx in assembler.missing() {
            if idx < 64 {
                mask |= 1u64 << idx;
            }
        }
        if mask == 0 {
            return None;
        }
        Some(Feedback {
            ref_frame_id: *frame_id,
            nack_mask: mask,
            recv_kbps: self.stats.recv_kbps,
            loss_permille: self.stats.loss_permille,
            rtt_ms: self.stats.rtt_ms,
            control_ack: self.control_rx.ack(),
            input_ack: self.input_rx.ack(),
            buffer_ms: 0,
            jitter_ms: 0,
        })
    }

    pub fn shutdown(&mut self, reason: &str) {
        let mut h = PacketHeader::new(PacketType::Bye, self.io.next_seq(), self.now_ms());
        h.session = self.session;
        let seq = h.seq;
        let mut hw = Writer::with_capacity(wl_proto::HEADER_LEN);
        h.encode(&mut hw);
        let aad = hw.as_slice().to_vec();
        if let Ok(sealed) = self.cipher.seal(seq, &aad, reason.as_bytes()) {
            let _ = self.io.send_raw(&h, &sealed);
        }
    }
}

fn header_bytes(header: &PacketHeader) -> Vec<u8> {
    let mut w = Writer::with_capacity(wl_proto::HEADER_LEN);
    header.encode(&mut w);
    w.into_vec()
}
