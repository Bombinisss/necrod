//! Stock packet 186 toggles a per-connection subscription to three Lua tables.
use super::{game::Game, send_app, Session};
use nec_proto::{table::write_save_numbers, PacketType};
use std::{
    collections::HashMap,
    io,
    net::{SocketAddr, UdpSocket},
    time::{Duration, Instant},
};

#[derive(Default, Debug)]
pub(super) struct Subscription {
    pub enabled: bool,
    pub wire_received: u64,
    pub ack_bytes: u64,
    previous: nec_raknet::TransportStats,
    interval: Traffic,
}

#[derive(Default, Debug)]
struct Traffic {
    voice_rx: u64,
    voice_tx: u64,
    rx: u64,
    tx: u64,
    received: u64,
    sent: u64,
}

impl Subscription {
    pub fn voice_received(&mut self, n: usize) {
        self.interval.voice_rx += n as u64;
    }
    pub fn voice_sent(&mut self, n: usize) {
        self.interval.voice_tx += n as u64;
    }
    pub fn received(&mut self, n: usize) {
        self.interval.rx += 1;
        self.interval.received += n as u64;
    }
    pub fn sent(&mut self, n: usize) {
        self.interval.tx += 1;
        self.interval.sent += n as u64;
    }
}

#[derive(Default)]
struct Wire {
    rx: u64,
    tx: u64,
    resent: u64,
    retries: u64,
    datagrams: u64,
}

#[derive(Default)]
pub(super) struct Publisher {
    next: Option<Instant>,
    sample: Option<Instant>,
    wire: Wire,
    ticks: u64,
    previous_culls: u64,
}

impl Publisher {
    pub fn update(
        &mut self,
        socket: &UdpSocket,
        sessions: &mut HashMap<SocketAddr, Session>,
        game: &mut Game,
        cycle: Instant,
        now: Instant,
    ) -> io::Result<()> {
        self.ticks += 1;
        // Transport counters describe the last second even for longer reporting periods.
        if now >= *self.sample.get_or_insert(now + Duration::from_secs(1)) {
            self.sample = Some(now + Duration::from_secs(1));
            self.wire = Wire::default();
            for session in sessions.values_mut() {
                let s = &mut session.stats;
                let t = session.connection.stats();
                self.wire.rx += std::mem::take(&mut s.wire_received);
                self.wire.tx +=
                    std::mem::take(&mut s.ack_bytes) + (t.bytes_sent - s.previous.bytes_sent);
                self.wire.resent += t.payload_bytes_resent - s.previous.payload_bytes_resent;
                self.wire.datagrams += t.datagrams_sent - s.previous.datagrams_sent;
                self.wire.retries += (t.timeout_resends - s.previous.timeout_resends)
                    + (t.nak_resends - s.previous.nak_resends);
                s.previous = t;
            }
        }
        let period = game.statistics_period();
        if period == 0 || self.next.is_some_and(|next| now < next) {
            return Ok(());
        }
        self.next = Some(now + Duration::from_secs(period));
        let culled = game.zombie_cull_selections - self.previous_culls;
        self.previous_culls = game.zombie_cull_selections;
        let mut traffic = Traffic::default();
        for session in sessions.values_mut() {
            let t = std::mem::take(&mut session.stats.interval);
            traffic.voice_rx += t.voice_rx;
            traffic.voice_tx += t.voice_tx;
            traffic.rx += t.rx;
            traffic.tx += t.tx;
            traffic.received += t.received;
            traffic.sent += t.sent;
        }
        // A console query also reads the last completed sample when no UI subscribes.
        game.statistics = Snapshot {
            network: self.network(&traffic),
            performance: performance(now.duration_since(cycle)),
            game: game.game_statistics(self.ticks, culled),
            connection: game.connection_statistics(),
        };
        let mut payload = Vec::new();
        for session in sessions
            .values_mut()
            .filter(|s| s.joined && s.stats.enabled && game.can_get_statistics(s.online_id))
        {
            if payload.is_empty() {
                let snapshot = &game.statistics;
                write_save_numbers(&snapshot.network, &mut payload);
                write_save_numbers(&snapshot.performance, &mut payload);
                write_save_numbers(&snapshot.game, &mut payload);
            }
            send_app(socket, session, PacketType::Statistics, &payload)?;
        }
        Ok(())
    }

    fn network(&self, traffic: &Traffic) -> Counters {
        let wire = &self.wire;
        vec![
            ("received-packets", traffic.rx as f64),
            ("sent-packets", traffic.tx as f64),
            ("received-bytes", traffic.received as f64),
            ("sent-bytes", traffic.sent as f64),
            ("last-actual-bytes-received", wire.rx as f64),
            ("last-actual-bytes-sent", wire.tx as f64),
            ("last-user-message-bytes-resent", wire.resent as f64),
            (
                "packet-loss-last-second",
                wire.retries as f64 / wire.datagrams.max(1) as f64,
            ),
            ("voip-received", traffic.voice_rx as f64),
            ("voip-sent", traffic.voice_tx as f64),
        ]
    }
}

fn performance(elapsed: Duration) -> Counters {
    // Stock labels the elapsed server cycle in milliseconds "fps".
    let mut perf = vec![("fps", elapsed.as_secs_f64() * 1000.0)];
    if let Some((total, free)) = memory_mb() {
        perf.extend([
            ("memory-free", free),
            ("memory-used", total - free),
            ("memory-max", total),
            ("memory-total", total),
        ]);
    }
    perf
}

pub(crate) type Counters = Vec<(&'static str, f64)>;

#[derive(Default)]
pub(crate) struct Snapshot {
    game: Counters,
    performance: Counters,
    connection: Counters,
    network: Counters,
}

impl Snapshot {
    pub(crate) fn query(&self, args: &[String]) -> String {
        const HELP: &str = "Get server statistics. Use /stats help to get the details";
        match args {
            [arg] if arg == "list" => "game, performance, pool, connection, network, ".into(),
            [arg] if arg == "version" => {
                concat!("42.23.0 necrod-", env!("CARGO_PKG_VERSION")).into()
            }
            [name, counter] => {
                let rows: &[(&str, f64)] = match name.as_str() {
                    "game" => &self.game,
                    "performance" => &self.performance,
                    "network" => &self.network,
                    "connection" => &self.connection,
                    "pool" => &[], // No Java object pools.
                    _ => return HELP.into(),
                };
                match counter.as_str() {
                    "list" => rows.iter().map(|(key, _)| format!("{key}, ")).collect(),
                    "all" => rows
                        .iter()
                        .map(|(key, value)| format!("\n{key}: {value:?}"))
                        .collect(),
                    _ => rows
                        .iter()
                        .find(|(k, _)| *k == counter)
                        .map(|(_, v)| format!("{v:?}"))
                        .unwrap_or_default(),
                }
            }
            _ => HELP.into(),
        }
    }
}

// Native servers have no JVM heap. Report the physical memory budget in decimal MB.
#[cfg(windows)]
fn memory_mb() -> Option<(f64, f64)> {
    #[repr(C)]
    #[derive(Default)]
    struct MemoryStatusEx {
        length: u32,
        load: u32,
        total_phys: u64,
        avail_phys: u64,
        total_page: u64,
        avail_page: u64,
        total_virtual: u64,
        avail_virtual: u64,
        extended: u64,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(status: *mut MemoryStatusEx) -> i32;
    }
    let mut status = MemoryStatusEx {
        length: std::mem::size_of::<MemoryStatusEx>() as u32,
        ..Default::default()
    };
    // SAFETY: the initialized size and writable C layout match MEMORYSTATUSEX.
    (unsafe { GlobalMemoryStatusEx(&mut status) } != 0).then_some((
        status.total_phys as f64 / 1e6,
        status.avail_phys as f64 / 1e6,
    ))
}

#[cfg(not(windows))]
fn memory_mb() -> Option<(f64, f64)> {
    let source = std::fs::read_to_string("/proc/meminfo").ok()?;
    let mb = |key: &str| -> Option<f64> {
        let line = source.lines().find_map(|line| line.strip_prefix(key))?;
        Some(line.split_whitespace().next()?.parse::<f64>().ok()? * 1024.0 / 1e6)
    };
    Some((mb("MemTotal:")?, mb("MemAvailable:")?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_traffic_is_counted_separately_from_game_messages() {
        let mut stats = Subscription::default();
        stats.voice_received(28);
        stats.voice_sent(28);
        stats.voice_sent(28);
        let counters = Publisher::default().network(&stats.interval);
        assert!(counters.contains(&("voip-received", 28.0)));
        assert!(counters.contains(&("voip-sent", 56.0)));
        assert_eq!((stats.interval.rx, stats.interval.tx), (0, 0));
    }
}
