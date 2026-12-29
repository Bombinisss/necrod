//! RakNet transport for the Project Zomboid Build 42 client.
//!
//! Implements the offline handshake, connected-mode framing, and the reliable
//! ordered/split sender required by the M2 login flow.

mod receive;

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant};

pub const OFFLINE_MAGIC: [u8; 16] = [
    0x00, 0xff, 0xff, 0x00, 0xfe, 0xfe, 0xfe, 0xfe, 0xfd, 0xfd, 0xfd, 0xfd, 0x12, 0x34, 0x56, 0x78,
];
pub const RAKNET_PROTOCOL_VERSION: u8 = 6;
pub const DEFAULT_MTU_SIZE: u16 = 1492;
pub const PING_DELAY_MS: u64 = 5_532;

const DATAGRAM_ID: u8 = 0x84;
const CONTINUOUS_DATAGRAM_ID: u8 = 0x88;
const SERVER_DATAGRAM_ID: u8 = 0x8c;
const UNRELIABLE: u8 = 0x00;
const UNRELIABLE_SEQUENCED: u8 = 0x20;
const RELIABLE: u8 = 0x40;
const RELIABLE_ORDERED: u8 = 0x60;
const RELIABLE_SEQUENCED: u8 = 0x80;
const SPLIT: u8 = 0x10;
// Preserve the captured 1432-byte split at MTU 1492. The largest split
// header is 27 bytes (reliable sequenced), in addition to UDP and IP.
const FRAGMENT_SIZE: usize = DEFAULT_MTU_SIZE as usize - 60;
const ORDERING_CHANNELS: usize = 32;
const ACK_ID: u8 = 0xc0;
const NAK_ID: u8 = 0xa0;
/// Sequence and reliable-index numbers are 24-bit and wrap.
const SEQUENCE_MASK: u32 = 0xff_ffff;
const SEQUENCE_HALF: u32 = 0x80_0000;

/// Datagrams that may be unacknowledged at once. Chunk delivery streams
/// megabytes; without a window a burst overruns the receiver's socket buffer.
pub const SEND_WINDOW: usize = 128;
const INITIAL_RTO: Duration = Duration::from_millis(500);
const MIN_RTO: Duration = Duration::from_millis(60);
const MAX_RTO: Duration = Duration::from_secs(4);
/// A frame resent this many times without an acknowledgement means the peer is gone.
const MAX_RETRIES: u32 = 12;
/// Held-back out-of-order reliable indices from the peer, to bound memory.
const MAX_AHEAD: usize = 4_096;

#[derive(Debug, thiserror::Error)]
pub enum ProtocolError {
    #[error("invalid offline magic")]
    BadOfflineMagic,
    #[error("datagram ends before field")]
    UnexpectedEnd,
    #[error("unknown offline message {0}")]
    UnknownOfflineMessage(u8),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OfflineMessage {
    UnconnectedPing { timestamp: [u8; 8] },
    OpenConnectionRequest1 {
        padding: Vec<u8>,
    },
    OpenConnectionRequest2 {
        server_address: SocketAddr,
        mtu_size: u16,
        client_guid: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectedMessage {
    Acknowledge,
    ConnectionRequest,
    ConnectionRequestAccepted,
    NewIncomingConnection,
    DisconnectionNotification,
    Datagram,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacketMetadata {
    pub sequence: u32,
    pub message: ConnectedMessage,
    pub inner_offset: usize,
    pub payload_length: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectedPacket {
    /// The message carries a reliable index (reliability 2, 3, 4, 6 or 7), so
    /// the receiver must drop duplicates of it.
    pub reliable: bool,
    pub reliable_index: u32,
    pub sequencing_index: Option<u32>,
    pub ordering_index: Option<u32>,
    pub ordering_channel: Option<u8>,
    pub split: Option<(u16, u32, u32)>,
    pub payload: Vec<u8>,
}

/// The position of a snapshot in a RakNet ordering channel. A reliable
/// ordered frame closes its group after all sequenced frames in that group.
#[derive(Debug, Clone, Copy)]
pub struct SnapshotOrder {
    group: u32,
    sequence: Option<u32>,
}

impl ConnectedPacket {
    pub fn snapshot_order(&self) -> Option<SnapshotOrder> {
        Some(SnapshotOrder {
            group: self.ordering_index?,
            sequence: self.sequencing_index,
        })
    }
}

impl SnapshotOrder {
    /// True when this snapshot can replace the one already applied.
    pub fn is_newer_than(self, previous: Self) -> bool {
        if self.group != previous.group {
            return self.group.wrapping_sub(previous.group) & SEQUENCE_MASK < SEQUENCE_HALF;
        }
        match (self.sequence, previous.sequence) {
            (None, Some(_)) => true,
            (Some(current), Some(previous)) => {
                let distance = current.wrapping_sub(previous) & SEQUENCE_MASK;
                distance != 0 && distance < SEQUENCE_HALF
            }
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ServerConfig {
    pub guid: u64,
    pub mtu_size: u16,
    pub ping_delay: Duration,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            guid: 0x0090_0005_1d42_78f4,
            mtu_size: DEFAULT_MTU_SIZE,
            ping_delay: Duration::from_millis(PING_DELAY_MS),
        }
    }
}

/// One message (or fragment of one) waiting for, or awaiting acknowledgement.
/// Kept as fields rather than bytes so a resend can be stamped with a fresh
/// datagram sequence number, as RakNet does.
#[derive(Debug, Clone)]
struct Frame {
    // Additional complete ordered frames share this datagram's fate. Never
    // change the group once sent: an ACK for any copy retires all of it.
    tail: Option<Box<OrderedTail>>,
    reliable_index: u32,
    priority: u8,
    ordering: Option<Ordering>,
    split: Option<(u16, u32, u32)>,
    data: Vec<u8>,
}

#[derive(Debug, Clone, Copy)]
struct Ordering {
    index: u32,
    channel: u8,
    sequencing_index: Option<u32>,
}

#[derive(Debug, Clone, Default)]
struct OrderedTail {
    wire: Vec<u8>,
    payload_bytes: usize,
}

impl Frame {
    fn encode(&self, sequence: u32) -> Vec<u8> {
        let mut bytes = build_reliable_frame(
            sequence,
            self.reliable_index,
            self.ordering,
            self.split,
            &self.data,
        );
        if let Some(tail) = &self.tail {
            bytes.extend_from_slice(&tail.wire);
        }
        bytes
    }
}

#[derive(Debug, Clone)]
struct InFlight {
    frame: Frame,
    last_sent: Instant,
    /// How many times this frame has been resent (0 on the first transmission).
    retries: u32,
}

/// Counters for the reliability layer, for logs and tests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TransportStats {
    pub datagrams_sent: u64,
    pub bytes_sent: u64,
    pub payload_bytes_resent: u64,
    pub acked: u64,
    /// Frames resent because the peer reported the datagram missing.
    pub nak_resends: u64,
    /// Frames resent because no acknowledgement arrived in time.
    pub timeout_resends: u64,
    /// Reliable messages from the peer that were duplicates and were dropped.
    pub duplicates_dropped: u64,
    /// Messages sent unreliably and never retransmitted.
    pub unreliable_sent: u64,
}

/// Smoothed round-trip estimate (RFC 6298 shape), used for the resend timer.
#[derive(Debug, Clone, Copy)]
struct RttEstimator {
    srtt: Option<Duration>,
    rttvar: Duration,
}

impl RttEstimator {
    fn sample(&mut self, rtt: Duration) {
        match self.srtt {
            None => {
                self.srtt = Some(rtt);
                self.rttvar = rtt / 2;
            }
            Some(srtt) => {
                let delta = srtt.abs_diff(rtt);
                self.rttvar = self.rttvar * 3 / 4 + delta / 4;
                self.srtt = Some(srtt * 7 / 8 + rtt / 8);
            }
        }
    }

    fn rto(&self) -> Duration {
        match self.srtt {
            None => INITIAL_RTO,
            Some(srtt) => (srtt + self.rttvar * 4).clamp(MIN_RTO, MAX_RTO),
        }
    }
}

/// Reliable indices received from the peer. A message the peer resends because
/// our acknowledgement was lost arrives twice and must be handled once.
#[derive(Debug, Clone, Default)]
struct ReceivedWindow {
    /// Every index below `base` (modulo 2^24) has been seen.
    base: u32,
    ahead: BTreeSet<u32>,
}

impl ReceivedWindow {
    /// `true` the first time `index` is seen.
    fn accept(&mut self, index: u32) -> bool {
        let distance = index.wrapping_sub(self.base) & SEQUENCE_MASK;
        if distance >= SEQUENCE_HALF {
            return false;
        }
        if distance == 0 {
            self.base = self.base.wrapping_add(1) & SEQUENCE_MASK;
            while self.ahead.remove(&self.base) {
                self.base = self.base.wrapping_add(1) & SEQUENCE_MASK;
            }
            return true;
        }
        if self.ahead.len() >= MAX_AHEAD {
            // A hole that never fills: accept without remembering rather than
            // growing without bound.
            return true;
        }
        self.ahead.insert(index)
    }
}

#[derive(Debug, Clone)]
pub struct Connection {
    pub address: SocketAddr,
    pub guid: u64,
    pub mtu_size: u16,
    datagram_sequence: u32,
    reliable_index: u32,
    send_channels: [SendChannel; ORDERING_CHANNELS],
    split_id: u16,
    splits: HashMap<u16, SplitAssembly>,
    /// Frames not yet transmitted (window full).
    outgoing: VecDeque<Frame>,
    /// Frames to retransmit before anything new goes out.
    resend: VecDeque<(Frame, u32)>,
    in_flight: BTreeMap<u32, InFlight>,
    /// Earlier datagrams can still be acknowledged after their frame is resent.
    retransmitted: BTreeMap<u32, u32>,
    rtt: RttEstimator,
    received: ReceivedWindow,
    receive_order: receive::ReceiveOrder,
    last_received: Instant,
    window: usize,
    clean_acks: usize,
    recovery_until: Option<Instant>,
    dead: bool,
    stats: TransportStats,
}

#[derive(Debug, Clone, Copy, Default)]
struct SendChannel {
    ordering_index: u32,
    sequencing_index: u32,
}

#[derive(Debug, Clone)]
struct SplitAssembly {
    parts: Vec<Option<Vec<u8>>>,
}

impl Connection {
    fn fragment_size(&self) -> usize {
        let overhead = if self.address.is_ipv4() { 60 } else { 80 };
        usize::from(self.mtu_size).saturating_sub(overhead).clamp(1, FRAGMENT_SIZE)
    }

    pub fn new(address: SocketAddr, guid: u64, mtu_size: u16) -> Self {
        Self {
            address,
            guid,
            mtu_size,
            datagram_sequence: 0,
            reliable_index: 0,
            send_channels: [SendChannel::default(); ORDERING_CHANNELS],
            split_id: 0,
            splits: HashMap::new(),
            outgoing: VecDeque::new(),
            resend: VecDeque::new(),
            in_flight: BTreeMap::new(),
            retransmitted: BTreeMap::new(),
            rtt: RttEstimator {
                srtt: None,
                rttvar: Duration::ZERO,
            },
            received: ReceivedWindow::default(),
            receive_order: receive::ReceiveOrder::default(),
            last_received: Instant::now(),
            window: SEND_WINDOW,
            clean_acks: 0,
            recovery_until: None,
            dead: false,
            stats: TransportStats::default(),
        }
    }

    /// Send `message` reliably and in order on ordering channel 0.
    pub fn send_reliable_ordered(&mut self, socket: &UdpSocket, message: &[u8]) -> io::Result<()> {
        self.send_reliable_ordered_on_channel(socket, 0, message)
    }

    /// Send a reliable ordered message on its independent ordering channel.
    pub fn send_reliable_ordered_on_channel(
        &mut self,
        socket: &UdpSocket,
        channel: u8,
        message: &[u8],
    ) -> io::Result<()> {
        self.send_ordered_with_priority(socket, channel, message, 1)
    }

    /// Priority can overtake other streams, never earlier frames in this stream.
    pub fn send_ordered_with_priority(
        &mut self,
        socket: &UdpSocket,
        channel: u8,
        message: &[u8],
        priority: u8,
    ) -> io::Result<()> {
        let ordering = self.next_order(channel)?;
        self.send_with_priority(socket, message, Some(ordering), priority)
    }

    /// Queue a small ordered message for this pass. Call flush before
    /// returning to the receiver. Only adjacent frames on the same ordered
    /// channel and priority can share a sequence number. No timer delay.
    pub fn queue_ordered(
        &mut self,
        channel: u8,
        message: &[u8],
        priority: u8,
    ) -> io::Result<()> {
        if message.len() > self.fragment_size() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "ordered batch requires an unsplit frame"));
        }
        let order = self.next_order(channel)?;
        let frame = self.next_frame(Some(order), None, message, priority);
        if let Some(last) = self.outgoing.back_mut() {
            // Reserve IPv4/IPv6 plus UDP headers. Wire sizes are the four
            // byte RakNet prefix and ten bytes per reliable ordered frame.
            let used = 4 + 10 + last.data.len() + last.tail.as_ref().map_or(0, |t| t.wire.len());
            if last.priority == priority
                && last.split.is_none()
                && last.ordering.is_some_and(|o| o.channel == channel && o.sequencing_index.is_none())
                && used + 10 + message.len() + 48 <= usize::from(self.mtu_size.min(DEFAULT_MTU_SIZE))
            {
                let tail = last.tail.get_or_insert_with(Default::default);
                tail.wire.extend_from_slice(&frame.encode(0)[4..]);
                tail.payload_bytes += message.len();
                return Ok(());
            }
        }
        self.enqueue(frame);
        Ok(())
    }

    fn next_order(&mut self, channel: u8) -> io::Result<Ordering> {
        let counters = self.send_channel(channel)?;
        let ordering = Ordering {
            index: counters.ordering_index,
            channel,
            sequencing_index: None,
        };
        // All fragments share this index. A later sequenced message is part
        // of the next ordering group on this channel.
        counters.ordering_index = counters.ordering_index.wrapping_add(1) & SEQUENCE_MASK;
        counters.sequencing_index = 0;
        Ok(ordering)
    }

    /// Send `message` reliably with no ordering (`RELIABLE`, reliability 2).
    pub fn send_reliable(&mut self, socket: &UdpSocket, message: &[u8]) -> io::Result<()> {
        self.send(socket, message, None)
    }

    /// Send an unordered packet at its application priority (lower comes first).
    pub fn send_reliable_with_priority(
        &mut self,
        socket: &UdpSocket,
        message: &[u8],
        priority: u8,
    ) -> io::Result<()> {
        self.send_with_priority(socket, message, None, priority)
    }

    /// Send `message` with **no reliability** (`UNRELIABLE`, reliability 0): one frame
    /// with no reliable index and no ordering index, sent once. It takes a datagram
    /// sequence number (the peer acknowledges the datagram like any other) but is never
    /// remembered: a lost one is not resent, and a NAK for it finds nothing to resend.
    ///
    /// A message too big for one frame cannot be unreliable (RakNet itself upgrades a
    /// split message to reliable), so it goes out as `RELIABLE`.
    pub fn send_unreliable(&mut self, socket: &UdpSocket, message: &[u8]) -> io::Result<()> {
        self.send_unreliable_with_priority(socket, message, 1)
    }

    /// Only fragmented updates enter the reliable queue.
    pub fn send_unreliable_with_priority(
        &mut self, socket: &UdpSocket, message: &[u8], priority: u8,
    ) -> io::Result<()> {
        if message.len() > self.fragment_size() {
            return self.send_with_priority(socket, message, None, priority);
        }
        self.send_once(socket, message, None)
    }

    /// Send a latest-state update. Sequenced messages share the channel's
    /// current ordering index until its next reliable ordered message.
    pub fn send_unreliable_sequenced(
        &mut self,
        socket: &UdpSocket,
        channel: u8,
        message: &[u8],
    ) -> io::Result<()> {
        self.send_sequenced_with_priority(socket, channel, message, 1)
    }

    /// Unsplit movement bypasses the reliable queue even when that queue is full.
    pub fn send_sequenced_with_priority(
        &mut self, socket: &UdpSocket, channel: u8, message: &[u8], priority: u8,
    ) -> io::Result<()> {
        let counters = self.send_channel(channel)?;
        let ordering = Ordering {
            index: counters.ordering_index,
            channel,
            sequencing_index: Some(counters.sequencing_index),
        };
        counters.sequencing_index = counters.sequencing_index.wrapping_add(1) & SEQUENCE_MASK;
        if message.len() > self.fragment_size() {
            // RakNet upgrades split messages to reliable sequenced.
            return self.send_with_priority(socket, message, Some(ordering), priority);
        }
        self.send_once(socket, message, Some(ordering))
    }

    fn send_channel(&mut self, channel: u8) -> io::Result<&mut SendChannel> {
        self.send_channels
            .get_mut(usize::from(channel))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid RakNet ordering channel",
                )
            })
    }

    fn send_once(
        &mut self,
        socket: &UdpSocket,
        message: &[u8],
        ordering: Option<Ordering>,
    ) -> io::Result<()> {
        let sequence = self.datagram_sequence;
        self.datagram_sequence = self.datagram_sequence.wrapping_add(1) & SEQUENCE_MASK;
        self.stats.bytes_sent += socket.send_to(
            &build_unreliable_frame(sequence, ordering, message),
            self.address,
        )? as u64;
        self.stats.datagrams_sent += 1;
        self.stats.unreliable_sent += 1;
        Ok(())
    }

    /// The message is queued and transmitted as far as the send window allows;
    /// the rest follows as acknowledgements arrive (see [`Connection::tick`]).
    fn send(
        &mut self,
        socket: &UdpSocket,
        message: &[u8],
        ordering: Option<Ordering>,
    ) -> io::Result<()> {
        self.send_with_priority(socket, message, ordering, 1)
    }

    fn send_with_priority(
        &mut self,
        socket: &UdpSocket,
        message: &[u8],
        ordering: Option<Ordering>,
        priority: u8,
    ) -> io::Result<()> {
        let fragment_size = self.fragment_size();
        if message.len() <= fragment_size {
            let frame = self.next_frame(ordering, None, message, priority);
            self.enqueue(frame);
        } else {
            let split_id = self.split_id;
            self.split_id = self.split_id.wrapping_add(1);
            let parts: Vec<&[u8]> = message.chunks(fragment_size).collect();
            let count = parts.len() as u32;
            for (index, part) in parts.iter().enumerate() {
                let split = Some((split_id, count, index as u32));
                let frame = self.next_frame(ordering, split, part, priority);
                self.enqueue(frame);
            }
        }
        self.flush(socket, Instant::now())
    }

    fn enqueue(&mut self, frame: Frame) {
        if self
            .outgoing
            .back()
            .is_none_or(|queued| queued.priority <= frame.priority)
        {
            self.outgoing.push_back(frame);
            return;
        }
        // A later order index cannot be consumed before its predecessor.
        // Keep fragments and older queued messages on this channel ahead of it.
        let index = self.outgoing.iter().rposition(|queued| {
            queued.priority <= frame.priority
                || matches!((queued.ordering, frame.ordering), (Some(a), Some(b)) if a.channel == b.channel)
        }).map_or(0, |i| i + 1);
        self.outgoing.insert(index, frame);
    }

    fn next_frame(
        &mut self,
        ordering: Option<Ordering>,
        split: Option<(u16, u32, u32)>,
        data: &[u8],
        priority: u8,
    ) -> Frame {
        let frame = Frame {
            tail: None,
            reliable_index: self.reliable_index,
            priority,
            ordering,
            split,
            data: data.to_vec(),
        };
        self.reliable_index = self.reliable_index.wrapping_add(1) & SEQUENCE_MASK;
        frame
    }

    /// Transmit resends first, then new frames, while fewer than the window
    /// size are unacknowledged.
    pub fn flush(&mut self, socket: &UdpSocket, now: Instant) -> io::Result<()> {
        while self.in_flight.len() < self.window {
            let (frame, retries) = if let Some(resend) = self.resend.pop_front() {
                resend
            } else if let Some(frame) = self.outgoing.pop_front() {
                (frame, 0)
            } else {
                break;
            };
            let sequence = self.datagram_sequence;
            self.datagram_sequence = self.datagram_sequence.wrapping_add(1) & SEQUENCE_MASK;
            self.stats.bytes_sent += socket.send_to(&frame.encode(sequence), self.address)? as u64;
            if retries > 0 {
                self.stats.payload_bytes_resent += (frame.data.len()
                    + frame.tail.as_ref().map_or(0, |t| t.payload_bytes)) as u64;
            }
            self.stats.datagrams_sent += 1;
            self.in_flight.insert(
                sequence,
                InFlight {
                    frame,
                    last_sent: now,
                    retries,
                },
            );
        }
        Ok(())
    }

    /// Handle an `ACK` (0xc0) or `NAK` (0xa0) datagram from the peer. Returns
    /// `false` when `datagram` is neither.
    ///
    /// An ACK frees the named datagrams (and feeds the round-trip estimate). A
    /// NAK names datagrams the peer saw a gap for: their frames are queued for
    /// immediate retransmission under new sequence numbers.
    pub fn handle_control(
        &mut self,
        socket: &UdpSocket,
        datagram: &[u8],
        now: Instant,
    ) -> io::Result<bool> {
        let Some(&id) = datagram.first() else {
            return Ok(false);
        };
        if id != ACK_ID && id != NAK_ID {
            return Ok(false);
        }
        let Some(ranges) = parse_ranges(&datagram[1..]) else {
            return Ok(true);
        };
        let mut matched_in_flight = false;
        for (low, high) in ranges {
            let sequences: Vec<u32> = self
                .in_flight
                .range(low..=high)
                .map(|(sequence, _)| *sequence)
                .collect();
            for sequence in sequences {
                let Some(entry) = self.in_flight.remove(&sequence) else {
                    continue;
                };
                matched_in_flight = true;
                if id == ACK_ID {
                    self.stats.acked += 1;
                    self.retransmitted
                        .retain(|_, index| *index != entry.frame.reliable_index);
                    if entry.retries == 0 {
                        let rtt = now.saturating_duration_since(entry.last_sent);
                        self.rtt.sample(rtt);
                        self.note_delivery(now);
                    }
                } else {
                    self.note_congestion(now);
                    self.stats.nak_resends += 1;
                    self.retransmitted
                        .insert(sequence, entry.frame.reliable_index);
                    self.resend.push_back((entry.frame, entry.retries));
                }
            }
            if id == ACK_ID {
                let indices: Vec<_> = self
                    .retransmitted
                    .range(low..=high)
                    .map(|(_, index)| *index)
                    .collect();
                for index in indices {
                    // ACK of any transmitted copy proves this reliable frame
                    // arrived. Retire the current copy and any queued retry.
                    let before = self.in_flight.len() + self.resend.len();
                    self.in_flight
                        .retain(|_, entry| entry.frame.reliable_index != index);
                    self.resend
                        .retain(|(frame, _)| frame.reliable_index != index);
                    self.retransmitted.retain(|_, saved| *saved != index);
                    if self.in_flight.len() + self.resend.len() != before {
                        self.stats.acked += 1;
                        matched_in_flight = true;
                    }
                }
            }
        }
        if matched_in_flight {
            self.note_received(now);
        }
        self.flush(socket, now)?;
        Ok(true)
    }

    /// Record valid inbound traffic independently of what remains in the send window.
    pub fn note_received(&mut self, now: Instant) {
        self.last_received = self.last_received.max(now);
    }

    pub fn last_received(&self) -> Instant {
        self.last_received
    }

    /// Resend every frame unacknowledged for longer than the (backed-off)
    /// retransmission timeout, and send anything the window now allows.
    /// Call this regularly; see [`Connection::next_deadline`].
    pub fn tick(&mut self, socket: &UdpSocket, now: Instant) -> io::Result<()> {
        self.tick_through(socket, now, now)
    }

    /// The receiver may still be dispatching queued acknowledgements.
    /// Expire only as far as the processed input, with a bounded allowance
    /// so continued backlog cannot prevent retry. Stamp sends at wall time.
    pub fn tick_through(&mut self, socket: &UdpSocket, now: Instant, through: Instant) -> io::Result<()> {
        let lag = now.saturating_duration_since(through).min(INITIAL_RTO);
        let rto = self.rtt.rto();
        let expired: Vec<u32> = self
            .in_flight
            .iter()
            .filter(|(_, entry)| {
                now.saturating_duration_since(entry.last_sent) >= backoff(rto, entry.retries) + lag
            })
            .map(|(sequence, _)| *sequence)
            .collect();
        for sequence in expired {
            let Some(entry) = self.in_flight.remove(&sequence) else {
                continue;
            };
            if entry.retries >= MAX_RETRIES {
                self.dead = true;
                continue;
            }
            self.note_congestion(now);
            self.stats.timeout_resends += 1;
            self.retransmitted
                .insert(sequence, entry.frame.reliable_index);
            self.resend.push_back((entry.frame, entry.retries + 1));
        }
        self.flush(socket, now)
    }

    /// When [`Connection::tick`] next has work, or `None` with nothing in flight.
    pub fn next_deadline(&self) -> Option<Instant> {
        let rto = self.rtt.rto();
        self.in_flight
            .values()
            .map(|entry| entry.last_sent + backoff(rto, entry.retries))
            .min()
    }

    /// `true` once a frame went unacknowledged through every retry: the peer
    /// has stopped answering and the session can be dropped.
    pub fn is_dead(&self) -> bool {
        self.dead
    }

    pub fn stats(&self) -> TransportStats {
        self.stats
    }

    pub fn smoothed_round_trip(&self) -> Option<Duration> {
        self.rtt.srtt
    }

    /// Limit bulk staging and replaceable traffic with the same window as flush.
    pub fn send_window(&self) -> usize {
        self.window
    }

    fn note_congestion(&mut self, now: Instant) {
        // Several NAK ranges and timeouts can describe one dropped flight.
        // Cut once per RTT, then grow one slot per clean window of ACKs.
        if self.recovery_until.is_some_and(|until| now < until) {
            return;
        }
        let interval = self.rtt.srtt.unwrap_or(INITIAL_RTO).max(Duration::from_millis(10));
        self.recovery_until = Some(now + interval);
        self.window = self.window.min((self.window / 2).max(16));
        self.clean_acks = 0;
    }

    fn note_delivery(&mut self, now: Instant) {
        if self.window == SEND_WINDOW || self.recovery_until.is_some_and(|until| now < until) {
            return;
        }
        self.clean_acks += 1;
        if self.clean_acks >= self.window {
            self.clean_acks = 0;
            self.window += 1;
        }
    }

    /// Datagrams sent and not yet acknowledged.
    pub fn in_flight(&self) -> usize {
        self.in_flight.len()
    }

    /// Datagrams waiting for a flush, window space or retransmission.
    pub fn queued(&self) -> usize {
        self.outgoing.len() + self.resend.len()
    }

    /// `true` the first time the peer's reliable `index` arrives. A repeat is a
    /// retransmission of something already handled.
    pub fn accept_reliable(&mut self, index: u32) -> bool {
        let fresh = self.received.accept(index);
        if !fresh {
            self.stats.duplicates_dropped += 1;
        }
        fresh
    }

    pub fn accept_fragment(
        &mut self,
        split_id: u16,
        count: u32,
        index: u32,
        data: &[u8],
    ) -> Option<Vec<u8>> {
        let count = count as usize;
        if count == 0 || index as usize >= count {
            return None;
        }
        let assembly = self
            .splits
            .entry(split_id)
            .or_insert_with(|| SplitAssembly {
                parts: vec![None; count],
            });
        if assembly.parts.len() != count {
            return None;
        }
        assembly.parts[index as usize] = Some(data.to_vec());
        if assembly.parts.iter().any(Option::is_none) {
            return None;
        }
        let assembly = self.splits.remove(&split_id)?;
        Some(assembly.parts.into_iter().flatten().flatten().collect())
    }
}

impl OfflineMessage {
    pub fn decode(datagram: &[u8]) -> Result<Self, ProtocolError> {
        // PublicServerPinger sends a timestamp before the magic, then a GUID.
        if datagram.first() == Some(&0x01) {
            if datagram.len() != 33 || datagram[9..25] != OFFLINE_MAGIC {
                return Err(ProtocolError::BadOfflineMagic);
            }
            return Ok(Self::UnconnectedPing { timestamp: datagram[1..9].try_into().unwrap() });
        }
        if datagram.len() < 17 || datagram[1..17] != OFFLINE_MAGIC {
            return Err(ProtocolError::BadOfflineMagic);
        }
        match datagram[0] {
            0x05 => {
                if datagram.get(17).copied() != Some(RAKNET_PROTOCOL_VERSION) {
                    return Err(ProtocolError::UnexpectedEnd);
                }
                Ok(Self::OpenConnectionRequest1 {
                    padding: datagram[18..].to_vec(),
                })
            }
            0x07 => {
                let mut cursor = 17;
                let server_address = read_socket_address(datagram, &mut cursor)?;
                let mtu_size = read_u16(datagram, &mut cursor)?;
                let client_guid = read_u64(datagram, &mut cursor)?;
                ensure_end(datagram.len(), cursor)?;
                Ok(Self::OpenConnectionRequest2 {
                    server_address,
                    mtu_size,
                    client_guid,
                })
            }
            message_id => Err(ProtocolError::UnknownOfflineMessage(message_id)),
        }
    }
}

/// Decode every message in one connected datagram.
///
/// Layout: a connected datagram header, a 3-byte datagram sequence, then one or more messages. Each
/// message has `flags:u8`, `bit_length:u16`, optional 3-byte reliable index,
/// optional 3-byte sequencing index, optional 3-byte ordering index plus
/// 1-byte channel, optional split header, then the payload bytes.
pub fn decode_connected_packets(datagram: &[u8]) -> Option<Vec<ConnectedPacket>> {
    if datagram.len() < 4
        || !matches!(
            datagram.first().copied(),
            Some(DATAGRAM_ID | CONTINUOUS_DATAGRAM_ID | SERVER_DATAGRAM_ID)
        )
    {
        return None;
    }
    let mut cursor = 4;
    let mut packets = Vec::new();
    while cursor < datagram.len() {
        let flags = *datagram.get(cursor)?;
        cursor += 1;
        let reliability = flags >> 5;
        let length_bits = u16::from_be_bytes([*datagram.get(cursor)?, *datagram.get(cursor + 1)?]);
        cursor += 2;
        let length = (length_bits as usize).div_ceil(8);
        let has_reliable_index = matches!(reliability, 2..=4 | 6 | 7);
        let reliable_index = if has_reliable_index {
            let value = read_sequence(datagram.get(cursor..cursor + 3)?);
            cursor += 3;
            value
        } else {
            0
        };
        let sequencing_index = if matches!(reliability, 1 | 4) {
            let value = read_sequence(datagram.get(cursor..cursor + 3)?);
            cursor += 3;
            Some(value)
        } else {
            None
        };
        let (ordering_index, ordering_channel) = if matches!(reliability, 1 | 3 | 4 | 7) {
            let value = read_sequence(datagram.get(cursor..cursor + 3)?);
            let channel = *datagram.get(cursor + 3)?;
            cursor += 4;
            (Some(value), Some(channel))
        } else {
            (None, None)
        };
        let split = if flags & SPLIT != 0 {
            let count = u32::from_be_bytes(datagram.get(cursor..cursor + 4)?.try_into().ok()?);
            cursor += 4;
            let split_id = u16::from_be_bytes(datagram.get(cursor..cursor + 2)?.try_into().ok()?);
            cursor += 2;
            let index = u32::from_be_bytes(datagram.get(cursor..cursor + 4)?.try_into().ok()?);
            cursor += 4;
            Some((split_id, count, index))
        } else {
            None
        };
        let data = datagram.get(cursor..cursor + length)?.to_vec();
        cursor += length;
        packets.push(ConnectedPacket {
            reliable: has_reliable_index,
            reliable_index,
            sequencing_index,
            ordering_index,
            ordering_channel,
            split,
            payload: data,
        });
    }
    Some(packets)
}

/// Reply to a connected ping with the echoed timestamp and the server's monotonic time.
pub fn connected_pong(ping: &[u8], server_ms: i64) -> Option<[u8; 17]> {
    let [0x00, timestamp @ ..] = ping else {
        return None;
    };
    let timestamp: &[u8; 8] = timestamp.try_into().ok()?;
    let mut pong = [0; 17];
    pong[0] = 0x03;
    pong[1..9].copy_from_slice(timestamp);
    pong[9..].copy_from_slice(&server_ms.to_be_bytes());
    Some(pong)
}

pub fn decode_connected(datagram: &[u8]) -> Option<PacketMetadata> {
    let packets = decode_connected_packets(datagram)?;
    let first = packets.first()?;
    let message = match first.payload.first().copied()? {
        0x09 => ConnectedMessage::ConnectionRequest,
        0x10 => ConnectedMessage::ConnectionRequestAccepted,
        0x13 => ConnectedMessage::NewIncomingConnection,
        0x15 => ConnectedMessage::DisconnectionNotification,
        _ => ConnectedMessage::Datagram,
    };
    Some(PacketMetadata {
        sequence: 0,
        message,
        inner_offset: 0,
        payload_length: first.payload.len(),
    })
}

pub fn unconnected_pong(config: &ServerConfig, timestamp: [u8; 8]) -> [u8; 33] {
    let mut pong = [0; 33];
    pong[0] = 0x1c;
    pong[1..9].copy_from_slice(&timestamp);
    pong[9..17].copy_from_slice(&config.guid.to_be_bytes());
    pong[17..].copy_from_slice(&OFFLINE_MAGIC);
    pong
}

pub fn build_open_connection_reply_1(config: &ServerConfig) -> Vec<u8> {
    let mut packet = vec![0x06];
    packet.extend_from_slice(&OFFLINE_MAGIC);
    packet.extend_from_slice(&config.guid.to_be_bytes());
    packet.push(0);
    packet.extend_from_slice(&config.mtu_size.to_be_bytes());
    packet
}

pub fn build_open_connection_reply_2(config: &ServerConfig, client_address: SocketAddr) -> Vec<u8> {
    let mut packet = vec![0x08];
    packet.extend_from_slice(&OFFLINE_MAGIC);
    packet.extend_from_slice(&config.guid.to_be_bytes());
    write_socket_address(&mut packet, client_address);
    packet.extend_from_slice(&config.mtu_size.to_be_bytes());
    packet.push(0);
    packet
}

pub fn build_acknowledge(sequence: u32) -> Vec<u8> {
    let mut packet = vec![0xc0, 0x00, 0x01, 0x01];
    push_u24_le(&mut packet, sequence);
    packet
}

pub fn build_connection_request_accepted(
    client_address: SocketAddr,
    system_index: i16,
    request_time: [u8; 8],
    server_time: i64,
) -> Vec<u8> {
    let mut message = vec![0x10];
    write_socket_address(&mut message, client_address);
    message.extend_from_slice(&system_index.to_be_bytes());
    for _ in 0..10 {
        write_socket_address(&mut message, SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)));
    }
    message.extend_from_slice(&request_time);
    message.extend_from_slice(&server_time.to_be_bytes());
    message
}

/// One unfragmented `UNRELIABLE` message (reliability 0): flags `0x00`, the bit length,
/// and the payload. **No reliable index and no ordering index.**
pub fn build_unreliable(sequence: u32, message: &[u8]) -> Vec<u8> {
    build_unreliable_frame(sequence, None, message)
}

fn build_unreliable_frame(sequence: u32, ordering: Option<Ordering>, message: &[u8]) -> Vec<u8> {
    let mut packet = vec![DATAGRAM_ID];
    push_u24_le(&mut packet, sequence);
    packet.push(if ordering.is_some() {
        UNRELIABLE_SEQUENCED
    } else {
        UNRELIABLE
    });
    packet.extend_from_slice(&((message.len() * 8) as u16).to_be_bytes());
    push_ordering(&mut packet, ordering);
    packet.extend_from_slice(message);
    packet
}

pub fn build_reliable_ordered(
    sequence: u32,
    reliable_index: u32,
    ordering_index: u32,
    message: &[u8],
) -> Vec<u8> {
    build_reliable(sequence, reliable_index, Some(ordering_index), message)
}

/// One unfragmented message: `RELIABLE` (0x40) without an ordering index, or
/// `RELIABLE_ORDERED` (0x60) with a 3-byte index and the 1-byte channel 0.
pub fn build_reliable(
    sequence: u32,
    reliable_index: u32,
    ordering_index: Option<u32>,
    message: &[u8],
) -> Vec<u8> {
    let ordering = ordering_index.map(|index| Ordering {
        index,
        channel: 0,
        sequencing_index: None,
    });
    build_reliable_frame(sequence, reliable_index, ordering, None, message)
}

/// For a split message each fragment repeats the ordering fields and adds
/// `(split_id, count, index)`.
fn build_reliable_frame(
    sequence: u32,
    reliable_index: u32,
    ordering: Option<Ordering>,
    split: Option<(u16, u32, u32)>,
    data: &[u8],
) -> Vec<u8> {
    let (datagram_id, split_flag) = if split.is_some() {
        (SERVER_DATAGRAM_ID, SPLIT)
    } else {
        (DATAGRAM_ID, 0)
    };
    let reliability = match ordering {
        None => RELIABLE,
        Some(Ordering {
            sequencing_index: Some(_),
            ..
        }) => RELIABLE_SEQUENCED,
        Some(_) => RELIABLE_ORDERED,
    };
    let mut packet = vec![datagram_id];
    push_u24_le(&mut packet, sequence);
    packet.push(split_flag | reliability);
    packet.extend_from_slice(&((data.len() * 8) as u16).to_be_bytes());
    push_u24_le(&mut packet, reliable_index);
    push_ordering(&mut packet, ordering);
    if let Some((split_id, count, index)) = split {
        packet.extend_from_slice(&count.to_be_bytes());
        packet.extend_from_slice(&split_id.to_be_bytes());
        packet.extend_from_slice(&index.to_be_bytes());
    }
    packet.extend_from_slice(data);
    packet
}

fn backoff(rto: Duration, retries: u32) -> Duration {
    rto.saturating_mul(1 << retries.min(5)).min(MAX_RTO)
}

/// Ranges of an ACK/NAK body: `u16` count, then per range a singleton byte, a
/// 3-byte little-endian low and, unless singleton, a high.
fn parse_ranges(body: &[u8]) -> Option<Vec<(u32, u32)>> {
    let count = u16::from_be_bytes([*body.first()?, *body.get(1)?]) as usize;
    if count > (body.len() - 2) / 4 {
        return None;
    }
    let mut cursor = 2;
    let mut ranges = Vec::with_capacity(count);
    for _ in 0..count {
        let singleton = match body.get(cursor)? {
            0 => false,
            1 => true,
            _ => return None,
        };
        cursor += 1;
        let low = read_sequence(body.get(cursor..cursor + 3)?);
        cursor += 3;
        let high = if singleton {
            low
        } else {
            let high = read_sequence(body.get(cursor..cursor + 3)?);
            cursor += 3;
            high
        };
        if high < low {
            return None;
        }
        ranges.push((low, high));
    }
    (cursor == body.len()).then_some(ranges)
}

/// A NAK for the datagram sequences in `ranges`, as a client builds it.
pub fn build_nak(ranges: &[(u32, u32)]) -> Vec<u8> {
    build_ranges(NAK_ID, ranges)
}

/// An ACK for the datagram sequences in `ranges` (`build_acknowledge` for one).
pub fn build_acknowledge_ranges(ranges: &[(u32, u32)]) -> Vec<u8> {
    build_ranges(ACK_ID, ranges)
}

fn build_ranges(id: u8, ranges: &[(u32, u32)]) -> Vec<u8> {
    let mut packet = vec![id];
    packet.extend_from_slice(&(ranges.len() as u16).to_be_bytes());
    for &(low, high) in ranges {
        if low == high {
            packet.push(1);
            push_u24_le(&mut packet, low);
        } else {
            packet.push(0);
            push_u24_le(&mut packet, low);
            push_u24_le(&mut packet, high);
        }
    }
    packet
}

fn push_ordering(packet: &mut Vec<u8>, ordering: Option<Ordering>) {
    if let Some(ordering) = ordering {
        if let Some(index) = ordering.sequencing_index {
            push_u24_le(packet, index);
        }
        push_u24_le(packet, ordering.index);
        packet.push(ordering.channel);
    }
}

fn read_sequence(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], 0])
}

fn push_u24_le(packet: &mut Vec<u8>, value: u32) {
    packet.push(value as u8);
    packet.push((value >> 8) as u8);
    packet.push((value >> 16) as u8);
}

fn read_socket_address(datagram: &[u8], cursor: &mut usize) -> Result<SocketAddr, ProtocolError> {
    match read_u8(datagram, cursor)? {
        4 => {
            let mut octets = [0; 4];
            octets.copy_from_slice(
                datagram
                    .get(*cursor..*cursor + 4)
                    .ok_or(ProtocolError::UnexpectedEnd)?,
            );
            for octet in octets.iter_mut() {
                *octet ^= 0xff;
            }
            *cursor += 4;
            let port = read_u16(datagram, cursor)?;
            Ok(SocketAddr::V4(SocketAddrV4::new(
                Ipv4Addr::from(octets),
                port,
            )))
        }
        version => Err(ProtocolError::UnknownOfflineMessage(version)),
    }
}

fn write_socket_address(packet: &mut Vec<u8>, address: SocketAddr) {
    let SocketAddr::V4(address_v4) = address else {
        unimplemented!("direct-IP IPv4 only");
    };
    let mut octets = address_v4.ip().octets();
    for octet in octets.iter_mut() {
        *octet ^= 0xff;
    }
    packet.push(4);
    packet.extend_from_slice(&octets);
    packet.extend_from_slice(&address_v4.port().to_be_bytes());
}

fn read_u8(datagram: &[u8], cursor: &mut usize) -> Result<u8, ProtocolError> {
    let value = *datagram.get(*cursor).ok_or(ProtocolError::UnexpectedEnd)?;
    *cursor += 1;
    Ok(value)
}

fn read_u16(datagram: &[u8], cursor: &mut usize) -> Result<u16, ProtocolError> {
    let bytes = datagram
        .get(*cursor..*cursor + 2)
        .ok_or(ProtocolError::UnexpectedEnd)?;
    *cursor += 2;
    Ok(u16::from_be_bytes(bytes.try_into().unwrap()))
}

fn read_u64(datagram: &[u8], cursor: &mut usize) -> Result<u64, ProtocolError> {
    let bytes = datagram
        .get(*cursor..*cursor + 8)
        .ok_or(ProtocolError::UnexpectedEnd)?;
    *cursor += 8;
    Ok(u64::from_be_bytes(bytes.try_into().unwrap()))
}

fn ensure_end(length: usize, cursor: usize) -> Result<(), ProtocolError> {
    if cursor == length {
        Ok(())
    } else {
        Err(ProtocolError::UnexpectedEnd)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latest_snapshot_order_survives_reordering_and_wraparound() {
        let order = |group, sequence| SnapshotOrder { group, sequence };
        let older = order(17, Some(9));
        let later = order(17, Some(10));
        let reliable = order(17, None);
        let next_group = order(18, Some(0));
        assert!(later.is_newer_than(older));
        assert!(!older.is_newer_than(later));
        assert!(!older.is_newer_than(older));
        assert!(reliable.is_newer_than(later));
        assert!(!later.is_newer_than(reliable));
        assert!(next_group.is_newer_than(reliable));
        assert!(!reliable.is_newer_than(next_group));
        assert!(order(0, None).is_newer_than(order(SEQUENCE_MASK, None)));
        assert!(order(17, Some(0)).is_newer_than(order(17, Some(SEQUENCE_MASK))));
    }

    const FRAME_10: &str = "0600ffff00fefefefefdfdfdfd12345678009000051d4278f40005d4";
    const FRAME_11: &str = "0700ffff00fefefefefdfdfdfd123456780480fffffe3f8505d407c0000529e566d5";
    const FRAME_12: &str = "0800ffff00fefefefefdfdfdfd12345678009000051d4278f40480fffffe629f05d400";
    const FRAME_14: &str = "c0000101000000";

    #[test]
    fn browser_ping_matches_stock_offline_pong() {
        let mut ping = hex("01000001a28ab1a61900ffff00fefefefefdfdfdfd123456780000000000000000");
        let OfflineMessage::UnconnectedPing { timestamp } = OfflineMessage::decode(&ping).unwrap()
            else { panic!("expected browser ping") };
        let config = ServerConfig { guid: 0x0ce0_001c_f278_94bc, ..Default::default() };
        assert_eq!(unconnected_pong(&config, timestamp).as_slice(),
            hex("1c000001a28ab1a6190ce0001cf27894bc00ffff00fefefefefdfdfdfd12345678"));
        assert!(OfflineMessage::decode(&ping[..32]).is_err());
        ping[10] ^= 1;
        assert!(OfflineMessage::decode(&ping).is_err());
    }

    #[test]
    fn decodes_captured_request2() {
        assert_eq!(
            OfflineMessage::decode(&hex(FRAME_11)).unwrap(),
            OfflineMessage::OpenConnectionRequest2 {
                server_address: "127.0.0.1:16261".parse().unwrap(),
                mtu_size: 1492,
                client_guid: 0x07c0_0005_29e5_66d5,
            }
        );
    }

    #[test]
    fn replies_match_capture() {
        let config = ServerConfig::default();
        assert_eq!(build_open_connection_reply_1(&config), hex(FRAME_10));
        assert_eq!(
            build_open_connection_reply_2(&config, "127.0.0.1:25247".parse().unwrap()),
            hex(FRAME_12)
        );
        assert_eq!(build_acknowledge(0), hex(FRAME_14));
    }

    #[test]
    fn decodes_sequence_little_endian() {
        // The decode path had the same byte-order bug as the encode path and was
        // not covered by any test, so the server acknowledged the wrong sequence.
        assert_eq!(read_sequence(&[0x03, 0x02, 0x01]), 0x010203);
        assert_eq!(read_sequence(&[0x01, 0x00, 0x00]), 1);
        assert_eq!(read_sequence(&[0xff, 0xff, 0xff]), 0xff_ffff);
        assert_eq!(read_sequence(&[0x00, 0x00, 0x00]), 0);
    }

    #[test]
    fn acknowledges_sequence_little_endian() {
        // Sequence 0 cannot distinguish byte orders; a real one must be
        // little-endian or the client never sees its own sequence acknowledged
        // and retransmits forever.
        // header (c0 00 01 01) then sequence & 0xFFFFFF, little-endian, 3 bytes
        assert_eq!(build_acknowledge(0x010203), hex("c0000101030201"));
        assert_eq!(build_acknowledge(1), hex("c0000101010000"));
        assert_eq!(build_acknowledge(0xff_ffff), hex("c0000101ffffff"));
    }

    #[test]
    fn iterates_multi_message_datagram() {
        // A reliable message, an unreliable ping and an ordered application
        // message share one datagram sequence header.
        let mut bytes = build_reliable(2, 1, None, &[0x13; 96]);
        bytes.extend_from_slice(&build_unreliable(2, &[0; 5])[4..]);
        bytes.extend_from_slice(&build_reliable_ordered(2, 2, 0, &[0x86, 0, 1])[4..]);
        for header in [DATAGRAM_ID, CONTINUOUS_DATAGRAM_ID, SERVER_DATAGRAM_ID] {
            bytes[0] = header;
            let packets = decode_connected_packets(&bytes).unwrap();
            assert_eq!(packets.len(), 3);
            assert_eq!(packets[0].payload[0], 0x13);
            assert_eq!(packets[1].payload.len(), 5);
            assert_eq!(packets[2].payload[0], 0x86);
            assert_eq!(packets[2].payload[1..3], [0, 1]);
        }
    }

    #[test]
    fn split_reassembly_round_trip() {
        let mut connection = Connection::new("127.0.0.1:1".parse().unwrap(), 0, 1492);
        let data = vec![7u8; 3_000];
        let parts: Vec<&[u8]> = data.chunks(FRAGMENT_SIZE).collect();
        let mut result = None;
        for (index, part) in parts.iter().enumerate() {
            result = connection.accept_fragment(3, parts.len() as u32, index as u32, part);
        }
        assert_eq!(result.unwrap(), data);
    }

    /// Regression test for the world-data stall. The reply to the second data
    /// request was sent with ordering index 8 while the client had only seen
    /// index 6, because an unordered split reply in between had consumed
    /// index 7. The client's ordered stream then held the reply back forever.
    #[test]
    fn unordered_messages_do_not_consume_ordering_indices() {
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        receiver
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut connection = Connection::new(receiver.local_addr().unwrap(), 0, 1492);

        let small = vec![1u8; 10];
        let large = vec![2u8; 3_000]; // three fragments
        connection.send_reliable_ordered(&sender, &small).unwrap(); // oi 0
        connection.send_reliable(&sender, &large).unwrap(); // no index
        connection.send_reliable_ordered(&sender, &small).unwrap(); // oi 1
        connection.send_reliable_ordered(&sender, &large).unwrap(); // oi 2 x3
        connection.send_reliable(&sender, &small).unwrap(); // no index
        connection.send_reliable_ordered(&sender, &small).unwrap(); // oi 3

        let mut seen = Vec::new();
        let mut buffer = [0u8; 2048];
        for _ in 0..10 {
            let length = receiver.recv(&mut buffer).unwrap();
            for packet in decode_connected_packets(&buffer[..length]).unwrap() {
                seen.push((packet.ordering_index, packet.split.is_some()));
            }
        }
        assert_eq!(
            seen,
            vec![
                (Some(0), false),
                (None, true),
                (None, true),
                (None, true),
                (Some(1), false),
                (Some(2), true),
                (Some(2), true),
                (Some(2), true),
                (None, false),
                (Some(3), false),
            ]
        );
    }

    #[test]
    fn reliability_flags_match_the_capture() {
        // Captured server datagrams: 0x40 (RELIABLE), 0x50 (RELIABLE + split),
        // 0x60 (RELIABLE_ORDERED) and 0x70 (RELIABLE_ORDERED + split).
        assert_eq!(build_reliable(0, 0, None, b"x")[4], 0x40);
        assert_eq!(build_reliable(0, 0, Some(0), b"x")[4], 0x60);
        let split = Some((0, 2, 0));
        assert_eq!(build_reliable_frame(0, 0, None, split, b"x")[4], 0x50);
        let ordering = Some(Ordering {
            index: 5,
            channel: 0,
            sequencing_index: None,
        });
        assert_eq!(build_reliable_frame(0, 0, ordering, split, b"x")[4], 0x70);
    }

    #[test]
    fn movement_order_and_sequence_are_independent_of_other_channels() {
        let (sender, receiver) = socket_pair();
        let mut connection = Connection::new(receiver.local_addr().unwrap(), 0, 1492);
        connection.send_reliable_ordered(&sender, b"a").unwrap();
        connection
            .send_unreliable_sequenced(&sender, 5, b"b")
            .unwrap();
        connection
            .send_unreliable_sequenced(&sender, 5, b"c")
            .unwrap();
        connection
            .send_reliable_ordered_on_channel(&sender, 5, b"d")
            .unwrap();
        connection
            .send_unreliable_sequenced(&sender, 5, b"e")
            .unwrap();
        connection.send_reliable_ordered(&sender, b"f").unwrap();
        assert_eq!(connection.in_flight(), 3);
        assert_eq!(connection.stats().unreliable_sent, 3);

        // Global datagram/reliable indices, then independent order and
        // sequence indices. The reliable movement resets sequence index 0.
        let expected = [
            [0x84, 0, 0, 0, 0x60, 0, 8, 0, 0, 0, 0, 0, 0, 0, b'a'],
            [0x84, 1, 0, 0, 0x20, 0, 8, 0, 0, 0, 0, 0, 0, 5, b'b'],
            [0x84, 2, 0, 0, 0x20, 0, 8, 1, 0, 0, 0, 0, 0, 5, b'c'],
            [0x84, 3, 0, 0, 0x60, 0, 8, 1, 0, 0, 0, 0, 0, 5, b'd'],
            [0x84, 4, 0, 0, 0x20, 0, 8, 0, 0, 0, 1, 0, 0, 5, b'e'],
            [0x84, 5, 0, 0, 0x60, 0, 8, 2, 0, 0, 1, 0, 0, 0, b'f'],
        ];
        let mut buffer = [0u8; 64];
        for frame in expected {
            let length = receiver.recv(&mut buffer).unwrap();
            assert_eq!(buffer[..length], frame);
        }
        let packets = decode_connected_packets(&expected[2]).unwrap();
        assert_eq!(packets.len(), 1);
        let update = &packets[0];
        assert!(!update.reliable);
        assert_eq!(update.sequencing_index, Some(1));
        assert_eq!(update.ordering_index, Some(0));
        assert_eq!(update.ordering_channel, Some(5));
        assert_eq!(update.payload, b"c");
    }

    #[test]
    fn a_split_sequenced_message_repeats_the_same_channel_and_indices() {
        let (sender, receiver) = socket_pair();
        let mut connection = Connection::new(receiver.local_addr().unwrap(), 0, 1492);
        let message = vec![7; FRAGMENT_SIZE + 1];
        connection
            .send_unreliable_sequenced(&sender, 5, &message)
            .unwrap();
        let mut buffer = [0; 2_048];
        for (index, bytes) in message.chunks(FRAGMENT_SIZE).enumerate() {
            let length = receiver.recv(&mut buffer).unwrap();
            assert_eq!(buffer[4], 0x90, "reliable sequenced + split");
            let packets = decode_connected_packets(&buffer[..length]).unwrap();
            let fragment = &packets[0];
            assert!(fragment.reliable);
            assert_eq!(fragment.reliable_index, index as u32);
            assert_eq!(fragment.sequencing_index, Some(0));
            assert_eq!(fragment.ordering_index, Some(0));
            assert_eq!(fragment.ordering_channel, Some(5));
            assert_eq!(fragment.split, Some((0, 2, index as u32)));
            assert_eq!(fragment.payload, bytes);
        }
    }

    #[test]
    fn an_unreliable_frame_has_reliability_zero_and_no_index_of_any_kind() {
        let frame = build_unreliable(0x010203, b"hello");
        // Datagram header and its sequence, then the frame.
        assert_eq!(frame[0], DATAGRAM_ID);
        assert_eq!(read_sequence(&frame[1..4]), 0x010203);
        assert_eq!(frame[4] >> 5, 0, "reliability 0");
        assert_eq!(frame[4], 0x00);
        // Flags, a 16-bit length in bits, then the payload: no 3-byte reliable index
        // and no ordering index and channel between them.
        assert_eq!(frame.len(), 4 + 1 + 2 + 5);
        assert_eq!(&frame[5..7], (5u16 * 8).to_be_bytes());
        assert_eq!(&frame[7..], b"hello");
        // Contrast with `RELIABLE`: three bytes longer, one flag byte different.
        assert_eq!(build_reliable(0, 0, None, b"hello").len(), frame.len() + 3);
        assert_eq!(
            build_reliable(0, 0, Some(0), b"hello").len(),
            frame.len() + 7
        );
        // The decoder reads it back as an unreliable message.
        let packets = decode_connected_packets(&frame).unwrap();
        assert_eq!(packets.len(), 1);
        assert!(!packets[0].reliable);
        assert_eq!(packets[0].ordering_index, None);
        assert_eq!(packets[0].payload, b"hello");
    }

    #[test]
    fn an_unreliable_send_is_sent_once_takes_a_sequence_and_is_never_resent() {
        let (sender, receiver) = socket_pair();
        let mut connection = Connection::new(receiver.local_addr().unwrap(), 0, 1492);
        connection.send_reliable(&sender, b"first").unwrap();
        connection.send_unreliable(&sender, b"gone").unwrap();
        connection.send_reliable(&sender, b"third").unwrap();
        let mut buffer = [0u8; 2048];
        let mut seen = Vec::new();
        for _ in 0..3 {
            let length = receiver.recv(&mut buffer).unwrap();
            let packets = decode_connected_packets(&buffer[..length]).unwrap();
            seen.push((
                read_sequence(&buffer[1..4]),
                packets[0].reliable,
                packets[0].reliable_index,
            ));
        }
        // Datagram sequences 0, 1, 2; the unreliable one is not reliable, and it did
        // **not** consume a reliable index: the third message is reliable index 1.
        assert_eq!(seen, vec![(0, true, 0), (1, false, 0), (2, true, 1)]);
        // It is not in flight: a NAK or a timeout for its datagram resends nothing.
        assert_eq!(connection.in_flight(), 2);
        connection
            .handle_control(&sender, &build_nak(&[(1, 1)]), Instant::now())
            .unwrap();
        assert_eq!(connection.stats().nak_resends, 0);
        assert_eq!(connection.queued(), 0);
        assert!(receiver.recv(&mut buffer).is_err(), "nothing was resent");
        assert_eq!(connection.stats().unreliable_sent, 1);
        // Acknowledging it does not matter either.
        connection
            .handle_control(&sender, &build_acknowledge(1), Instant::now())
            .unwrap();
        assert_eq!(connection.in_flight(), 2);
    }

    #[test]
    fn an_unreliable_message_too_big_for_one_frame_goes_out_reliably() {
        let (sender, receiver) = socket_pair();
        let mut connection = Connection::new(receiver.local_addr().unwrap(), 0, 1492);
        connection
            .send_unreliable(&sender, &vec![7u8; FRAGMENT_SIZE + 1])
            .unwrap();
        assert_eq!(connection.stats().unreliable_sent, 0);
        assert!(connection.in_flight() >= 2, "split into reliable fragments");
    }

    #[test]
    fn accepted_matches_capture_exactly() {
        let built = build_connection_request_accepted(
            "127.0.0.1:25247".parse().unwrap(),
            0,
            22_225_026i64.to_be_bytes(),
            22_225_026,
        );
        let expected = hex(FRAME_15);
        let wrapped = build_reliable_ordered(0, 0, 0, &built);
        assert_eq!(wrapped.len(), expected.len());
        assert_eq!(wrapped[1..9], expected[1..9]);
        assert_eq!(wrapped[14..25], expected[14..25]);
        assert_eq!(
            &wrapped[wrapped.len() - 16..],
            &expected[expected.len() - 16..]
        );
    }

    const FRAME_15: &str = "8400000060030000000000000000100480fffffe629f0000043f57c7fe3f850453eebffe3f85043f57b7fe3f85043f5776fe3f85045601ac943f85043f57ff143f8504f563f2bd3f8504e52eb70d3f8504ffffffff000004ffffffff000000000000015320820000000001532082";

    // ---- reliability layer -------------------------------------------------

    fn socket_pair() -> (UdpSocket, UdpSocket) {
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        receiver
            .set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        (sender, receiver)
    }

    /// `(datagram sequence, reliable index)` of the single message in a datagram.
    fn read_one(receiver: &UdpSocket) -> Option<(u32, u32)> {
        let mut buffer = [0u8; 2048];
        let length = receiver.recv(&mut buffer).ok()?;
        let packets = decode_connected_packets(&buffer[..length])?;
        Some((read_sequence(&buffer[1..4]), packets[0].reliable_index))
    }

    #[test]
    fn ordered_bundle_retries_all_frames_and_a_late_ack_retires_the_copy() {
        let (sender, receiver) = socket_pair();
        let mut c = Connection::new(receiver.local_addr().unwrap(), 0, 1492);
        for n in 0..12 {
            c.queue_ordered(5, &[n; 50], 2).unwrap();
        }
        c.flush(&sender, Instant::now()).unwrap();
        assert_eq!(c.in_flight(), 1);
        for seq in 0..2 {
            if seq == 1 {
                c.handle_control(&sender, &build_nak(&[(0, 0)]), Instant::now()).unwrap();
            }
            let mut buf = [0; 1500];
            let size = receiver.recv(&mut buf).unwrap();
            assert_eq!(read_sequence(&buf[1..4]), seq);
            let frames = decode_connected_packets(&buf[..size]).unwrap();
            assert_eq!(frames.len(), 12);
            for (i, f) in frames.iter().enumerate() {
                assert_eq!(f.reliable_index, i as u32);
                assert_eq!(f.ordering_channel, Some(5));
                assert_eq!(f.ordering_index, Some(i as u32));
                assert_eq!(f.payload, [i as u8; 50]);
            }
        }
        c.handle_control(&sender, &build_acknowledge(0), Instant::now()).unwrap();
        assert_eq!(c.in_flight(), 0);
        assert_eq!(c.stats().acked, 1);
    }

    #[test]
    fn queued_ack_can_arrive_before_expiry_but_backlog_cannot_hide_real_loss() {
        let (sender, receiver) = socket_pair();
        let mut c = Connection::new(receiver.local_addr().unwrap(), 0, 1492);
        let start = Instant::now();
        c.send_reliable(&sender, &[1]).unwrap();
        let first = c.in_flight[&0].last_sent;
        c.tick_through(&sender, first + INITIAL_RTO, start).unwrap();
        assert_eq!(c.stats().timeout_resends, 0);
        c.handle_control(&sender, &build_acknowledge(0), first + INITIAL_RTO).unwrap();
        assert_eq!(c.in_flight(), 0);
        c.send_reliable(&sender, &[2]).unwrap();
        let now = first + MAX_RTO + INITIAL_RTO + Duration::from_secs(1);
        c.tick_through(&sender, now, start).unwrap();
        assert_eq!(c.stats().timeout_resends, 1);
        assert_eq!(c.in_flight.values().next().unwrap().last_sent, now);
        c.tick(&sender, now).unwrap();
        assert_eq!(c.stats().timeout_resends, 1);
    }

    #[test]
    fn timeout_keeps_original_bundle_and_new_messages_separate() {
        let (sender, receiver) = socket_pair();
        let mut c = Connection::new(receiver.local_addr().unwrap(), 0, 1492);
        let start = Instant::now();
        for n in 0..3 {
            c.queue_ordered(5, &[n; 10], 2).unwrap();
        }
        c.flush(&sender, start).unwrap();
        let mut buf = [0; 1500];
        let size = receiver.recv(&mut buf).unwrap();
        let body = buf[4..size].to_vec();
        c.queue_ordered(5, &[3; 10], 2).unwrap();
        c.tick(&sender, start + Duration::from_secs(3)).unwrap();
        let size = receiver.recv(&mut buf).unwrap();
        assert_eq!(&buf[4..size], body);
        assert_eq!(read_one(&receiver), Some((2, 3)));
        assert_eq!(c.stats().payload_bytes_resent, 30);
        assert_eq!(c.in_flight(), 2);
    }

    #[test]
    fn reduced_mtu_splits_every_delivery_mode_and_preserves_bytes() {
        for mtu in [576u16, 1200, 1400] {
            for mode in 0..4 {
                let (sender, receiver) = socket_pair();
                let mut c = Connection::new(receiver.local_addr().unwrap(), 1, mtu);
                let message: Vec<u8> = (0..1432).map(|i| i as u8).collect();
                match mode {
                    0 => c.send_reliable(&sender, &message),
                    1 => c.send_reliable_ordered(&sender, &message),
                    2 => c.send_unreliable(&sender, &message),
                    _ => c.send_unreliable_sequenced(&sender, 5, &message),
                }.unwrap();
                let parts = message.len().div_ceil(usize::from(mtu) - 60);
                let mut joined = Vec::new();
                for i in 0..parts {
                    let mut buf = [0; 1500];
                    let len = receiver.recv(&mut buf).unwrap();
                    assert!(len + 28 <= usize::from(mtu));
                    let packets = decode_connected_packets(&buf[..len]).unwrap();
                    assert_eq!(packets.len(), 1);
                    let frame = &packets[0];
                    assert!(frame.reliable);
                    assert_eq!(frame.split, Some((0, parts as u32, i as u32)));
                    joined.extend_from_slice(&frame.payload);
                }
                assert_eq!(joined, message);
                assert!(c.queue_ordered(0, &message, 1).is_err());
                c.queue_ordered(0, &[0; 515], 1).unwrap();
            }
        }
    }

    #[test]
    fn ordered_bundle_obeys_mtu_and_channel_boundaries() {
        let (sender, receiver) = socket_pair();
        let mut c = Connection::new(receiver.local_addr().unwrap(), 0, 576);
        assert!(c.queue_ordered(5, &[0; FRAGMENT_SIZE + 1], 1).is_err());
        for (channel, priority) in [(5, 1), (5, 1), (5, 1), (5, 2), (6, 2)] {
            c.queue_ordered(channel, &[1; 200], priority).unwrap();
        }
        c.flush(&sender, Instant::now()).unwrap();
        for count in [2, 1, 1, 1] {
            let mut buf = [0; 1500];
            let size = receiver.recv(&mut buf).unwrap();
            assert!(size + 48 <= 576);
            assert_eq!(decode_connected_packets(&buf[..size]).unwrap().len(), count);
        }
    }

    #[test]
    fn nak_resends_the_named_datagram_under_a_new_sequence() {
        let (sender, receiver) = socket_pair();
        let mut connection = Connection::new(receiver.local_addr().unwrap(), 0, 1492);
        for _ in 0..3 {
            connection.send_reliable(&sender, b"payload").unwrap();
        }
        let sent: Vec<_> = (0..3).map(|_| read_one(&receiver).unwrap()).collect();
        assert_eq!(sent, vec![(0, 0), (1, 1), (2, 2)]);

        // The client saw 0 and 2 but not 1.
        let now = Instant::now();
        assert!(connection
            .handle_control(&sender, &build_nak(&[(1, 1)]), now)
            .unwrap());
        // Same reliable index (the client dedupes on it), new datagram sequence.
        assert_eq!(read_one(&receiver), Some((3, 1)));
        assert_eq!(connection.stats().nak_resends, 1);

        // A second NAK for the old sequence has nothing left to resend.
        connection
            .handle_control(&sender, &build_nak(&[(1, 1)]), now)
            .unwrap();
        assert_eq!(read_one(&receiver), None);
        assert_eq!(connection.stats().nak_resends, 1);
    }

    #[test]
    fn nak_range_resends_every_datagram_in_it() {
        let (sender, receiver) = socket_pair();
        let mut connection = Connection::new(receiver.local_addr().unwrap(), 0, 1492);
        for _ in 0..6 {
            connection.send_reliable(&sender, b"payload").unwrap();
        }
        for _ in 0..6 {
            read_one(&receiver).unwrap();
        }
        connection
            .handle_control(&sender, &build_nak(&[(1, 3), (5, 5)]), Instant::now())
            .unwrap();
        let resent: Vec<u32> = (0..4).map(|_| read_one(&receiver).unwrap().1).collect();
        assert_eq!(resent, vec![1, 2, 3, 5]);
        assert_eq!(read_one(&receiver), None);
    }

    #[test]
    fn one_reduction_per_flight_then_clean_ack_growth() {
        let start = Instant::now();
        let mut c = Connection::new("127.0.0.1:1234".parse().unwrap(), 1, 1492);
        c.rtt.sample(Duration::from_millis(60));
        for _ in 0..200 {
            c.note_congestion(start);
            c.note_delivery(start);
        }
        assert_eq!(c.send_window(), 64);
        let later = start + Duration::from_millis(61);
        for _ in 0..64 {
            c.note_delivery(later);
        }
        assert_eq!(c.send_window(), 65);
        for i in 1..=8 {
            c.note_congestion(later + Duration::from_secs(i));
        }
        assert_eq!(c.send_window(), 16);
        for _ in 0..20_000 {
            c.note_delivery(later + Duration::from_secs(10));
        }
        assert_eq!(c.send_window(), SEND_WINDOW);
    }

    #[test]
    fn ack_range_frees_the_window_and_releases_queued_frames() {
        let (sender, receiver) = socket_pair();
        let mut connection = Connection::new(receiver.local_addr().unwrap(), 0, 1492);
        let total = SEND_WINDOW + 40;
        for _ in 0..total {
            connection.send_reliable(&sender, b"payload").unwrap();
        }
        assert_eq!(connection.in_flight(), SEND_WINDOW);
        assert_eq!(connection.queued(), 40);

        let ack = build_acknowledge_ranges(&[(0, 59)]);
        assert!(connection
            .handle_control(&sender, &ack, Instant::now())
            .unwrap());
        assert_eq!(connection.stats().acked, 60);
        // 60 slots opened, 40 frames were waiting.
        assert_eq!(connection.queued(), 0);
        assert_eq!(connection.in_flight(), SEND_WINDOW - 60 + 40);
    }

    #[test]
    fn urgent_ordered_messages_keep_their_own_predecessors_ahead_of_them() {
        let (sender, receiver) = socket_pair();
        let mut connection = Connection::new(receiver.local_addr().unwrap(), 0, 1492);
        connection.window = 1;
        connection.send_reliable(&sender, b"in flight").unwrap();
        connection.send_ordered_with_priority(&sender, 1, b"slow first", 2).unwrap();
        connection.send_reliable_with_priority(&sender, b"bulk", 3).unwrap();
        connection.send_ordered_with_priority(&sender, 1, b"fast second", 0).unwrap();
        connection.send_ordered_with_priority(&sender, 4, b"map", 0).unwrap();
        assert_eq!(read_one(&receiver), Some((0, 0)));
        for (acked, expected) in [(0, 1), (1, 3), (2, 4), (3, 2)] {
            connection.handle_control(
                &sender, &build_acknowledge_ranges(&[(acked, acked)]), Instant::now(),
            ).unwrap();
            assert_eq!(read_one(&receiver), Some((acked + 1, expected)));
        }
    }

    #[test]
    fn urgent_service_frames_overtake_bulk_traffic_and_keep_peer_order() {
        let (sender, receiver) = socket_pair();
        let mut connection = Connection::new(receiver.local_addr().unwrap(), 0, 1492);
        connection.window = 1;
        connection.send_reliable(&sender, b"in flight").unwrap();
        connection
            .send_reliable_with_priority(&sender, b"bulk", 2)
            .unwrap();
        connection
            .send_reliable_with_priority(&sender, b"urgent one", 0)
            .unwrap();
        connection
            .send_reliable_with_priority(&sender, b"urgent two", 0)
            .unwrap();
        assert_eq!(read_one(&receiver), Some((0, 0)));
        for (acked, next) in [(0, 2), (1, 3), (2, 1)] {
            connection
                .handle_control(
                    &sender,
                    &build_acknowledge_ranges(&[(acked, acked)]),
                    Instant::now(),
                )
                .unwrap();
            assert_eq!(read_one(&receiver), Some((acked + 1, next)));
        }
    }

    #[test]
    fn late_ack_of_original_datagram_retires_its_retransmitted_frame() {
        let (sender, receiver) = socket_pair();
        let mut connection = Connection::new(receiver.local_addr().unwrap(), 0, 1492);
        connection.send_reliable(&sender, b"payload").unwrap();
        assert_eq!(read_one(&receiver), Some((0, 0)));
        let now = Instant::now() + INITIAL_RTO + Duration::from_millis(100);
        connection.tick(&sender, now).unwrap();
        assert_eq!(read_one(&receiver), Some((1, 0)));
        connection
            .handle_control(&sender, &build_acknowledge(0), now)
            .unwrap();
        assert_eq!(connection.in_flight(), 0);
        assert_eq!(connection.queued(), 0);
        assert!(connection.retransmitted.is_empty());
        assert_eq!(connection.stats().acked, 1);
        connection
            .handle_control(&sender, &build_acknowledge(1), now)
            .unwrap();
        assert_eq!(connection.stats().acked, 1);
        connection
            .tick(&sender, now + Duration::from_secs(60))
            .unwrap();
        assert_eq!(read_one(&receiver), None);
        assert!(!connection.is_dead());
    }

    #[test]
    fn unacknowledged_datagrams_are_resent_on_a_backed_off_timer() {
        let (sender, receiver) = socket_pair();
        let mut connection = Connection::new(receiver.local_addr().unwrap(), 0, 1492);
        connection.send_reliable(&sender, b"payload").unwrap();
        assert_eq!(read_one(&receiver), Some((0, 0)));
        let start = Instant::now();
        let deadline = connection.next_deadline().unwrap();
        assert!(deadline >= start + INITIAL_RTO - Duration::from_millis(50));

        // Too early: nothing happens.
        connection
            .tick(&sender, start + Duration::from_millis(100))
            .unwrap();
        assert_eq!(read_one(&receiver), None);

        // Past the first timeout: resent under a new sequence, same reliable index.
        let first = start + INITIAL_RTO + Duration::from_millis(100);
        connection.tick(&sender, first).unwrap();
        assert_eq!(read_one(&receiver), Some((1, 0)));
        assert_eq!(connection.stats().timeout_resends, 1);

        // The second wait is twice as long.
        connection
            .tick(&sender, first + INITIAL_RTO + Duration::from_millis(100))
            .unwrap();
        assert_eq!(read_one(&receiver), None);
        connection
            .tick(
                &sender,
                first + INITIAL_RTO * 2 + Duration::from_millis(100),
            )
            .unwrap();
        assert_eq!(read_one(&receiver), Some((2, 0)));
        assert_eq!(connection.stats().timeout_resends, 2);
    }

    #[test]
    fn a_peer_that_never_answers_is_eventually_declared_dead() {
        let (sender, receiver) = socket_pair();
        let mut connection = Connection::new(receiver.local_addr().unwrap(), 0, 1492);
        connection.send_reliable(&sender, b"payload").unwrap();
        let mut now = Instant::now();
        for _ in 0..=MAX_RETRIES + 1 {
            now += MAX_RTO + Duration::from_secs(1);
            connection.tick(&sender, now).unwrap();
        }
        assert!(connection.is_dead());
        assert_eq!(connection.in_flight(), 0);
    }

    #[test]
    fn duplicate_reliable_indices_are_dropped() {
        let mut connection = Connection::new("127.0.0.1:1".parse().unwrap(), 0, 1492);
        assert!(connection.accept_reliable(0));
        assert!(!connection.accept_reliable(0));
        // Out of order: 2 arrives before 1, and both are fresh once.
        assert!(connection.accept_reliable(2));
        assert!(connection.accept_reliable(1));
        assert!(!connection.accept_reliable(1));
        assert!(!connection.accept_reliable(2));
        assert!(connection.accept_reliable(3));
        assert_eq!(connection.stats().duplicates_dropped, 3);
    }

    #[test]
    fn received_window_survives_the_24_bit_wrap() {
        let mut window = ReceivedWindow {
            base: 0xff_fffe,
            ahead: BTreeSet::new(),
        };
        assert!(window.accept(0xff_fffe));
        assert!(window.accept(0xff_ffff));
        assert!(window.accept(0));
        assert!(!window.accept(0xff_ffff));
        assert!(!window.accept(0));
        assert!(window.accept(1));
    }

    #[test]
    fn ack_and_nak_ranges_round_trip() {
        let ranges = [(1, 1), (5, 900), (0xff_ffff, 0xff_ffff)];
        assert_eq!(
            parse_ranges(&build_acknowledge_ranges(&ranges)[1..]).unwrap(),
            ranges
        );
        // The captured range ACK: one range, not a singleton, 1..=3.
        assert_eq!(
            build_acknowledge_ranges(&[(1, 3)]),
            hex("c0000100010000030000")
        );
        assert_eq!(build_acknowledge_ranges(&[(1, 1)]), build_acknowledge(1));
        assert_eq!(build_nak(&[(7, 7)])[0], 0xa0);
    }

    /// Tiny deterministic generator so a failing loss pattern can be replayed.
    struct Xorshift(u64);

    impl Xorshift {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn chance(&mut self, percent: u64) -> bool {
            self.next() % 100 < percent
        }
    }

    /// Delivery through a path that drops datagrams in both directions.
    ///
    /// A relay thread sits between the server's `Connection` and a minimal
    /// RakNet receiver (ACKs every datagram, NAKs sequence gaps, drops duplicate
    /// reliable indices). Both directions lose datagrams, so data, ACKs and
    /// NAKs are all lost; every message must still arrive exactly once.
    fn delivery_over_lossy_path(
        to_client_loss: u64,
        to_server_loss: u64,
        seed: u64,
    ) -> TransportStats {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::mpsc;
        use std::sync::Arc;

        const MESSAGES: u32 = 1_200;
        let relay = UdpSocket::bind("127.0.0.1:0").unwrap();
        let relay_addr = relay.local_addr().unwrap();
        relay
            .set_read_timeout(Some(Duration::from_millis(5)))
            .unwrap();
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        server
            .set_read_timeout(Some(Duration::from_millis(5)))
            .unwrap();
        let server_addr = server.local_addr().unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client
            .set_read_timeout(Some(Duration::from_millis(5)))
            .unwrap();
        let client_addr = client.local_addr().unwrap();
        // Keep local scheduler stalls from adding unrequested loss to
        // either relay direction. A single flight can exceed 64 KiB.
        for socket in [&client, &relay, &server] {
            socket2::SockRef::from(socket)
                .set_recv_buffer_size(4 * SEND_WINDOW * 1492)
                .unwrap();
        }
        let stop = Arc::new(AtomicBool::new(false));

        // Relay: server -> client and client -> server, each with its own loss.
        let relay_stop = stop.clone();
        let relay_thread = std::thread::spawn(move || {
            let mut rng = Xorshift(seed | 1);
            let mut buffer = [0u8; 2048];
            while !relay_stop.load(Ordering::Relaxed) {
                let Ok((length, source)) = relay.recv_from(&mut buffer) else {
                    continue;
                };
                let (target, loss) = if source == client_addr {
                    (server_addr, to_server_loss)
                } else {
                    (client_addr, to_client_loss)
                };
                if !rng.chance(loss) {
                    relay.send_to(&buffer[..length], target).unwrap();
                }
            }
        });

        // Receiver: ACK everything, NAK gaps, collect each message once.
        let (done_tx, done_rx) = mpsc::channel();
        let client_stop = stop.clone();
        let client_thread = std::thread::spawn(move || {
            let mut receiver = Connection::new(relay_addr, 0, 1492);
            let mut next_ordered = 0u32;
            let mut expected = 0u32;
            let mut seen = BTreeSet::new();
            let mut buffer = [0u8; 2048];
            while !client_stop.load(Ordering::Relaxed) {
                let Ok(length) = client.recv(&mut buffer) else {
                    continue;
                };
                let datagram = &buffer[..length];
                let Some(packets) = decode_connected_packets(datagram) else {
                    continue;
                };
                let sequence = read_sequence(&datagram[1..4]);
                client
                    .send_to(&build_acknowledge(sequence), relay_addr)
                    .unwrap();
                if sequence.wrapping_sub(expected) & SEQUENCE_MASK < SEQUENCE_HALF
                    && sequence > expected
                {
                    client
                        .send_to(&build_nak(&[(expected, sequence - 1)]), relay_addr)
                        .unwrap();
                }
                if sequence >= expected {
                    expected = sequence + 1;
                }
                for mut packet in packets {
                    if !receiver.accept_reliable(packet.reliable_index) {
                        continue;
                    }
                    if let Some((id, count, index)) = packet.split.take() {
                        let Some(message) = receiver.accept_fragment(id, count, index, &packet.payload) else {
                            continue;
                        };
                        packet.payload = message;
                    }
                    let mut ready = Vec::new();
                    receiver.deliver_complete(packet, &mut ready);
                    for delivered in ready {
                        let message = delivered.payload;
                        let id = u32::from_be_bytes(message[..4].try_into().unwrap());
                        if id % 3 == 0 {
                            assert_eq!(id, next_ordered);
                            next_ordered += 3;
                        }
                        assert!(message[4..].iter().all(|byte| *byte == id as u8));
                        assert!(seen.insert(id), "message {id} delivered twice");
                    }
                }
                if seen.len() == MESSAGES as usize {
                    done_tx.send(seen.len()).unwrap();
                    return;
                }
            }
        });

        // Sender: the real Connection, driven the way the server loop drives it.
        let mut connection = Connection::new(relay_addr, 0, 1492);
        for id in 0..MESSAGES {
            // Mostly small, some multi-fragment, mixed ordered and unordered.
            let size = if id % 10 == 0 {
                4_000
            } else {
                100 + (id as usize % 7) * 50
            };
            let mut message = id.to_be_bytes().to_vec();
            message.resize(size, id as u8);
            if id % 3 == 0 {
                connection.send_reliable_ordered(&server, &message).unwrap();
            } else {
                connection.send_reliable(&server, &message).unwrap();
            }
        }
        let started = Instant::now();
        let mut buffer = [0u8; 2048];
        let delivered = loop {
            if let Ok(length) = server.recv(&mut buffer) {
                connection
                    .handle_control(&server, &buffer[..length], Instant::now())
                    .unwrap();
            }
            connection.tick(&server, Instant::now()).unwrap();
            if let Ok(count) = done_rx.try_recv() {
                break count;
            }
            assert!(
                started.elapsed() < Duration::from_secs(60),
                "stalled: {:?}, in flight {}, queued {}",
                connection.stats(),
                connection.in_flight(),
                connection.queued()
            );
        };
        eprintln!(
            "loss {to_client_loss}%/{to_server_loss}%: {:?}",
            connection.stats()
        );
        stop.store(true, Ordering::Relaxed);
        client_thread.join().unwrap();
        relay_thread.join().unwrap();
        assert_eq!(delivered, MESSAGES as usize);
        connection.stats()
    }

    #[test]
    fn every_message_arrives_exactly_once_over_a_lossless_path() {
        let stats = delivery_over_lossy_path(0, 0, 1);
        assert_eq!(stats.nak_resends, 0);
    }

    #[test]
    fn every_message_arrives_exactly_once_over_a_lossy_path() {
        // 15% of datagrams lost towards the client, 10% of ACKs/NAKs lost back.
        let stats = delivery_over_lossy_path(15, 10, 0x9e37_79b9_7f4a_7c15);
        assert!(
            stats.nak_resends + stats.timeout_resends > 0,
            "nothing was resent, so the loss was not exercised: {stats:?}"
        );
    }

    #[test]
    fn heavy_loss_still_delivers_everything() {
        let stats = delivery_over_lossy_path(40, 30, 7);
        assert!(stats.timeout_resends > 0, "{stats:?}");
    }

    fn hex(value: &str) -> Vec<u8> {
        (0..value.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&value[index..index + 2], 16).unwrap())
            .collect()
    }
}
