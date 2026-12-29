//! Offline release-only component timings, independent of the live suite.
//! Excludes world setup, printing, network delivery and disk waits.
//! Each 24-envelope batch includes constructing a fresh connection.
use super::game;
use nec_proto::{join::ConnectedPlayer, AppPacket, PacketType};
use nec_raknet::Connection;
use std::hint::black_box;
use std::time::Instant;

fn sample(label: &str, count: usize, mut op: impl FnMut(usize) -> usize) {
    // Drop the first window. Retain all measured windows in order.
    for window in 0..=30 {
        let start = Instant::now();
        let mut units = 0;
        for i in 0..count {
            units += black_box(op(i));
        }
        let ns = start.elapsed().as_nanos();
        if window != 0 {
            println!("component,{label},{window},{count},{units},{ns}");
        }
    }
}

#[test]
#[ignore = "manual release timing only"]
fn benchmark_movement_components() {
    assert!(!cfg!(debug_assertions), "use cargo test --release");
    for (count, group) in [
        (32, 32),
        (100, 100),
        (254, 254),
        (500, 25),
        (750, 25),
        (1000, 25),
    ] {
        let mut world = game();
        world.positions.clear();
        let centers: Vec<_> = (0..count)
            .map(|i| (1000.0 + (i / group) as f32 * 256.0, 3000.0, 0.0))
            .collect();
        for (i, &center) in centers.iter().enumerate() {
            world.positions.insert(i as i16, center);
            world.set_relevant_range(i as i16, 13);
        }
        for (i, &(x, y, _)) in centers.iter().enumerate() {
            let peers = world.motion_views(i as i16, x, y);
            assert_eq!(peers.len(), group - 1);
            assert!(peers
                .iter()
                .all(|&(other, a, b)| a && b && other as usize / group == i / group));
        }
        sample(&format!("motion_views_{count}_{group}"), 2000, |i| {
            let id = i % count;
            let (x, y, _) = centers[id];
            black_box(world.motion_views(id as i16, x, y)).len()
        });
    }

    let remote = ConnectedPlayer::new(0, 998, (10635.5, 9466.5, 0.0), "Peer998");
    let desc = nec_proto::default_survivor_desc("Peer998", "");
    let visual = nec_proto::player::default_human_visual();
    sample("default_profile", 5000, |_| {
        black_box(remote.encode_remote(&desc, &visual, &[])).len()
    });

    // The distributed driver's walking layout, direction +Y. Compare the
    // app envelope alone and the batching path through ordered framing.
    let mut body = 998_i16.to_be_bytes().to_vec();
    body.push(2);
    for value in [10635.5, 9466.5, 0.0, std::f32::consts::FRAC_PI_2, 0.0, 0.0] {
        body.extend(value.to_be_bytes());
    }
    body.push(0);
    body.extend(10635.5_f32.to_be_bytes());
    body.extend(9471.25_f32.to_be_bytes());
    body.extend([0x41, 0, 2, 1, 0, 0, 0, 0, 2]);
    body.extend(0.8_f32.to_be_bytes());
    body.extend([0, 255, 255]);
    let kind = PacketType::PlayerUpdateReliable;
    sample("movement_envelope", 100_000, |_| {
        black_box(AppPacket::message(kind, black_box(&body))).len()
    });
    let address = "127.0.0.1:12345".parse().unwrap();
    let mut connection = Connection::new(address, 0, 1492);
    sample("queue_24_envelopes", 2000, |_| {
        connection = Connection::new(address, 0, 1492);
        for _ in 0..24 {
            let data = AppPacket::message(kind, black_box(&body));
            connection
                .queue_ordered(kind.ordering_channel(), &data, kind.send_priority())
                .unwrap();
        }
        black_box(&connection).queued()
    });
    assert_eq!(connection.queued(), 2);
}
