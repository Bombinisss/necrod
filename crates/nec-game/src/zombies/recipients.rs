use super::{has_neighbor_player, ConnId, Connection, Event, ZombiePacket};
use rayon::prelude::*;
use std::sync::OnceLock;

// Reserve the gameplay core. Small machines keep entity work inline.
pub fn worker_counts(cpus: usize) -> (usize, usize) {
    let extra = cpus.saturating_sub(1);
    let terrain = extra.div_ceil(2).clamp(1, 4);
    let entities = extra.saturating_sub(terrain).min(4);
    (terrain, if entities < 2 { 0 } else { entities })
}

pub(super) fn pool() -> Option<&'static rayon::ThreadPool> {
    static WORKERS: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();
    WORKERS
        .get_or_init(|| {
            let (_, n) = worker_counts(std::thread::available_parallelism().map_or(1, usize::from));
            if n == 0 {
                return None;
            }
            rayon::ThreadPoolBuilder::new()
                .num_threads(n)
                .thread_name(|i| format!("entity-{i}"))
                .build()
                .ok()
        })
        .as_ref()
}

pub(super) fn relay(
    from: ConnId,
    packets: &[ZombiePacket],
    reliable: bool,
    connections: &[Connection],
) -> Vec<Event> {
    // Sparse groups cost less to scan inline than waking the pool. Sampling
    // determines scheduling only. Every destination still sees every update.
    let large = packets.len().saturating_mul(connections.len()) >= 8192 && connections.len() >= 16;
    let dense = large
        && connections
            .iter()
            .filter(|c| c.fully_connected && c.in_range_of(packets[0].x, packets[0].y))
            .nth(7)
            .is_some();
    select(
        from,
        packets,
        reliable,
        connections,
        if dense { pool() } else { None },
    )
}

fn select(
    from: ConnId,
    packets: &[ZombiePacket],
    reliable: bool,
    connections: &[Connection],
    workers: Option<&rayon::ThreadPool>,
) -> Vec<Event> {
    let recipient = |c: &Connection| {
        if !c.fully_connected || c.id == from {
            return None;
        }
        let zombies: Vec<_> = packets
            .iter()
            .filter(|p| {
                let (x, y, _) = p.current_position();
                c.in_range_of(x, y)
            })
            .cloned()
            .collect();
        (!zombies.is_empty()).then(|| Event::Synchronize {
            to: c.id,
            has_neighbor_player: has_neighbor_player(c.id, connections),
            zombies,
            reliable,
        })
    };
    let Some(pool) = workers else {
        return connections.iter().filter_map(recipient).collect();
    };
    // At most four partitions per worker. Join before any state can change.
    // Indexed collection keeps recipient order regardless of completion order.
    let chunk = connections
        .len()
        .div_ceil(pool.current_num_threads() * 4)
        .max(1);
    let parts: Vec<Vec<_>> = pool.install(|| {
        connections
            .par_chunks(chunk)
            .map(|part| part.iter().filter_map(recipient).collect())
            .collect()
    });
    parts.into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn workers_match_serial_recipient_and_packet_order() {
        let mut peers: Vec<_> = (1..=64)
            .rev()
            .map(|id| Connection::at(id, 10, f32::from(id) * 3., 0.))
            .collect();
        peers[19].fully_connected = false;
        let updates: Vec<_> = (1..=300)
            .rev()
            .map(|i| ZombiePacket::new(i, f32::from(i % 211), 0.))
            .collect();
        for n in [1, 2, 4] {
            let workers = rayon::ThreadPoolBuilder::new()
                .num_threads(n)
                .build()
                .unwrap();
            for reliable in [true, false] {
                let expected = select(12, &updates, reliable, &peers, None);
                assert!(!expected.is_empty());
                assert_eq!(
                    select(12, &updates, reliable, &peers, Some(&workers)),
                    expected
                );
                assert_eq!(relay(12, &updates, reliable, &peers), expected);
            }
        }
    }
    #[test]
    fn small_machines_keep_a_core_for_gameplay() {
        assert_eq!(worker_counts(1), (1, 0));
        assert_eq!(worker_counts(4), (2, 0));
        assert_eq!(worker_counts(5), (2, 2));
        assert_eq!(worker_counts(16), (4, 4));
        for n in 2..128 {
            let (terrain, entity) = worker_counts(n);
            assert!(terrain + entity < n);
        }
    }

    #[test]
    fn disconnect_and_death_between_batches_do_not_leak_into_the_next_relay() {
        use crate::zombies::ZombieWorld;
        let peers: Vec<_> = (1..=64)
            .map(|id| Connection::at(id, 10, f32::from(id), 0.))
            .collect();
        let updates: Vec<_> = (1..=300).map(|id| ZombiePacket::new(id, 1., 0.)).collect();
        let mut initial = ZombieWorld::new();
        for packet in &updates {
            initial.insert(packet.clone());
        }
        initial.tick(5000, &peers);
        assert_eq!(initial.owned_by(1).len(), 300);
        let mut reference = None;
        for n in [1, 2, 4] {
            let mut world = initial.clone();
            let workers = rayon::ThreadPoolBuilder::new()
                .num_threads(n)
                .build()
                .unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            // The input queue can grow during selection, but state changes
            // are committed on the gameplay thread only after the join.
            let before = workers.install(|| {
                tx.send(1).unwrap();
                select(1, &updates, false, &peers, Some(&workers))
            });
            assert_eq!(before.len(), 63);
            world.connection_gone(rx.recv().unwrap(), 5100);
            assert!(world.kill(12));
            let mut serial = world.clone();
            let expected = serial.tick_using(7300, &peers[1..], || None);
            let mut used = false;
            let handoff = world.tick_using(7300, &peers[1..], || {
                used = true;
                Some(&workers)
            });
            assert!(used);
            assert_eq!(handoff, expected);
            assert_eq!(world.stats, serial.stats);
            assert_eq!(world.owned_by(2).len(), 299);
            assert_eq!(world.owner_of(12), None);
            assert!(world
                .simulation(1, updates.clone(), true, &peers[1..])
                .is_empty());
            let next = world.simulation(2, updates.clone(), false, &peers[1..]);
            assert_eq!(next.len(), 62);
            for event in &next {
                let Event::Synchronize { to, zombies, .. } = event else {
                    panic!("unexpected relay")
                };
                assert!(*to > 2 && zombies.len() == 299 && zombies.iter().all(|z| z.id != 12));
            }
            let observed = (before, handoff, next, world.stats);
            if let Some(expected) = &reference {
                assert_eq!(expected, &observed);
            } else {
                reference = Some(observed);
            }
        }
    }
    #[test]
    #[ignore = "compare full ownership passes in an optimized build"]
    fn ownership_cost() {
        use crate::zombies::ZombieWorld;
        use std::time::Instant;
        let peers: Vec<_> = (1..=64)
            .map(|id| Connection::at(id, 10, f32::from(id), 0.))
            .collect();
        for size in [300, 2400] {
            let mut initial = ZombieWorld::new();
            for id in 1..=size {
                initial.insert(ZombiePacket::new(id, f32::from(id % 64), 0.));
            }
            initial.tick_using(5000, &peers, || None);
            for n in [0, 2, 4] {
                let pool = (n > 0).then(|| {
                    rayon::ThreadPoolBuilder::new()
                        .num_threads(n)
                        .build()
                        .unwrap()
                });
                let mut world = initial.clone();
                let mut samples = Vec::new();
                for i in 0..550 {
                    let start = Instant::now();
                    let events = world.tick_using(8000 + i, &peers, || pool.as_ref());
                    std::hint::black_box(events);
                    if i >= 50 {
                        samples.push(start.elapsed().as_nanos());
                    }
                }
                samples.sort_unstable();
                eprintln!(
                    "OWN {size} {n} ns p50/p95/p99 {} {} {}",
                    samples[249], samples[474], samples[494]
                );
                assert_eq!(world.stats, initial.stats);
            }
        }
    }
}
