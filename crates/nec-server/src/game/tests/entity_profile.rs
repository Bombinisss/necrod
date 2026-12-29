use super::{game, player_update};
use nec_proto::zombie::ZombiePacket;
use std::time::Instant;

fn percentiles(mut samples: Vec<u128>) -> [u128; 3] {
    samples.sort_unstable();
    [50, 95, 99].map(|p| samples[(samples.len() * p).div_ceil(100) - 1])
}

// Synthetic gameplay queue, without transport or client interpolation.
// Movement is ready just behind one ownership pass and one simulation batch.
#[test]
#[ignore = "release profiling with installed map assets"]
fn entity_relay_profile() {
    for (name, players, count, spread) in [
        ("near", 2i16, 16i16, false),
        ("crowd", 64, 300, false),
        ("spread", 64, 300, true),
    ] {
        let mut g = game();
        for id in 1..=players {
            if id > 1 {
                g.prepare_character(id, &format!("peer{id}"), 0, &[], &[], &[])
                    .unwrap();
            }
            g.set_relevant_range(id, 19);
            let x = if spread {
                f32::from((id - 1) / 2) * 300.
            } else {
                0.
            };
            g.on_player_update(id, &player_update(id, x, 0.));
        }
        let connections = g.zombie_connections();
        for c in &connections {
            if c.id != 2 && c.in_range_of(0., 0.) {
                assert!(g.ensure_remote_player(c.id, 2));
            }
        }
        assert_eq!(connections.len(), players as usize);
        let updates: Vec<_> = (1..=count)
            .map(|id| ZombiePacket::new(id, f32::from(id % 10), 2.))
            .collect();
        for z in &updates {
            g.zombies.insert(z.clone());
        }
        g.zombies.tick(5000, &connections);
        let owner = g.zombies.owner_of(1).unwrap();
        assert!(updates
            .iter()
            .all(|z| g.zombies.owner_of(z.id) == Some(owner)));
        let terrain = (players > 2).then(|| {
            nec_game::WorldMap::open(
                &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets"),
                "Muldraugh, KY",
            )
            .unwrap()
        });
        {
            let mut chunks = 0;
            std::thread::scope(|workers| {
                let (stop, done) = std::sync::mpsc::channel::<()>();
                let reader = terrain.as_ref().map(|world| {
                    workers.spawn(move || {
                        let mut n = 0;
                        while matches!(done.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)) {
                            let chunk =
                                nec_game::read_chunk_terrain(world, 1335 + n % 8, 1283 + n / 8 % 8);
                            assert!(matches!(chunk, nec_world::ChunkLookup::Chunk(_)));
                            std::hint::black_box(chunk);
                            n += 1;
                        }
                        n
                    })
                });
                let mut phases: [Vec<u128>; 5] = Default::default();
                for i in 0..1100 {
                    g.outbox.clear();
                    let batch = updates.clone();
                    let mut movement = player_update(0, 0., 0.);
                    movement.extend([0; 19]);
                    let start = Instant::now();
                    let events = g.zombies.tick(6000 + i, &connections);
                    g.push_zombie_events(events);
                    let owned = Instant::now();
                    let events = g.zombies.simulation(owner, batch, false, &connections);
                    let selected = Instant::now();
                    assert_eq!(events.len(), if spread { 1 } else { players as usize - 1 });
                    g.push_zombie_events(events);
                    let queued = Instant::now();
                    let kind = super::PacketType::PlayerUpdateUnreliable;
                    g.on_player_motion(kind, 2, &movement);
                    let end = Instant::now();
                    assert_eq!(
                        g.outbox.iter().filter(|out| out.kind == kind).count(),
                        if spread { 1 } else { players as usize - 1 }
                    );
                    if i >= 100 {
                        for (v, d) in phases.iter_mut().zip([
                            owned - start,
                            selected - owned,
                            queued - selected,
                            queued - start,
                            end - start,
                        ]) {
                            v.push(d.as_nanos());
                        }
                    }
                }
                drop(stop);
                if let Some(reader) = reader {
                    chunks = reader.join().unwrap();
                    assert!(chunks > 0);
                }
                eprintln!("PROFILE {name} reads={chunks} ns p50/95/99 ownership simulation encoding queued movement_done {:?}",phases.map(percentiles));
            });
        }
    }
}
