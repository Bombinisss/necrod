use super::*;
use nec_proto::table::{Command, Value};

fn edit(own: bool, target: f64, part: f64, action: &str) -> Vec<u8> {
    let command = Command {
        slot: 0,
        module: "player".into(),
        verb: if own {
            "onHealthCheatCurrentPlayer"
        } else {
            "onHealthCheat"
        }
        .into(),
        args: vec![
            (Value::Text("bodyPartIndex".into()), Value::Number(part)),
            (Value::Text("action".into()), Value::Text(action.into())),
            (Value::Text("id".into()), Value::Number(target)),
        ],
    };
    let mut bytes = vec![0];
    bytes.extend(command.encode_server());
    bytes
}

#[test]
fn health_cheat_visual_is_atomic_and_cleaning_preserves_other_marks() {
    let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut g = new_game(store);
    bind(&mut g, 1, "Alice", "admin");
    bind(&mut g, 2, "Bob", "user");
    g.worn_garments.entry(2).or_default();
    let before = g.visuals.get(&2).cloned().unwrap_or_else(nec_proto::player::default_human_visual);
    g.visuals.insert(2, before.clone());
    let blood = edit(false, 2., 0., "blood");
    g.on_client_command(2, &blood);
    assert_eq!(g.visuals[&2], before);
    fail();
    g.on_client_command(1, &blood);
    assert_eq!(g.visuals[&2], before);
    assert!(g.outbox.is_empty());
    g.on_client_command(1, &blood);
    let stained = g.visuals[&2].clone();
    assert_ne!(stained, before);
    g.on_client_command(1, &edit(false, 2., 0., "dirt"));
    let both = g.visuals[&2].clone();
    assert_ne!(both, stained);
    g.on_client_command(1, &edit(false, 2., 0., "removeblood"));
    let dirt = nec_proto::lifecycle::clear_human_visual_stain(&both, 0, false).unwrap();
    assert_eq!(g.visuals[&2], dirt);
    assert_ne!(dirt, both);
    g.on_client_command(1, &edit(false, 2., 0., "removedirt"));
    assert_eq!(g.visuals[&2], nec_proto::lifecycle::clear_human_visual_stain(&dirt, 0, true).unwrap());
    assert_ne!(g.visuals[&2], dirt);
}

#[test]
fn health_cheat_checks_identity_role_and_failed_write_before_patient_sync() {
    let (store, fail) =
        nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut g = new_game(store);
    bind(&mut g, 1, "Alice", "admin");
    bind(&mut g, 2, "Bob", "user");
    let fracture = edit(false, 2., 1., "fracture");
    let original = g.bodies[&2].clone();
    g.on_client_command(2, &fracture);
    for cmd in [
        edit(true, 2., 1., "fracture"),
        edit(false, 2., 17., "fracture"),
        edit(false, 2., 1.5, "fracture"),
        edit(false, 2., -1., "fracture"),
        edit(false, 2.1, 1., "fracture"),
        edit(false, 2., 1., "unknown"),
        edit(false, 65538., 1., "fracture"),
    ] {
        g.on_client_command(1, &cmd);
    }
    g.dead.insert(2);
    g.on_client_command(1, &fracture);
    g.dead.remove(&2);
    assert_eq!(g.bodies[&2], original);
    assert!(g.outbox.is_empty());
    fail();
    g.on_client_command(1, &fracture);
    assert_eq!(g.bodies[&2], original);
    assert!(g.outbox.is_empty());
    g.on_client_command(1, &fracture);
    assert_eq!(g.bodies[&2].condition.body.parts[1].fracture_time, 21.);
    let sync: Vec<_> = g
        .outbox
        .iter()
        .filter(|m| m.kind == PacketType::BodyPartSync)
        .collect();
    assert_eq!(sync.len(), 1);
    assert_eq!(sync[0].target, Target::Player(2));
    assert_eq!(
        &sync[0].payload[..11],
        &[0, 2, 1, 0, 0, 15, 255, 255, 255, 255, 255]
    );
    assert_eq!(sync[0].payload.len(), 111);
    g.on_client_command(1, &edit(true, 1., 0., "burned"));
    assert_eq!(g.bodies[&1].condition.body.parts[0].burn_time, 50.);
    g.console_command("setaccesslevel Alice user");
    assert!(!g.has_capability(1, "UseHealthCheat"));
    g.on_client_command(1, &fracture);
    assert_eq!(g.bodies[&2].condition.body.parts[1].fracture_time, 21.);
}
