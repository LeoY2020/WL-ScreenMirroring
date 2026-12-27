//! Handshake key agreement and record encryption.
//!
//! Security goals: a passive or active attacker on the LAN must not be able to
//! decrypt the mirrored screen, nor silently take over a session. We therefore use
//! ephemeral X25519 + HKDF-SHA256 + ChaCha20-Poly1305 for every record and an
//! explicit short authentication string (SAS) that the user compares once per peer.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key as AeadKey, Nonce};
use hkdf::Hkdf;
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroize;

use crate::codec::{ProtocolError, Result};

pub const KEY_LEN: usize = 32;
pub const TAG_LEN: usize = 16;
pub const SALT_LEN: usize = 4;

/// Long term-ish identity key of a peer (ephemeral for now: regenerated per launch,
/// trust is pinned on the public key in the peer store).
pub struct Identity {
    secret: StaticSecret,
    public: PublicKey,
}

impl Identity {
    pub fn generate() -> Self {
        let secret = StaticSecret::random_from_rng(rand::thread_rng());
        let public = PublicKey::from(&secret);
        Self { secret, public }
    }

    pub fn from_secret_bytes(bytes: [u8; KEY_LEN]) -> Self {
        let secret = StaticSecret::from(bytes);
        let public = PublicKey::from(&secret);
        Self { secret, public }
    }

    pub fn public_bytes(&self) -> [u8; 32] {
        self.public.to_bytes()
    }

    pub fn secret_bytes(&self) -> [u8; KEY_LEN] {
        self.secret.to_bytes()
    }

    /// Stable identifier for a peer (used for pinning and UI display).
    pub fn peer_id(&self) -> [u8; 16] {
        let digest = Sha256::digest(self.public_bytes());
        let mut out = [0u8; 16];
        out.copy_from_slice(&digest[..16]);
        out
    }
}

/// One direction of the record layer.
pub struct DirectionKeys {
    key: [u8; KEY_LEN],
    salt: [u8; SALT_LEN],
}

/// Everything needed to encrypt/decrypt a session.
pub struct TrafficKeys {
    pub send: DirectionKeys,
    pub recv: DirectionKeys,
    pub confirm_key: [u8; KEY_LEN],
    /// Fingerprint of the two public keys, stable across a session.
    pub sas: String,
}

impl TrafficKeys {
    /// Derive the session keys.
    ///
    /// * `transcript` - SHA-256 over both handshake messages, binds the keys to it.
    /// * `initiator` - true for the peer that sent `Hello`.
    pub fn derive(
        identity: &Identity,
        peer_public: &[u8; 32],
        transcript: &[u8; 32],
        initiator: bool,
        local_salt: [u8; SALT_LEN],
        peer_salt: [u8; SALT_LEN],
    ) -> Result<Self> {
        let peer = PublicKey::from(*peer_public);
        let shared = identity.secret.diffie_hellman(&peer);
        if shared.as_bytes().iter().all(|b| *b == 0) {
            return Err(ProtocolError::Crypto("degenerate shared secret"));
        }

        let hk = Hkdf::<Sha256>::new(Some(transcript), shared.as_bytes());
        let mut c2s = [0u8; KEY_LEN];
        let mut s2c = [0u8; KEY_LEN];
        let mut confirm = [0u8; KEY_LEN];
        hk.expand(b"wlm-v1 c2s", &mut c2s)
            .map_err(|_| ProtocolError::Crypto("hkdf expand"))?;
        hk.expand(b"wlm-v1 s2c", &mut s2c)
            .map_err(|_| ProtocolError::Crypto("hkdf expand"))?;
        hk.expand(b"wlm-v1 confirm", &mut confirm)
            .map_err(|_| ProtocolError::Crypto("hkdf expand"))?;

        let (send_key, recv_key, send_salt, recv_salt) = if initiator {
            (c2s, s2c, local_salt, peer_salt)
        } else {
            (s2c, c2s, local_salt, peer_salt)
        };

        let sas = sas_code(&identity.public_bytes(), peer_public);
        Ok(Self {
            send: DirectionKeys { key: send_key, salt: send_salt },
            recv: DirectionKeys { key: recv_key, salt: recv_salt },
            confirm_key: confirm,
            sas,
        })
    }
}

impl Drop for DirectionKeys {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

impl DirectionKeys {
    fn cipher(&self) -> ChaCha20Poly1305 {
        ChaCha20Poly1305::new(AeadKey::from_slice(&self.key))
    }

    fn nonce(&self, seq: u32) -> Nonce {
        let mut n = [0u8; 12];
        n[..SALT_LEN].copy_from_slice(&self.salt);
        n[SALT_LEN..].copy_from_slice(&(seq as u64).to_le_bytes());
        *Nonce::from_slice(&n)
    }

    pub fn seal(&self, seq: u32, aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>> {
        self.cipher()
            .encrypt(&self.nonce(seq), Payload { msg: plaintext, aad })
            .map_err(|_| ProtocolError::Crypto("seal failed"))
    }

    pub fn open(&self, seq: u32, aad: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>> {
        if ciphertext.len() < TAG_LEN {
            return Err(ProtocolError::Crypto("short ciphertext"));
        }
        self.cipher()
            .decrypt(&self.nonce(seq), Payload { msg: ciphertext, aad })
            .map_err(|_| ProtocolError::Crypto("authentication failed"))
    }
}

/// Record cipher with replay protection for the receive direction.
pub struct TransportCipher {
    send: DirectionKeys,
    recv: DirectionKeys,
    max_recv_seq: Option<u32>,
    seen: u64,
    highest_contiguous: u32,
}

impl TransportCipher {
    pub fn new(keys: DirectionKeys, peer: DirectionKeys) -> Self {
        Self { send: keys, recv: peer, max_recv_seq: None, seen: 0, highest_contiguous: 0 }
    }

    pub fn seal(&self, seq: u32, aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>> {
        self.send.seal(seq, aad, plaintext)
    }

    /// Open a record, rejecting replays and packets that are too old.
    pub fn open(&mut self, seq: u32, aad: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>> {
        // 先做重放检查，解密成功后才推进窗口，避免伪造包把窗口推到高位。
        if let Some(max) = self.max_recv_seq {
            if seq <= max {
                let back = max - seq;
                if back >= 64 {
                    return Err(ProtocolError::Crypto("replay window exceeded"));
                }
                if self.seen & (1u64 << back) != 0 {
                    return Err(ProtocolError::Crypto("replayed packet"));
                }
            }
        }
        let plain = self.recv.open(seq, aad, ciphertext)?;
        match self.max_recv_seq {
            None => self.max_recv_seq = Some(seq),
            Some(max) if seq > max => {
                let shift = seq - max;
                self.seen = if shift >= 64 { 0 } else { self.seen << shift };
                self.max_recv_seq = Some(seq);
            }
            _ => {}
        }
        if let Some(max) = self.max_recv_seq {
            self.seen |= 1u64 << (max - seq);
        }
        self.highest_contiguous = self.highest_contiguous.max(seq);
        Ok(plain)
    }
}

/// Six digit short authentication string derived from both public keys.
pub fn sas_code(a: &[u8; 32], b: &[u8; 32]) -> String {
    let (first, second) = if a <= b { (a, b) } else { (b, a) };
    let mut h = Sha256::new();
    h.update(b"wlm-v1 sas");
    h.update(first);
    h.update(second);
    let digest = h.finalize();
    let mut v = u64::from_le_bytes(digest[..8].try_into().unwrap());
    v %= 1_000_000;
    format!("{v:06}")
}

/// HMAC-SHA256 over the handshake transcript, keyed by the confirm key.
pub fn confirm_tag(confirm_key: &[u8; KEY_LEN], transcript: &[u8; 32]) -> [u8; 32] {
    use hmac::{Hmac, Mac};
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(confirm_key).expect("hmac key");
    mac.update(b"wlm-v1 confirm");
    mac.update(transcript);
    mac.finalize().into_bytes().into()
}

pub fn transcript_hash(parts: &[&[u8]]) -> [u8; 32] {
    let mut h = Sha256::new();
    for p in parts {
        h.update((p.len() as u32).to_le_bytes());
        h.update(p);
    }
    h.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys_pair() -> (TrafficKeys, TrafficKeys) {
        let a = Identity::generate();
        let b = Identity::generate();
        let tr = transcript_hash(&[b"hello", b"ack"]);
        let sa = [1, 2, 3, 4];
        let sb = [5, 6, 7, 8];
        let ka = TrafficKeys::derive(&a, &b.public_bytes(), &tr, true, sa, sb).unwrap();
        let kb = TrafficKeys::derive(&b, &a.public_bytes(), &tr, false, sb, sa).unwrap();
        (ka, kb)
    }

    #[test]
    fn seal_open_between_peers() {
        let (a, b) = keys_pair();
        assert_eq!(a.sas, b.sas);
        assert_eq!(a.sas.len(), 6);
        let ct = a.send.seal(1, b"hdr", b"screen frame").unwrap();
        let pt = b.recv.open(1, b"hdr", &ct).unwrap();
        assert_eq!(pt, b"screen frame");
    }

    #[test]
    fn tampering_is_detected() {
        let (a, b) = keys_pair();
        let mut ct = a.send.seal(1, b"hdr", b"payload").unwrap();
        ct[0] ^= 0xFF;
        assert!(b.recv.open(1, b"hdr", &ct).is_err());
        let ct = a.send.seal(2, b"hdr", b"payload").unwrap();
        assert!(b.recv.open(2, b"other-hdr", &ct).is_err());
    }

    #[test]
    fn replay_window() {
        let (a, b) = keys_pair();
        let mut cipher = TransportCipher::new(b.send, b.recv);
        let p1 = a.send.seal(1, b"", b"one").unwrap();
        let p2 = a.send.seal(2, b"", b"two").unwrap();
        assert!(cipher.open(1, b"", &p1).is_ok());
        assert_eq!(cipher.open(1, b"", &p1), Err(ProtocolError::Crypto("replayed packet")));
        assert!(cipher.open(2, b"", &p2).is_ok());
    }

    #[test]
    fn confirm_tags_match() {
        let (a, b) = keys_pair();
        let tr = transcript_hash(&[b"x"]);
        assert_eq!(confirm_tag(&a.confirm_key, &tr), confirm_tag(&b.confirm_key, &tr));
    }

    #[test]
    fn sas_is_order_independent() {
        let a = [1u8; 32];
        let b = [2u8; 32];
        assert_eq!(sas_code(&a, &b), sas_code(&b, &a));
    }
}
