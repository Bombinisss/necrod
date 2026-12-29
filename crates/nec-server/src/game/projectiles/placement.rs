use super::super::{Game, Target};
use nec_game::thrown::{Collision, FlightRecord, Projectile};
use nec_proto::{
    inventory::{self, ContainerId},
    timed_action::{arguments, Argument, TimedRequest},
    PacketType,
};

#[derive(Clone, Debug, PartialEq)]
pub(in crate::game) struct Placement {
    item: i32,
    at: (i32, i32, i32),
}

impl Game {
    pub(in crate::game) fn prepare_trap_placement(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Placement, &'static str> {
        let args = arguments(&request.arguments).map_err(|_| "invalid trap arguments")?;
        if !matches!(Argument::named(&args,"character"),Some(Argument::Player(id,0)) if self.wire_player_is(actor,*id))
        {
            return Err("invalid trap owner");
        }
        let Some(Argument::Item(ContainerId::PlayerInventory { player }, item)) =
            Argument::named(&args, "weapon")
        else {
            return Err("missing trap item");
        };
        if !self.wire_player_is(actor, *player) {
            return Err("wrong inventory");
        }
        let (x, y, z) = *self.positions.get(&actor).ok_or("missing position")?;
        let job = Placement {
            item: *item,
            at: (x.floor() as i32, y.floor() as i32, z.floor() as i32),
        };
        self.placement_record(actor, &job)?;
        Ok(job)
    }
    fn placement_record(
        &mut self,
        actor: i16,
        job: &Placement,
    ) -> Result<FlightRecord, &'static str> {
        let (x, y, z) = *self.positions.get(&actor).ok_or("missing position")?;
        if (x.floor() as i32, y.floor() as i32, z.floor() as i32) != job.at {
            return Err("placement square changed");
        }
        let items = self.check_fixture_move_access(actor, job.at)?;
        let item = items
            .into_iter()
            .find(|it| it.id() == job.item)
            .ok_or("missing carried trap")?;
        if !self
            .inventory
            .catalog()
            .info(item.registry_id())
            .is_some_and(|s| s.script.weapon.throwable.placeable)
        {
            return Err("item cannot be placed");
        }
        Ok(FlightRecord {
            owner: self
                .names
                .get(&actor)
                .cloned()
                .ok_or("missing trap owner")?,
            slot: *self.slots.get(&actor).ok_or("missing trap slot")?,
            item,
            projectile: Projectile {
                position: [x, y, z],
                velocity: [0.; 3],
            },
            ticks: 0,
            impact: Some(Collision::Ground),
        })
    }
    pub(in crate::game) fn complete_trap_placement(
        &mut self,
        actor: i16,
        job: Placement,
    ) -> Result<(), &'static str> {
        let flight = self.placement_record(actor, &job)?;
        let (weapon, _) = self.projectile_weapon(&flight).ok_or("invalid trap")?;
        let hands = self.hands.get(&actor).copied().unwrap_or((-1, -1));
        let clear = |v| if v == job.item { -1 } else { v };
        let next = (clear(hands.0), clear(hands.1));
        self.commit_projectile_trap(&flight, &weapon, Some((actor, next)))?;
        self.push(
            Target::Player(actor),
            PacketType::RemoveInventoryItemFromContainer,
            inventory::encode_remove_items(
                &ContainerId::PlayerInventory { player: actor },
                &[job.item],
            ),
        );
        self.transferred_attachment_links(actor, &[job.item]);
        if self.set_hotbar_aware_hands(actor, next) {
            self.send_equip(actor, Target::Near)
        }
        self.sync_carry_change(actor);
        Ok(())
    }
}

#[test]
fn placement_rechecks_ownership_and_commits_one_recoverable_trap() {
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let (store, fail) =
        nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
    let mut game = Game::new(data.inventory(store, 29));
    game.set_world(data.world.clone());
    game.load_topology(Some(&media)).unwrap();
    let desc = nec_proto::default_survivor_desc("bob", "");
    game.prepare_character(1, "bob", 0, &[], &desc, &[])
        .unwrap();
    let pos = (10685.5, 10286.5, 0.);
    game.player_ready(1, pos);
    let at = (10685, 10286, 0);
    let source = ContainerId::PlayerInventory { player: 1 };
    for (id, name) in [(12345, "Base.NoiseTrapTriggered"), (12346, "Base.Axe")] {
        let reg = game.inventory.catalog().lookup(name).unwrap();
        let item = game.inventory.build_item(reg, id).unwrap();
        game.inventory.insert_item(&source, item).unwrap();
    }
    let job = Placement { item: 12345, at };
    for item in [12346, 12347] {
        assert!(game
            .complete_trap_placement(1, Placement { at, item })
            .is_err())
    }
    game.positions.insert(1, (10686.5, 10286.5, 0.));
    assert!(game.complete_trap_placement(1, job.clone()).is_err());
    game.positions.insert(1, pos);
    game.hands.insert(1, (12345, -1));
    let before = game.inventory.items_in(&source).unwrap();
    fail();
    assert!(game.complete_trap_placement(1, job.clone()).is_err());
    assert_eq!(game.inventory.items_in(&source).unwrap(), before);
    assert_eq!(game.hands[&1].0, 12345);
    assert!(game.objects_on_site(at).is_empty());
    assert!(game
        .projectile_flights
        .as_ref()
        .unwrap()
        .get(12345)
        .is_none());
    game.complete_trap_placement(1, job.clone()).unwrap();
    assert!(game.complete_trap_placement(1, job).is_err());
    assert_eq!(game.hands[&1].0, -1);
    assert_eq!(
        game.inventory.items_in(&source).unwrap().len(),
        before.len() - 1
    );
    let ledger = nec_game::thrown::FlightLedger::load(game.inventory.store()).unwrap();
    let placed = ledger.get(12345).unwrap();
    assert_eq!(placed.impact, Some(Collision::Ground));
    assert_eq!(
        game.projectile_weapon(placed).unwrap().0.noise_range,
        Some(75)
    );
    game.load_topology(Some(&media)).unwrap();
    assert_eq!(game.objects_on_site(at).len(), 1);
    assert_eq!(game.projectile_trap_placement(12345).unwrap().0, at);
}
