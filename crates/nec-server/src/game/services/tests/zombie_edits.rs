use super::{bind, game, Target};
use nec_proto::table::{Command, Value};
use nec_proto::zombie::ZombiePacket;

#[test]
fn zombie_edit_requires_negotiation_current_owner_and_authorized_scope() {
    let mut game = game();
    bind(&mut game, 1, "editor", "admin");
    bind(&mut game, 2, "owner", "user");
    let mut z = ZombiePacket::new(8, 3.0, 0.0);
    z.health = 100;
    z.outfit_id = 777;
    game.zombies.insert(z.clone());
    game.zombies.zombie_mut(8).unwrap().owner = Some(2);
    let request = Command {
        slot: 0,
        module: "NecrodWorldEdit".into(),
        verb: "RequestZombieV1".into(),
        args: vec![],
    };
    let n = |s: &str, num: i32| (Value::Text(s.into()), Value::Number(num.into()));
    let edit = |op: &str, outfit| Command {
        slot: 0,
        module: "NecrodWorldEdit".into(),
        verb: "EditZombieV1".into(),
        args: vec![
            n("id", 8),
            n("x", 3),
            n("y", 0),
            n("z", 0),
            n("outfit", outfit),
            n("tx", 0),
            n("ty", 0),
            (Value::Text("op".into()), Value::Text(op.into())),
            (Value::Text("value".into()), Value::Bool(true)),
        ],
    };
    let good = edit("Crawling", 777);
    game.negotiate_world_edit(1, &request);
    game.outbox.clear();
    game.negotiate_world_edit(1, &good);
    assert!(game.outbox.is_empty());
    game.negotiate_world_edit(2, &request);
    game.outbox.clear();
    game.negotiate_world_edit(2, &good);
    game.negotiate_world_edit(1, &edit("Crawling", 888));
    game.negotiate_world_edit(1, &edit("Unknown", 777));
    game.positions.insert(1, (40., 0., 0.));
    game.negotiate_world_edit(1, &good);
    assert!(game.outbox.is_empty());
    game.positions.insert(1, (1., 0., 0.));
    game.negotiate_world_edit(1, &good);
    assert_eq!(game.outbox.len(), 1);
    assert_eq!(game.outbox[0].target, Target::Player(2));
    game.zombies.zombie_mut(8).unwrap().owner = Some(1);
    game.negotiate_world_edit(1, &good);
    assert_eq!(game.outbox[1].target, Target::Player(1));
    game.negotiate_world_edit(1, &edit("CanCrawlUnderVehicle", 777));
    assert_eq!(game.outbox.len(), 4);
    bind(&mut game, 3, "legacy", "user");
    game.outbox.clear();
    game.negotiate_world_edit(1, &edit("KnockDown", 777));
    assert_eq!(game.outbox.len(), 2);
    assert_eq!(game.outbox[0].target, Target::Player(2));
    assert_eq!(game.outbox[1].target, Target::Player(1));
    assert_eq!(game.outbox[0].payload, game.outbox[1].payload);
    game.outbox.clear();
    for (flags, op) in [
        (1 << 3, "FakeDead"),
        (1 << 8, "FakeDead"),
        (1, "Crawling"),
        (1, "KnockDown"),
    ] {
        z.boolean_variables = Some(flags);
        game.zombies.insert(z.clone());
        game.zombies.zombie_mut(8).unwrap().owner = Some(1);
        game.negotiate_world_edit(1, &edit(op, 777));
        assert!(game.outbox.is_empty());
    }
    z.boolean_variables = None;
    game.zombies.insert(z);
    game.zombies.zombie_mut(8).unwrap().owner = Some(1);
    game.negotiate_world_edit(1, &edit("FakeDead", 777));
    assert_eq!(game.outbox.len(), 1);
    game.console_command("setrole editor user");
    game.outbox.clear();
    game.negotiate_world_edit(1, &good);
    assert!(game.outbox.is_empty());
}
