//! Handshake / pairing state machine.
//!
//! ```text
//! sender                                  receiver
//!   Hello  ------------------------------>
//!          <------------------------------  HelloAck
//!   Confirm ----------------------------->       (SAS check on receiver)
//!          <------------------------------  Confirm
//!          <------------------------------  Established
//!   Established ------------------------->
//! ```
//! Both sides compare a six digit code derived from the X25519 public keys the
//! first time they see each other; afterwards the peer id is pinned and the
//! session starts without interaction.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use wl_proto::crypto::{confirm_tag, transcript_hash};
use wl_proto::handshake::{caps, role, Hello, HelloAck};
use wl_proto::{Identity, PacketHeader, PacketType, TrafficKeys, PROTOCOL_VERSION};

use crate::socket::PacketIo;

#[derive(Debug, Clone)]
pub struct HandshakeConfig {
    /// `role::SENDER` initiates, `role::RECEIVER` waits.
    pub role: u8,
    pub caps: u32,
    pub device_name: String,
    pub preferred_transport: u8,
    pub timeout: Duration,
    /// Peer ids that were paired before and are accepted without a prompt.
    pub trusted_peers: Vec<[u8; 16]>,
}

impl HandshakeConfig {
    pub fn sender(name: impl Into<String>, caps: u32) -> Self {
        Self {
            role: role::SENDER,
            caps,
            device_name: name.into(),
            preferred_transport: wl_proto::handshake::transport_mode::AUTO,
            timeout: Duration::from_secs(20),
            trusted_peers: Vec::new(),
        }
    }

    pub fn receiver(name: impl Into<String>, caps: u32) -> Self {
        Self { role: role::RECEIVER, ..Self::sender(name, caps) }
    }
}

#[derive(Debug, Clone)]
pub struct PeerInfo {
    pub name: String,
    pub peer_id: [u8; 16],
    pub caps: u32,
    pub addr: SocketAddr,
    /// Six digit code the user compares on both screens.
    pub sas: String,
    pub transport: u8,
}

pub struct HandshakeResult {
    pub io: PacketIo,
    pub keys: TrafficKeys,
    pub peer: PeerInfo,
    pub session: u32,
}

/// Ask the user whether to trust `peer` (shown with its SAS). Return `true` to pair.
pub type ConfirmFn<'a> = dyn Fn(&PeerInfo) -> bool + 'a;

pub fn perform_handshake(
    io: PacketIo,
    identity: &Identity,
    cfg: &HandshakeConfig,
    confirm: &ConfirmFn,
) -> Result<HandshakeResult> {
    if cfg.role == role::SENDER {
        handshake_sender(io, identity, cfg, confirm)
    } else {
        handshake_receiver(io, identity, cfg, confirm)
    }
}

fn decode_plain(ptype: PacketType, payload: &[u8], header: &PacketHeader) -> Option<Vec<u8>> {
    if header.ptype != ptype as u8 {
        return None;
    }
    Some(payload.to_vec())
}

fn next_session_id() -> u32 {
    use rand::Rng;
    loop {
        let v: u32 = rand::thread_rng().gen();
        if v != 0 {
            return v;
        }
    }
}

fn handshake_sender(
    mut io: PacketIo,
    identity: &Identity,
    cfg: &HandshakeConfig,
    confirm: &ConfirmFn,
) -> Result<HandshakeResult> {
    let hello = Hello {
        min_version: PROTOCOL_VERSION,
        max_version: PROTOCOL_VERSION,
        role: role::SENDER,
        public_key: identity.public_bytes(),
        salt: rand::random::<[u8; 4]>(),
        peer_id: identity.peer_id(),
        caps: cfg.caps,
        device_name: cfg.device_name.clone(),
        preferred_transport: cfg.preferred_transport,
    };
    let hello_bytes = hello.encode();
    let mut hello_header = PacketHeader::new(PacketType::Hello, io.next_seq(), io.now_ms());
    hello_header.set_flag(wl_proto::header::flags::RELIABLE, false);

    let deadline = Instant::now() + cfg.timeout;
    let mut last_hello = Instant::now() - Duration::from_secs(1);
    let mut ack: Option<(HelloAck, Vec<u8>)> = None;

    while Instant::now() < deadline && ack.is_none() {
        if last_hello.elapsed() >= Duration::from_millis(250) {
            io.send_raw(&hello_header, &hello_bytes)?;
            last_hello = Instant::now();
        }
        while let Some((h, from, payload)) = io.recv()? {
            match h.packet_type() {
                Ok(PacketType::HelloAck) => {
                    let parsed = HelloAck::decode(&payload).context("decode HelloAck")?;
                    io.set_peer(from);
                    ack = Some((parsed, decode_plain(PacketType::HelloAck, &payload, &h).unwrap()));
                    break;
                }
                Ok(PacketType::Refuse) => {
                    bail!("对方拒绝连接：{}", String::from_utf8_lossy(&payload));
                }
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }

    let (ack, ack_bytes) = ack.ok_or_else(|| anyhow!("等待显示端响应超时"))?;
    if ack.version != PROTOCOL_VERSION {
        bail!("协议版本不一致：对端 {}.x", ack.version);
    }

    let transcript = transcript_hash(&[hello_bytes.as_slice(), ack_bytes.as_slice()]);
    let keys = TrafficKeys::derive(
        identity,
        &ack.public_key,
        &transcript,
        true,
        hello.salt,
        ack.salt,
    )?;

    let peer = PeerInfo {
        name: ack.device_name.clone(),
        peer_id: ack.peer_id,
        caps: ack.caps,
        addr: io.peer().expect("peer set"),
        sas: keys.sas.clone(),
        transport: ack.transport,
    };

    let tag = confirm_tag(&keys.confirm_key, &transcript);
    let mut confirm_header = PacketHeader::new(PacketType::Confirm, io.next_seq(), io.now_ms());
    confirm_header.aux = 1;

    let deadline = Instant::now() + cfg.timeout;
    let mut authenticated = false;
    let mut last_confirm = Instant::now() - Duration::from_secs(1);
    while Instant::now() < deadline {
        if !authenticated && last_confirm.elapsed() >= Duration::from_millis(250) {
            io.send_raw(&confirm_header, &tag)?;
            last_confirm = Instant::now();
        }
        while let Some((h, _from, payload)) = io.recv()? {
            match h.packet_type() {
                Ok(PacketType::Confirm) => {
                    if payload.len() != 32 {
                        bail!("Confirm 负载长度错误");
                    }
                    let expected = confirm_tag(&keys.confirm_key, &transcript);
                    if !constant_time_eq(&payload, &expected) {
                        bail!("对端身份校验失败（配对码不匹配）");
                    }
                    if !authenticated {
                        authenticated = true;
                        // The sender owns the session id; announce it once we are sure
                        // the peer really holds the same key.
                        let session = next_session_id();
                        let mut est = PacketHeader::new(PacketType::Established, io.next_seq(), io.now_ms());
                        est.session = session;
                        io.send_raw(&est, &[])?;
                        return Ok(HandshakeResult { io, keys, peer, session });
                    }
                }
                Ok(PacketType::Refuse) => bail!("对方拒绝配对"),
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let _ = confirm;
    Err(anyhow!("配对超时"))
}

fn handshake_receiver(
    mut io: PacketIo,
    identity: &Identity,
    cfg: &HandshakeConfig,
    confirm: &ConfirmFn,
) -> Result<HandshakeResult> {
    let deadline = Instant::now() + cfg.timeout;
    let mut hello: Option<(Hello, Vec<u8>, SocketAddr)> = None;
    while Instant::now() < deadline && hello.is_none() {
        while let Some((h, from, payload)) = io.recv()? {
            if h.ptype != PacketType::Hello as u8 {
                continue;
            }
            let parsed = Hello::decode(&payload).context("decode Hello")?;
            if parsed.max_version < PROTOCOL_VERSION || parsed.min_version > PROTOCOL_VERSION {
                let mut refuse = PacketHeader::new(PacketType::Refuse, io.next_seq(), io.now_ms());
                refuse.session = 0;
                io.send_to(from, &refuse, "协议版本不兼容".as_bytes())?;
                continue;
            }
            io.set_peer(from);
            hello = Some((parsed, payload.clone(), from));
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let (hello, hello_bytes, from) = hello.ok_or_else(|| anyhow!("等待投屏端连接超时"))?;

    let mut ack = HelloAck {
        version: PROTOCOL_VERSION,
        role: role::RECEIVER,
        public_key: identity.public_bytes(),
        salt: rand::random::<[u8; 4]>(),
        peer_id: identity.peer_id(),
        caps: cfg.caps & hello.caps,
        device_name: cfg.device_name.clone(),
        transport: hello.preferred_transport,
    };
    if ack.caps & caps::HARDWARE_H264 == 0 {
        // H.264 is the baseline: if the sender cannot do hardware we still accept.
        ack.caps |= hello.caps & caps::HARDWARE_H264;
    }
    let ack_bytes = ack.encode();

    let transcript = transcript_hash(&[hello_bytes.as_slice(), ack_bytes.as_slice()]);
    let keys = TrafficKeys::derive(
        identity,
        &hello.public_key,
        &transcript,
        false,
        ack.salt,
        hello.salt,
    )?;

    let peer = PeerInfo {
        name: hello.device_name.clone(),
        peer_id: hello.peer_id,
        caps: hello.caps,
        addr: from,
        sas: keys.sas.clone(),
        transport: hello.preferred_transport,
    };

    let trusted = cfg.trusted_peers.iter().any(|id| *id == hello.peer_id);
    let accepted = trusted || confirm(&peer);
    if !accepted {
        let mut refuse = PacketHeader::new(PacketType::Refuse, io.next_seq(), io.now_ms());
        refuse.session = 0;
        io.send_to(from, &refuse, "用户拒绝了配对".as_bytes())?;
        bail!("用户拒绝了来自 {} 的连接", peer.name);
    }

    let mut ack_header = PacketHeader::new(PacketType::HelloAck, io.next_seq(), io.now_ms());
    ack_header.set_flag(wl_proto::header::flags::RELIABLE, false);

    let deadline = Instant::now() + cfg.timeout;
    let mut last_ack = Instant::now() - Duration::from_secs(1);
    let mut peer_confirm_seen = false;
    let expected_tag = confirm_tag(&keys.confirm_key, &transcript);

    while Instant::now() < deadline {
        if last_ack.elapsed() >= Duration::from_millis(250) {
            io.send_raw(&ack_header, &ack_bytes)?;
            last_ack = Instant::now();
        }
        while let Some((h, _from, payload)) = io.recv()? {
            match h.packet_type() {
                Ok(PacketType::Confirm) => {
                    if !constant_time_eq(&payload, &expected_tag) {
                        let mut refuse = PacketHeader::new(PacketType::Refuse, io.next_seq(), io.now_ms());
                        refuse.session = 0;
                        io.send_to(from, &refuse, "身份校验失败".as_bytes())?;
                        bail!("投屏端身份校验失败");
                    }
                    peer_confirm_seen = true;
                    // Echo our own tag so the sender can verify us too.
                    let mut m = PacketHeader::new(PacketType::Confirm, io.next_seq(), io.now_ms());
                    m.aux = 1;
                    io.send_raw(&m, &expected_tag)?;
                }
                Ok(PacketType::Established) if peer_confirm_seen => {
                    // The sender owns the session id, adopt it and echo it back so the
                    // sender knows we are ready even if its own retransmit was lost.
                    let session = h.session;
                    let mut est = PacketHeader::new(PacketType::Established, io.next_seq(), io.now_ms());
                    est.session = session;
                    io.send_raw(&est, &[])?;
                    return Ok(HandshakeResult { io, keys, peer, session });
                }
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    Err(anyhow!("配对超时"))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}
