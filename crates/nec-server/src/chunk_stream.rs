//! Read ahead on workers and commit each client's chunks in request order.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    mpsc, Arc, Mutex,
};

use nec_game::GameData;
#[cfg(test)]
use nec_game::{read_chunk_terrain, WorldMap};
use nec_proto::chunk::ChunkRequest;
use nec_world::ChunkLookup;

use crate::{game::Game, send_loaded_chunk, Session};

const MAX_PENDING: usize = 1024;
const READ_AHEAD: usize = 8;
const COMMIT_BUDGET: std::time::Duration = std::time::Duration::from_millis(6);

#[derive(Debug)]
pub(super) struct ChunkQueue {
    generation: u64,
    next_serial: u64,
    pending: VecDeque<Pending>,
}

impl ChunkQueue {
    pub(super) fn new() -> Self {
        static NEXT_GENERATION: AtomicU64 = AtomicU64::new(0);
        Self {
            generation: NEXT_GENERATION.fetch_add(1, Ordering::Relaxed),
            next_serial: 0,
            pending: VecDeque::new(),
        }
    }

    /// Numbers the stock client can ask for again as the queue drains.
    pub(super) fn enqueue(&mut self, requests: Vec<ChunkRequest>) -> Vec<i32> {
        let mut deferred = Vec::new();
        for request in requests {
            if self.pending.len() == MAX_PENDING {
                deferred.push(request.request_number);
                continue;
            }
            let serial = self.next_serial;
            self.next_serial += 1;
            self.pending.push_back(Pending {
                serial,
                request,
                stage: Stage::Waiting,
            });
        }
        deferred
    }

    pub(super) fn adjacent_requests(&self, x: i32, y: i32) -> impl Iterator<Item = (i32, i32)> + '_ {
        self.pending.iter().filter_map(move |p| {
            let (a, b) = (p.request.wx, p.request.wy);
            (a.abs_diff(x).max(b.abs_diff(y)) == 1).then_some((a, b))
        })
    }

    pub(super) fn cancel(&mut self, numbers: Vec<i32>) {
        let numbers: HashSet<_> = numbers.into_iter().collect();
        self.pending
            .retain(|entry| !numbers.contains(&entry.request.request_number));
    }

    fn complete(&mut self, job: Job, terrain: ChunkLookup) {
        if job.generation == self.generation {
            if let Some(entry) = self
                .pending
                .iter_mut()
                .take(READ_AHEAD)
                .find(|e| e.serial == job.serial)
            {
                entry.stage = Stage::Ready(terrain);
            }
        }
    }

    fn next_job(&mut self, peer: SocketAddr) -> Option<Job> {
        let entry = self
            .pending
            .iter_mut()
            .take(READ_AHEAD)
            .find(|p| matches!(p.stage, Stage::Waiting))?;
        entry.stage = Stage::Reading;
        Some(Job {
            peer,
            generation: self.generation,
            serial: entry.serial,
            request: entry.request,
        })
    }

    fn take_ready(&mut self) -> Option<(ChunkRequest, ChunkLookup)> {
        if !matches!(&self.pending.front()?.stage, Stage::Ready(_)) {
            return None;
        }
        let Pending {
            request,
            stage: Stage::Ready(terrain),
            ..
        } = self.pending.pop_front().unwrap()
        else {
            unreachable!()
        };
        Some((request, terrain))
    }
}

#[derive(Debug)]
struct Pending {
    serial: u64,
    request: ChunkRequest,
    stage: Stage,
}

#[derive(Debug)]
enum Stage {
    Waiting,
    Reading,
    Ready(ChunkLookup),
}

#[derive(Clone, Copy)]
struct Job {
    peer: SocketAddr,
    generation: u64,
    serial: u64,
    request: ChunkRequest,
}

pub(super) struct ChunkWorkers {
    jobs: mpsc::Sender<Job>,
    completions: mpsc::Receiver<(Job, ChunkLookup)>,
    in_flight: usize,
    limit: usize,
    last_read: Option<SocketAddr>,
    last_sent: Option<SocketAddr>,
}

impl ChunkWorkers {
    #[cfg(test)]
    pub(super) fn new(world: Arc<WorldMap>) -> io::Result<Self> {
        Self::with_terrain(move |request| read_chunk_terrain(&world, request.wx, request.wy))
    }

    pub(super) fn with_terrain(
        read: impl Fn(ChunkRequest) -> ChunkLookup + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let (count, _) = nec_game::zombies::worker_counts(
            std::thread::available_parallelism().map_or(1, usize::from),
        );
        Self::with_reader(count, read)
    }

    fn with_reader(
        count: usize,
        read: impl Fn(ChunkRequest) -> ChunkLookup + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let (jobs, pending) = mpsc::channel::<Job>();
        let (finished, completions) = mpsc::channel();
        let pending = Arc::new(Mutex::new(pending));
        let read = Arc::new(read);
        for index in 0..count {
            let (pending, finished, read) = (pending.clone(), finished.clone(), read.clone());
            std::thread::Builder::new()
                .name(format!("chunk-reader-{index}"))
                .spawn(move || loop {
                    // Only dequeue under the lock. Independent terrain reads run in parallel.
                    let next = pending.lock().unwrap().recv();
                    let Ok(job) = next else { break };
                    let terrain = read(job.request);
                    if finished.send((job, terrain)).is_err() {
                        break;
                    }
                })?;
        }
        Ok(Self {
            jobs,
            completions,
            in_flight: 0,
            limit: count * 4,
            last_read: None,
            last_sent: None,
        })
    }

    pub(super) fn progress(
        &mut self,
        socket: &UdpSocket,
        sessions: &mut HashMap<SocketAddr, Session>,
        data: &GameData,
        game: &mut Game,
    ) -> io::Result<bool> {
        loop {
            match self.completions.try_recv() {
                Ok((job, terrain)) => {
                    self.in_flight -= 1;
                    if let Some(session) = sessions.get_mut(&job.peer) {
                        session.chunks.complete(job, terrain);
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err(io::Error::other("chunk workers stopped"))
                }
            }
        }

        let mut peers: Vec<_> = sessions
            .iter()
            .filter_map(|(&peer, session)| (!session.chunks.pending.is_empty()).then_some(peer))
            .collect();
        peers.sort_unstable();

        // Avoid paying a full population tick for every ready chunk. Read
        // authoritative state at send time and rotate after each success.
        let start = std::time::Instant::now();
        commit_ready(
            &peers,
            &mut self.last_sent,
            || start.elapsed() >= COMMIT_BUDGET,
            |peer| {
                let session = sessions.get_mut(&peer).unwrap();
                if session.connection.queued() >= session.connection.send_window() {
                    return Ok(false);
                }
                if let Some(Pending {
                    request,
                    stage: Stage::Ready(ChunkLookup::Chunk(terrain)),
                    ..
                }) = session.chunks.pending.front()
                {
                    if !session.joined {
                        game.prepare_login_ranches(
                            (request.wx, request.wy),
                            session.spawn_position(),
                            session.chunk_grid_width,
                        );
                    }
                    game.index_map_hutches(request.wx, request.wy, terrain);
                    if let Err(error) = game.prepare_map_campfires(request.wx, request.wy, terrain)
                        .and_then(|_| game.prepare_chunk_fires(request.wx, request.wy))
                        .and_then(|_| game.prepare_map_crops(request.wx, request.wy, terrain))
                    {
                        eprintln!(
                            "m8: delaying chunk ({}, {}) until map state commits: {error}",
                            request.wx, request.wy
                        );
                        return Ok(false);
                    }
                }
                let Some((request, terrain)) = session.chunks.take_ready() else {
                    return Ok(false);
                };
                send_loaded_chunk(socket, session, data, game, request, &terrain)?;
                if session.chunks.pending.is_empty() {
                    eprintln!(
                        "m3: {peer}: {} chunks served so far ({} placeholders)",
                        session.chunks_served, session.placeholder_chunks
                    );
                }
                Ok(true)
            },
        )?;

        // Count even cancelled and disconnected jobs until their replies come
        // back. A client cannot turn read-ahead into an unbounded worker backlog.
        for _ in 0..READ_AHEAD {
            if self.in_flight == self.limit {
                break;
            }
            let next = round_robin(&peers, self.last_read)
                .find_map(|peer| sessions.get_mut(&peer).unwrap().chunks.next_job(peer));
            let Some(job) = next else { break };
            self.jobs
                .send(job)
                .map_err(|_| io::Error::other("chunk workers stopped"))?;
            self.in_flight += 1;
            self.last_read = Some(job.peer);
        }

        Ok(self.in_flight != 0
            || peers.iter().any(|peer| {
                let session = &sessions[peer];
                !session.chunks.pending.is_empty()
                    && session.connection.queued() < session.connection.send_window()
            }))
    }
}

fn commit_ready(
    peers: &[SocketAddr],
    last: &mut Option<SocketAddr>,
    mut expired: impl FnMut() -> bool,
    mut send: impl FnMut(SocketAddr) -> io::Result<bool>,
) -> io::Result<()> {
    for _ in 0..READ_AHEAD {
        let mut sent = false;
        for peer in round_robin(peers, *last) {
            if send(peer)? {
                *last = Some(peer);
                sent = true;
                break;
            }
        }
        if !sent || expired() {
            break;
        }
    }
    Ok(())
}

fn round_robin(
    peers: &[SocketAddr],
    last: Option<SocketAddr>,
) -> impl Iterator<Item = SocketAddr> + '_ {
    let start = last.map_or(0, |last| peers.partition_point(|&peer| peer <= last));
    peers[start..].iter().chain(&peers[..start]).copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn adjacent_requests_follow_queue_order_and_skip_cancelled_origins() {
        let mut queue = ChunkQueue::new();
        let requests = [(0, 10, 11), (1, 11, 10), (2, 8, 10), (3, 10, 10), (4, 9, 9)]
            .map(|(request_number, wx, wy)| ChunkRequest { request_number, wx, wy, crc: 0 });
        assert!(queue.enqueue(requests.to_vec()).is_empty());
        queue.cancel(vec![1]);
        assert_eq!(queue.adjacent_requests(10, 10).collect::<Vec<_>>(), [(10, 11), (9, 9)]);
    }

    #[test]
    fn ready_chunks_rotate_skip_blocked_peers_and_yield_to_input() {
        let peers = [1, 2, 3].map(|port| SocketAddr::from(([127, 0, 0, 1], port)));
        let mut last = None;
        let mut served = Vec::new();
        commit_ready(
            &peers,
            &mut last,
            || false,
            |peer| {
                if peer == peers[1] {
                    return Ok(false);
                }
                served.push(peer.port());
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(served, [1, 3, 1, 3, 1, 3, 1, 3]);
        commit_ready(&peers, &mut last, || true, |_| Ok(true)).unwrap();
        assert_eq!(last, Some(peers[0]));
        let mut checks = 0;
        commit_ready(
            &peers,
            &mut last,
            || false,
            |_| {
                checks += 1;
                Ok(false)
            },
        )
        .unwrap();
        assert_eq!(checks, 3);
    }

    #[test]
    fn terrain_reads_overlap_and_responses_keep_request_order() {
        let (release_first, wait_for_release) = mpsc::channel();
        let wait_for_release = Mutex::new(wait_for_release);
        let workers = ChunkWorkers::with_reader(2, move |request| {
            if request.request_number == 1 {
                let _ = wait_for_release.lock().unwrap().recv();
            }
            ChunkLookup::NoMap
        })
        .unwrap();
        let mut queue = ChunkQueue::new();
        let requests = [1, 2].map(|request_number| ChunkRequest {
            request_number,
            wx: 0,
            wy: 0,
            crc: 0,
        });
        assert!(queue.enqueue(requests.to_vec()).is_empty());
        let peer = "127.0.0.1:1".parse().unwrap();
        for _ in &requests {
            workers.jobs.send(queue.next_job(peer).unwrap()).unwrap();
        }

        let timeout = Duration::from_secs(2);
        let (job, terrain) = workers.completions.recv_timeout(timeout).unwrap();
        assert_eq!(job.request, requests[1]);
        queue.complete(job, terrain);
        assert!(queue.take_ready().is_none());

        release_first.send(()).unwrap();
        let (job, terrain) = workers.completions.recv_timeout(timeout).unwrap();
        queue.complete(job, terrain);
        for request in requests {
            assert_eq!(queue.take_ready(), Some((request, ChunkLookup::NoMap)));
        }
        assert!(queue.take_ready().is_none());
    }
}
