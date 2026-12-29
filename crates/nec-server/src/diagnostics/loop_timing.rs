//! Correlate game-loop work with slow-save and packet-wait records. The
//! blocking socket wait is excluded, even when the ready batch is empty.
use std::io::Write;
use std::time::{Duration, Instant, SystemTime};

// Timing records are optional. Never wait for stderr or a full queue on the
// gameplay thread. Errors are still reported directly by their own call sites.
#[derive(Default)]
pub(crate) struct LoopLog {
    tx: Option<std::sync::mpsc::SyncSender<String>>,
    worker: Option<std::thread::JoinHandle<()>>,
    dropped: u64,
}

impl LoopLog {
    pub(crate) fn new(enabled: bool) -> std::io::Result<Self> {
        if !enabled {
            return Ok(Self::default());
        }
        let (tx, rx) = std::sync::mpsc::sync_channel::<String>(1024);
        let worker = std::thread::Builder::new()
            .name("loop-log".into())
            .spawn(move || {
                for line in rx {
                    let _ = writeln!(std::io::stderr().lock(), "{line}");
                }
            })?;
        Ok(Self {
            tx: Some(tx),
            worker: Some(worker),
            dropped: 0,
        })
    }

    /// Diagnostic snapshots count datagrams waiting for a send window
    /// separately from the ones already on the wire. Monotonic counters
    /// are summed only over the sessions present at the sample.
    pub(crate) fn transport<'a>(&mut self, peers: impl Iterator<Item = &'a nec_raknet::Connection>) {
        let (mut count, mut blocked, mut queued, mut largest, mut flight) = (0, 0, 0, 0, 0);
        let (mut timeout, mut nak, mut sent, mut acked) = (0, 0, 0, 0);
        for peer in peers {
            count += 1;
            let backlog = peer.queued();
            blocked += usize::from(backlog > 0);
            queued += backlog;
            largest = largest.max(backlog);
            flight += peer.in_flight();
            let stats = peer.stats();
            timeout += stats.timeout_resends;
            nak += stats.nak_resends;
            sent += stats.datagrams_sent;
            acked += stats.acked;
        }
        let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
        self.emit(format!(
            "transport end_us={} peers={count} blocked={blocked} queued={queued} largest={largest} flight={flight} timeout={timeout} nak={nak} sent={sent} acked={acked}",
            stamp.as_micros(),
        ));
    }

    fn emit(&mut self, line: String) {
        if let Some(tx) = &self.tx {
            if tx.try_send(line).is_err() {
                self.dropped += 1;
            }
        }
    }
}

impl Drop for LoopLog {
    fn drop(&mut self) {
        drop(self.tx.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        if self.dropped != 0 {
            let _ = writeln!(std::io::stderr(), "loop-log dropped={}", self.dropped);
        }
    }
}

pub(crate) struct LoopTiming {
    zombie_us: [u64; 2],
    limit: Option<Duration>,
    start: Instant,
    previous: Instant,
    queue: Duration,
    phases: [Duration; 5],
    count: usize,
    dispatch: Duration,
    timers: Duration,
    tick: Duration,
    population: Duration,
    flush: Duration,
}

impl LoopTiming {
    pub(crate) fn new(start: Instant, count: usize, oldest: Option<Instant>) -> Self {
        Self {
            zombie_us: [0; 2],
            limit: nec_persist::slow_save_threshold(),
            start,
            previous: start,
            queue: oldest.map_or(Duration::ZERO, |t| start.saturating_duration_since(t)),
            phases: [Duration::ZERO; 5],
            count,
            dispatch: Duration::ZERO,
            timers: Duration::ZERO,
            tick: Duration::ZERO,
            population: Duration::ZERO,
            flush: Duration::ZERO,
        }
    }

    /// Partition the oldest datagram's age without counting concurrent reader
    /// and gameplay work twice. A ready batch can already be in the FIFO when
    /// the preceding tick starts, or arrive while the consumer is asleep.
    pub(crate) fn queue_phases(
        &mut self,
        ready: Option<Instant>,
        previous: Option<(Instant, Instant)>,
        wait: Instant,
    ) {
        if !self.limit.is_some_and(|limit| self.queue >= limit) {
            return;
        }
        let Some(ready) = ready else { return };
        let (end, logged) = previous.unwrap_or((ready, ready));
        let mut cursor = self.start - self.queue;
        for (elapsed, boundary) in self
            .phases
            .iter_mut()
            .zip([ready, end, logged, wait, self.start])
        {
            let next = boundary.clamp(cursor, self.start);
            *elapsed = next.duration_since(cursor);
            cursor = next;
        }
    }

    fn elapsed(&mut self) -> Duration {
        if self.limit.is_none() {
            return Duration::ZERO;
        }
        let now = Instant::now();
        let elapsed = now.duration_since(self.previous);
        self.previous = now;
        elapsed
    }

    pub(crate) fn dispatched(&mut self) {
        self.dispatch = self.elapsed();
    }
    pub(crate) fn ran_timers(&mut self) {
        self.timers = self.elapsed();
    }
    pub(crate) fn ticked(&mut self, zombie_us: [u64; 2]) {
        self.zombie_us = zombie_us;
        self.tick = self.elapsed();
    }
    pub(crate) fn advanced_population(&mut self) {
        self.population = self.elapsed();
    }
    pub(crate) fn flushed(&mut self) {
        self.flush = self.elapsed();
    }

    fn slow(&self, elapsed: Duration) -> bool {
        self.limit
            .is_some_and(|limit| elapsed >= limit || self.queue >= limit)
    }

    pub(crate) fn finish(mut self, logger: &mut LoopLog, path: &str) -> Option<(Instant, Instant)> {
        if self.limit.is_none() {
            return None;
        }
        let tail = self.elapsed();
        let total = self.previous.duration_since(self.start);
        if self.slow(total) {
            let end = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default();
            let [reader, prior, log, admin, receive] = self.phases.map(|d| d.as_micros());
            let [zombie, publish] = self.zombie_us;
            logger.emit(format!(
                "slow-loop end_us={} path={path} datagrams={} oldest_us={} total_us={} dispatch_us={} timers_us={} tick_us={} population_us={} flush_us={} tail_us={} reader_us={reader} prior_us={prior} log_us={log} admin_us={admin} receive_us={receive} zombie_us={zombie} publish_us={publish}",
                end.as_micros(), self.count, self.queue.as_micros(), total.as_micros(),
                self.dispatch.as_micros(), self.timers.as_micros(), self.tick.as_micros(),
                self.population.as_micros(), self.flush.as_micros(), tail.as_micros()));
            return Some((self.previous, Instant::now()));
        }
        Some((self.previous, self.previous))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saturated_logger_drops_only_optional_timing_records() {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let mut log = LoopLog {
            tx: Some(tx),
            worker: None,
            dropped: 0,
        };
        log.emit("first".into());
        log.emit("second".into());
        assert_eq!(log.dropped, 1);
        assert_eq!(rx.try_recv().unwrap(), "first");
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn queue_age_partitions_only_the_time_since_arrival() {
        let base = Instant::now();
        let at = |ms| base + Duration::from_millis(ms);
        for (arrival, ready, expected) in [
            (0, 5, [5, 15, 10, 10, 60]),
            (8, 24, [16, 0, 6, 10, 60]),
            (36, 39, [3, 0, 0, 1, 60]),
            (70, 72, [2, 0, 0, 0, 28]),
        ] {
            let mut batch = LoopTiming::new(at(100), 4, Some(at(arrival)));
            batch.limit = Some(Duration::from_millis(2));
            batch.queue_phases(Some(at(ready)), Some((at(20), at(30))), at(40));
            assert_eq!(batch.phases, expected.map(Duration::from_millis));
            assert_eq!(batch.phases.iter().sum::<Duration>(), batch.queue);
        }
    }

    #[test]
    fn slow_work_and_old_datagrams_are_independent_signals() {
        let now = Instant::now();
        let limit = Duration::from_millis(50);
        let mut batch = LoopTiming::new(now, 2, Some(now - limit));
        batch.limit = None;
        assert!(!batch.slow(limit));
        batch.limit = Some(limit);
        assert!(batch.slow(Duration::ZERO));
        let mut idle = LoopTiming::new(now, 0, None);
        idle.limit = Some(limit);
        assert!(!idle.slow(limit / 2));
        assert!(idle.slow(limit));
    }
}
