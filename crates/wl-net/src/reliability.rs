//! Reliable, ordered channels built on top of datagrams (cumulative ack + retry).

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// Outgoing side of a reliable channel.
pub struct ReliableSender {
    next_id: u32,
    pending: BTreeMap<u32, Pending>,
    retry_after: Duration,
    max_tries: u32,
}

struct Pending {
    payload: Vec<u8>,
    last_sent: Instant,
    tries: u32,
}

impl ReliableSender {
    pub fn new(retry_after: Duration, max_tries: u32) -> Self {
        Self { next_id: 1, pending: BTreeMap::new(), retry_after, max_tries }
    }

    /// Queue a payload, returns the message id.
    pub fn push(&mut self, payload: Vec<u8>, now: Instant) -> u32 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.pending.insert(id, Pending { payload, last_sent: now, tries: 1 });
        id
    }

    /// Payloads that have to be (re)sent now. `is_retry` is false for the first send.
    pub fn take_due(&mut self, now: Instant) -> Vec<(u32, Vec<u8>, bool)> {
        let mut out = Vec::new();
        let mut drop_ids = Vec::new();
        for (id, p) in self.pending.iter_mut() {
            if now.duration_since(p.last_sent) >= self.retry_after {
                if p.tries >= self.max_tries {
                    drop_ids.push(*id);
                    continue;
                }
                p.last_sent = now;
                p.tries += 1;
                out.push((*id, p.payload.clone(), true));
            }
        }
        for id in drop_ids {
            self.pending.remove(&id);
        }
        out
    }

    /// Cumulative acknowledgement.
    pub fn ack(&mut self, id: u32) {
        let stale: Vec<u32> = self.pending.range(..=id).map(|(k, _)| *k).collect();
        for k in stale {
            self.pending.remove(&k);
        }
    }

    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    pub fn next_id(&self) -> u32 {
        self.next_id
    }
}

/// Incoming side of a reliable channel, delivers strictly in order.
pub struct ReliableReceiver {
    next_expected: u32,
    buffer: BTreeMap<u32, Vec<u8>>,
}

impl ReliableReceiver {
    pub fn new() -> Self {
        Self { next_expected: 1, buffer: BTreeMap::new() }
    }

    /// Insert a payload, returns everything that is now deliverable in order.
    pub fn insert(&mut self, id: u32, payload: Vec<u8>) -> Vec<Vec<u8>> {
        if id < self.next_expected {
            return Vec::new(); // duplicate of something already delivered
        }
        self.buffer.entry(id).or_insert(payload);
        let mut out = Vec::new();
        while let Some(p) = self.buffer.remove(&self.next_expected) {
            out.push(p);
            self.next_expected = self.next_expected.wrapping_add(1).max(1);
        }
        out
    }

    /// Highest contiguous id received so far (0 = nothing yet).
    pub fn ack(&self) -> u32 {
        self.next_expected.saturating_sub(1)
    }

    pub fn buffered(&self) -> usize {
        self.buffer.len()
    }
}

impl Default for ReliableReceiver {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_order_delivery() {
        let mut r = ReliableReceiver::new();
        assert!(r.insert(2, b"b".to_vec()).is_empty());
        assert_eq!(r.ack(), 0);
        let got = r.insert(1, b"a".to_vec());
        assert_eq!(got, vec![b"a".to_vec(), b"b".to_vec()]);
        assert_eq!(r.ack(), 2);
        assert!(r.insert(1, b"dup".to_vec()).is_empty());
    }

    #[test]
    fn retries_and_acks() {
        let t0 = Instant::now();
        let mut s = ReliableSender::new(Duration::from_millis(10), 3);
        let id = s.push(b"payload".to_vec(), t0);
        assert!(s.take_due(t0).is_empty());
        let due = s.take_due(t0 + Duration::from_millis(11));
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].0, id);
        assert!(due[0].2);
        s.ack(id);
        assert_eq!(s.pending(), 0);
    }

    #[test]
    fn gives_up_after_max_tries() {
        let t0 = Instant::now();
        let mut s = ReliableSender::new(Duration::from_millis(1), 2);
        s.push(b"x".to_vec(), t0);
        let t = t0 + Duration::from_millis(5);
        assert_eq!(s.take_due(t).len(), 1);
        assert_eq!(s.take_due(t + Duration::from_millis(5)).len(), 0);
        assert_eq!(s.pending(), 0);
    }
}
