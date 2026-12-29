//! Per-peer RakNet delivery after duplicate filtering and split reassembly.
use super::{
    ConnectedPacket, Connection, SnapshotOrder, MAX_AHEAD, ORDERING_CHANNELS, SEQUENCE_HALF,
    SEQUENCE_MASK,
};
use std::collections::BTreeMap;

const MAX_BUFFERED_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, Default)]
pub(super) struct ReceiveOrder {
    next: [u32; ORDERING_CHANNELS],
    latest: [Option<SnapshotOrder>; ORDERING_CHANNELS],
    pending: BTreeMap<(u8, u32, bool), ConnectedPacket>,
    bytes: usize,
}

impl ReceiveOrder {
    fn deliver(&mut self, packet: ConnectedPacket, out: &mut Vec<ConnectedPacket>) -> bool {
        let (Some(channel), Some(group)) = (packet.ordering_channel, packet.ordering_index) else {
            out.push(packet);
            return true;
        };
        let c = channel as usize;
        if c >= ORDERING_CHANNELS {
            return false;
        }
        let distance = group.wrapping_sub(self.next[c]) & SEQUENCE_MASK;
        if distance >= SEQUENCE_HALF {
            return true;
        }
        if distance > 0 {
            let key = (channel, group, packet.sequencing_index.is_none());
            if let Some(old) = self.pending.get(&key) {
                if !packet
                    .snapshot_order()
                    .unwrap()
                    .is_newer_than(old.snapshot_order().unwrap())
                {
                    return true;
                }
                self.bytes -= old.payload.len();
            } else if self.pending.len() >= MAX_AHEAD {
                return false;
            }
            self.bytes += packet.payload.len();
            if self.bytes > MAX_BUFFERED_BYTES {
                return false;
            }
            self.pending.insert(key, packet);
            return true;
        }
        self.ready(c, packet, out);
        loop {
            let key = (channel, self.next[c], false);
            if let Some(snapshot) = self.pending.remove(&key) {
                self.bytes -= snapshot.payload.len();
                self.ready(c, snapshot, out);
            }
            let Some(ordered) = self.pending.remove(&(channel, self.next[c], true)) else {
                break;
            };
            self.bytes -= ordered.payload.len();
            self.ready(c, ordered, out);
        }
        true
    }
    fn ready(&mut self, c: usize, packet: ConnectedPacket, out: &mut Vec<ConnectedPacket>) {
        if packet.sequencing_index.is_some() {
            let order = packet.snapshot_order().unwrap();
            if self.latest[c].is_some_and(|prev| !order.is_newer_than(prev)) {
                return;
            }
            self.latest[c] = Some(order);
        } else {
            self.next[c] = (self.next[c] + 1) & SEQUENCE_MASK;
            self.latest[c] = None;
        }
        out.push(packet);
    }
}
impl Connection {
    /// Release complete messages in channel order. A peer exceeding the
    /// receive bounds cannot safely continue past an acknowledged gap.
    pub fn deliver_complete(&mut self, packet: ConnectedPacket, out: &mut Vec<ConnectedPacket>) {
        if !self.dead && !self.receive_order.deliver(packet, out) {
            self.dead = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn packet(channel: u8, order: u32, sequence: Option<u32>, value: u8) -> ConnectedPacket {
        ConnectedPacket {
            reliable: sequence.is_none(),
            reliable_index: 0,
            sequencing_index: sequence,
            ordering_index: Some(order),
            ordering_channel: Some(channel),
            split: None,
            payload: vec![value],
        }
    }
    #[test]
    fn separate_channels_close_a_gap_and_keep_only_latest_future_snapshot() {
        let mut q = ReceiveOrder::default();
        let mut out = vec![];
        for p in [
            packet(5, 2, None, 6),
            packet(5, 1, None, 5),
            packet(5, 1, Some(8), 4),
            packet(5, 1, Some(7), 99),
            packet(0, 0, None, 1),
            packet(5, 0, Some(4), 2),
            packet(5, 0, Some(3), 99),
            packet(5, 0, None, 3),
            packet(5, 1, None, 99),
        ] {
            assert!(q.deliver(p, &mut out));
        }
        assert_eq!(
            out.iter().map(|p| p.payload[0]).collect::<Vec<_>>(),
            [1, 2, 3, 4, 5, 6]
        );
        assert_eq!(q.bytes, 0);
        assert!(q.pending.is_empty());
    }
    #[test]
    fn ordered_rollover_does_not_hold_unordered_messages() {
        let mut q = ReceiveOrder::default();
        let mut out = vec![];
        q.next[0] = SEQUENCE_MASK;
        let mut raw = packet(0, 0, None, 1);
        raw.ordering_channel = None;
        raw.ordering_index = None;
        for p in [
            packet(0, 0, None, 3),
            raw,
            packet(0, SEQUENCE_MASK, None, 2),
            packet(0, SEQUENCE_MASK, None, 9),
        ] {
            assert!(q.deliver(p, &mut out));
        }
        assert_eq!(
            out.iter().map(|p| p.payload[0]).collect::<Vec<_>>(),
            [1, 2, 3]
        );
        assert!(!q.deliver(packet(32, 0, None, 4), &mut out));
    }
}
