//! The socket reader can acknowledge receipt while gameplay waits on
//! durable storage. Only the gameplay thread admits and applies messages.
use super::{ack_batch::Acks, receive_batch, receive_first, Session, RECEIVE_BATCH, TICK};
use nec_raknet::ConnectedPacket;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub(super) struct Receipt {
    pub guid: u64,
    pub bytes: u64,
    pub packets: Vec<ConnectedPacket>,
}

pub(super) struct Datagram {
    pub peer: SocketAddr,
    pub datagram: Vec<u8>,
    pub arrival: Instant,
    /// End of decoding and ACK work, before the bounded channel send.
    pub ready_at: Option<Instant>,
    pub receipt: Option<Receipt>,
}

type Peers = Mutex<HashMap<SocketAddr, u64>>;
type Batch = Vec<Datagram>;

// The reader still ACKs in small batches. When the main loop is behind,
// amortize per-session timer and world scans over already queued input.
// Never wait for more packets to fill a batch.
const MAX_DISPATCH: usize = 4 * RECEIVE_BATCH;
const RECEIVE_BYTES: usize = 2 << 20;

pub(super) struct Ingress {
    wake: std::sync::Weak<mpsc::SyncSender<io::Result<Batch>>>,
    peers: Arc<Peers>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    input: Option<mpsc::Receiver<io::Result<Batch>>>,
    pending: VecDeque<Datagram>,
}

pub(super) fn sequence(bytes: &[u8]) -> u32 {
    // Called only after decoding the connected datagram header.
    u32::from_le_bytes([bytes[1], bytes[2], bytes[3], 0])
}

impl Ingress {
    pub fn start(socket: &UdpSocket) -> io::Result<Self> {
        let socket = socket.try_clone()?;
        let udp = socket2::SockRef::from(&socket);
        if udp.recv_buffer_size().is_ok_and(|bytes| bytes < RECEIVE_BYTES) {
            if let Err(error) = udp.set_recv_buffer_size(RECEIVE_BYTES) {
                eprintln!("raknet: could not increase receive buffer: {error}");
            }
        }
        socket.set_read_timeout(Some(TICK))?;
        let peers = Arc::new(Peers::default());
        let stop = Arc::new(AtomicBool::new(false));
        // The reader owns at most one more bounded batch while the FIFO
        // is full. It must hand it off before reading or ACKing more.
        let (output, input) = mpsc::sync_channel(32);
        let output = Arc::new(output);
        let wake = Arc::downgrade(&output);
        let roster = peers.clone();
        let stopping = stop.clone();
        let worker = thread::Builder::new()
            .name("necrod-udp".into())
            .spawn(move || {
                let mut buffer = [0; 1500];
                let mut acks = Acks::default();
                while !stopping.load(Ordering::Acquire) {
                    match read(&socket, &mut buffer, &roster, &mut acks) {
                        Ok(batch) if batch.is_empty() => continue,
                        Ok(batch) => {
                            if output.send(Ok(batch)).is_err() {
                                break;
                            }
                        }
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                        Err(error) => {
                            let _ = output.send(Err(error));
                            break;
                        }
                    }
                }
            })?;
        Ok(Self {
            wake,
            peers,
            stop,
            worker: Some(worker),
            input: Some(input),
            pending: VecDeque::new(),
        })
    }

    /// A completed write need not wait for another datagram or the
    /// kernel timer. A full input queue already wakes the game loop.
    pub fn commit_wakeup(&self) -> Arc<dyn Fn() + Send + Sync> {
        let wake = self.wake.clone();
        Arc::new(move || {
            if let Some(output) = wake.upgrade() {
                let _ = output.try_send(Ok(Vec::new()));
            }
        })
    }

    pub fn refresh(&self, sessions: &HashMap<SocketAddr, Session>) {
        let mut peers = self.peers.lock().unwrap();
        peers.retain(|peer, _| sessions.get(peer).is_some_and(|s| s.joined));
        for (&peer, session) in sessions {
            if session.joined {
                peers.insert(peer, session.connection.guid);
            }
        }
    }

    pub fn next(&mut self, timeout: Duration) -> io::Result<Batch> {
        let input = self.input.as_ref().unwrap();
        if self.pending.is_empty() {
            match input.recv_timeout(timeout) {
                Ok(batch) => self.pending.extend(batch?),
                Err(mpsc::RecvTimeoutError::Timeout) => return Ok(Vec::new()),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::other("UDP reader stopped"));
                }
            }
        }
        while self.pending.len() < MAX_DISPATCH {
            let Ok(batch) = input.try_recv() else { break };
            self.pending.extend(batch?);
        }
        let n = self.pending.len().min(MAX_DISPATCH);
        Ok(self.pending.drain(..n).collect())
    }
}

impl Drop for Ingress {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Release a reader blocked on a full queue before joining. The
        // shutdown drain takes sole ownership of reads after this point.
        self.input.take();
        if self.worker.take().unwrap().join().is_err() {
            eprintln!("UDP reader stopped unexpectedly");
        }
    }
}

fn read(
    socket: &UdpSocket,
    buffer: &mut [u8; 1500],
    peers: &Peers,
    acks: &mut Acks,
) -> io::Result<Batch> {
    let first = receive_first(socket, buffer, TICK)?;
    let raw = receive_batch(socket, buffer, first)?;
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let mut batch = Vec::with_capacity(raw.len());
    for (peer, datagram, arrival) in raw {
        let guid = peers.lock().unwrap().get(&peer).copied();
        let receipt = guid.and_then(|guid| {
            let packets = nec_raknet::decode_connected_packets(&datagram)?;
            if packets.is_empty() {
                return None;
            }
            acks.record(peer, sequence(&datagram));
            Some(Receipt {
                guid,
                packets,
                bytes: 0,
            })
        });
        batch.push(Datagram {
            peer,
            datagram,
            arrival,
            ready_at: None,
            receipt,
        });
    }
    acks.flush(socket, |peer, bytes| {
        // Count a combined ACK exactly once, on its first covered datagram.
        if let Some(receipt) = batch
            .iter_mut()
            .filter(|d| d.peer == peer)
            .find_map(|d| d.receipt.as_mut())
        {
            receipt.bytes = bytes;
        }
    })?;
    if nec_persist::slow_save_threshold().is_some() {
        let ready = Instant::now();
        for item in &mut batch {
            item.ready_at = Some(ready);
        }
    }
    Ok(batch)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Connection, SessionState};
    use nec_persist::{Key, SqliteStore, Store};
    use nec_raknet::{build_acknowledge, build_unreliable};

    fn pair() -> (UdpSocket, UdpSocket, HashMap<SocketAddr, Session>) {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client.connect(server.local_addr().unwrap()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let peer = client.local_addr().unwrap();
        let mut session = Session::new(Connection::new(peer, 42, 1400), 0);
        session.state = SessionState::Connected;
        session.joined = true;
        (server, client, HashMap::from([(peer, session)]))
    }

    #[test]
    fn drains_a_bounded_backlog_in_order_without_waiting_for_more() {
        let (socket, client, _) = pair();
        let mut reader = Ingress::start(&socket).unwrap();
        let tx = reader.wake.upgrade().unwrap();
        for start in (0..MAX_DISPATCH + RECEIVE_BATCH).step_by(RECEIVE_BATCH) {
            let batch = (start..start + RECEIVE_BATCH).map(|i| Datagram {
                peer: client.local_addr().unwrap(),
                datagram: i.to_be_bytes().to_vec(),
                arrival: Instant::now(),
                ready_at: None,
                receipt: None,
            }).collect();
            tx.send(Ok(batch)).unwrap();
        }
        let first = reader.next(Duration::ZERO).unwrap();
        assert_eq!(first.len(), MAX_DISPATCH);
        let last = reader.next(Duration::ZERO).unwrap();
        assert_eq!(last.len(), RECEIVE_BATCH);
        for (i, d) in first.into_iter().chain(last).enumerate() {
            assert_eq!(d.datagram, i.to_be_bytes());
        }
        assert!(reader.next(Duration::ZERO).unwrap().is_empty());
    }

    #[test]
    fn ordered_contact_result_wakes_idle_ingress_and_never_blocks_on_a_full_queue() {
        let (server, _client, _) = pair();
        let reader = Ingress::start(&server).unwrap();
        let path = std::env::temp_dir().join(format!("necrod-contact-wake-{}.db", std::process::id()));
        assert!(!path.exists());
        let mut store = SqliteStore::open_writer_fixture(&path).unwrap();
        store.set_commit_wakeup(reader.commit_wakeup());
        let write = || nec_persist::StoreWrite::put(Key::Meta("profile:0:peer".into()), vec![1]);
        let receipt = store.commit_profile(write()).unwrap().unwrap();
        let input = reader.input.as_ref().unwrap();
        assert!(input.recv_timeout(Duration::from_secs(3)).unwrap().unwrap().is_empty());
        receipt.try_recv().unwrap().unwrap();
        let wake = reader.commit_wakeup();
        for _ in 0..32 {
            wake();
        }
        let receipt = store.commit_profile(write()).unwrap().unwrap();
        receipt.recv_timeout(Duration::from_secs(3)).unwrap().unwrap();
        drop(reader);
        wake();
        drop(store);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn receives_and_acks_during_a_blocked_sqlite_door_commit() {
        let (server, client, sessions) = pair();
        let mut reader = Ingress::start(&server).unwrap();
        reader.refresh(&sessions);
        let path = std::env::temp_dir().join(format!(
            "necrod-udp-{}-{}.db",
            std::process::id(),
            server.local_addr().unwrap().port()
        ));
        assert!(!path.exists());
        let mut store = SqliteStore::open_writer_fixture(&path).unwrap();
        let mut other = rusqlite::Connection::open(&path).unwrap();
        let key = Key::ObjectState {
            wx: 1338,
            wy: 1174,
            xyz: 29,
            object: 3,
        };
        let (locked, wait) = mpsc::channel();
        let (start, go) = mpsc::channel();
        let sender = thread::spawn(move || {
            let blocker = other
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .unwrap();
            locked.send(()).unwrap();
            go.recv().unwrap();
            // Only receiving all ACKs can release this writer lock.
            let mut buf = [0; 128];
            for seq in [0xabcdef, 0xabcdf0, 0xabcdf1] {
                client.send(&build_unreliable(seq, b"event")).unwrap();
                let n = client.recv(&mut buf).unwrap();
                assert_eq!(&buf[..n], build_acknowledge(seq));
            }
            assert_eq!(
                blocker
                    .query_row("SELECT COUNT(*) FROM object_states", [], |row| row
                        .get::<_, i64>(0))
                    .unwrap(),
                0
            );
            blocker.rollback().unwrap();
        });
        wait.recv().unwrap();
        start.send(()).unwrap();
        nec_game::object_state::set_door_status(
            &mut store,
            (10709, 9395, 0),
            3,
            (false, true, true, 17),
            Some(371),
        )
        .unwrap();
        sender.join().unwrap();
        let mut batch = Vec::new();
        while batch.len() < 3 {
            let next = reader.next(Duration::from_secs(2)).unwrap();
            assert!(!next.is_empty());
            batch.extend(next);
        }
        assert_eq!(batch.len(), 3);
        for (i, d) in batch.iter().enumerate() {
            assert_eq!(sequence(&d.datagram), 0xabcdef + i as u32);
            let receipt = d.receipt.as_ref().unwrap();
            assert_eq!(receipt.guid, 42);
            assert_eq!(receipt.bytes, build_acknowledge(0).len() as u64);
            assert_eq!(receipt.packets[0].payload, b"event");
        }
        drop(reader);
        drop(store);
        let reopened = SqliteStore::open(&path).unwrap();
        assert!(reopened.get(&key).is_some());
        assert_eq!(
            nec_game::object_state::door_health_of(&reopened, (10709, 9395, 0), 3),
            Some(371)
        );
        drop(reopened);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn unknown_loading_malformed_and_departed_datagrams_receive_no_early_ack() {
        let (server, client, mut sessions) = pair();
        let mut reader = Ingress::start(&server).unwrap();
        let peer = client.local_addr().unwrap();
        let valid = build_unreliable(9, b"game");
        for state in 0..4 {
            if state == 1 {
                sessions.get_mut(&peer).unwrap().joined = false;
            }
            if state == 2 {
                sessions.get_mut(&peer).unwrap().joined = true;
            }
            if state == 3 {
                sessions.clear();
            }
            if state != 0 {
                reader.refresh(&sessions);
            }
            client
                .send(if state == 2 { &valid[..5] } else { &valid })
                .unwrap();
            let batch = reader.next(Duration::from_secs(2)).unwrap();
            assert_eq!(batch.len(), 1);
            assert!(batch[0].receipt.is_none());
        }
        drop(reader);
        client.set_nonblocking(true).unwrap();
        assert_eq!(
            client.recv(&mut [0; 128]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }
}
