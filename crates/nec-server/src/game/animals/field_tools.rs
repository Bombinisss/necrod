//! Both field cursors equip a tool and select a 1-3 tile square.
use super::{
    timed_action, Argument, At, ContainerId, Game, ItemEdit, PacketType, Target, TimedRequest,
};
use nec_game::inventory::Reject;
use nec_proto::{
    inventory,
    table::{Command, Value},
};

#[derive(Clone, Debug, PartialEq)]
pub(in crate::game) struct Job {
    scythe: bool,
    tool: i32,
    origin: At,
    radius: i32,
}

impl Job {
    fn squares(&self) -> impl Iterator<Item = At> {
        let (x, y, z) = self.origin;
        let r = self.radius;
        (x..x + r).flat_map(move |x| (y..y + r).map(move |y| (x, y, z)))
    }

    fn notice(&self) -> Vec<u8> {
        let (x, y, z) = self.origin;
        Command {
            slot: 0,
            module: "animal".into(),
            verb: "removeDung".into(),
            args: [("x", x), ("y", y), ("z", z), ("radius", self.radius)]
                .into_iter()
                .map(|(key, n)| (Value::Text(key.into()), Value::Number(n.into())))
                .collect(),
        }
        .encode_server()
    }
}

fn floor((x, y, z): At) -> ContainerId {
    ContainerId::Floor {
        x,
        y,
        z: z as i8,
        squares: Vec::new(),
    }
}

impl Game {
    pub(in crate::game) fn prepare_field_action(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args = timed_action::arguments(&request.arguments)
            .map_err(|_| "invalid field tool arguments")?;
        let arg = |k| Argument::named(&args, k);
        let (
            Some(Argument::Player(id, 0)),
            Some(Argument::Item(ContainerId::PlayerInventory { player }, tool)),
            Some(Argument::Square(x, y, z)),
            Some(Argument::Number(r)),
        ) = (arg("character"), arg("item"), arg("sq"), arg("radius"))
        else {
            return Err("missing field tool arguments");
        };
        if !self.wire_player_is(actor, *id)
            || !self.wire_player_is(actor, *player)
            || ![1., 2., 3.].contains(r)
        {
            return Err("wrong field tool actor or area");
        }
        let job = Job {
            scythe: request.kind == "ISScything",
            tool: *tool,
            origin: (*x, *y, i32::from(*z)),
            radius: *r as i32,
        };
        self.check_field_tool(actor, &job)?;
        Ok(job)
    }

    fn check_field_tool(&mut self, actor: i16, job: &Job) -> Result<(), &'static str> {
        let (x, y, _) = job.origin;
        if !(1..=3).contains(&job.radius)
            || x.checked_add(job.radius).is_none()
            || y.checked_add(job.radius).is_none()
            || self.dead.contains(&actor)
            || self.pending_player_deaths.contains_key(&actor)
            || self.seated_position(actor).is_some()
            || !self.hands.get(&actor).is_some_and(|h| h.0 == job.tool)
            || !job
                .squares()
                .any(|at| self.can_reach_ignition_tile(actor, at))
            || !job
                .squares()
                .all(|at| self.services.house_container_allowed(actor, &floor(at)))
        {
            return Err("field tool area inaccessible");
        }
        let item = self
            .own_inventory_item(
                actor,
                &ContainerId::PlayerInventory { player: actor },
                job.tool,
            )
            .ok_or("missing field tool")?;
        let tag = if job.scythe {
            "base:scythe"
        } else {
            "base:takedung"
        };
        if item.condition() == Some(0)
            || !self
                .inventory
                .catalog()
                .info(item.registry_id())
                .is_some_and(|info| {
                    let tags = &info.script.tags;
                    tags.iter().any(|t| t == tag)
                        && !(job.scythe
                            && job.radius > 1
                            && tags.iter().any(|t| t == "base:handscythe"))
                })
        {
            return Err("invalid field tool");
        }
        Ok(())
    }

    pub(in crate::game) fn finish_field_action(
        &mut self,
        actor: i16,
        job: Job,
    ) -> Result<(), Reject> {
        self.check_field_tool(actor, &job)
            .map_err(Reject::Unsupported)?;
        if job.scythe {
            // Complete each square in stock order. Adjacent squares share the
            // same regrowth record, and a later square can overflow the bag.
            let result = job.squares().try_for_each(|at| self.mow_square(actor, at));
            self.sync_carry_change(actor);
            return result;
        }
        let root = ContainerId::PlayerInventory { player: actor };
        let mut edits = Vec::new();
        let mut batches = Vec::new();
        for at in job.squares() {
            let source = floor(at);
            let mut items = Vec::new();
            for record in self.inventory.items_in(&source)? {
                if self
                    .inventory
                    .catalog()
                    .info(record.registry_id())
                    .is_some_and(|info| info.script.food.is_dung)
                {
                    edits.push(ItemEdit {
                        container: source.clone(),
                        remove: Some(record.id()),
                        insert: None,
                    });
                    edits.push(ItemEdit {
                        container: root.clone(),
                        remove: None,
                        insert: Some(record.clone()),
                    });
                    items.push(record);
                }
            }
            batches.push(items);
        }
        if edits.is_empty() {
            return Err(Reject::NotInSource);
        }
        self.inventory.apply_item_edits(&edits, Vec::new())?;
        for items in batches {
            self.push(
                Target::Player(actor),
                PacketType::AddInventoryItemToContainer,
                inventory::encode_add_items(&root, &items),
            );
        }
        self.push(Target::Near, PacketType::ClientCommand, job.notice());
        self.sync_carry_change(actor);
        Ok(())
    }

    fn mow_square(&mut self, actor: i16, at: At) -> Result<(), Reject> {
        let mut records = Vec::new();
        let mut edits = Vec::new();
        if !self.uncut_grass(at) {
            return self
                .commit_mown_square(actor, at, edits, records)
                .map_err(Reject::Unsupported);
        }
        let cut = self
            .stage_grazing(at, &mut records)
            .ok_or(Reject::NotOnTheFloor)?;
        let root = ContainerId::PlayerInventory { player: actor };
        let mut rng = self.bite_rng.clone();
        let mut items = Vec::new();
        let mut drops = Vec::new();
        let registry = self
            .inventory
            .catalog()
            .lookup("Base.GrassTuft")
            .ok_or(Reject::Unsupported("missing grass tuft"))?;
        let (_, _, mut weight) = self.player_carry_sample(actor).ok_or(Reject::NotInSource)?;
        let capacity = self
            .inventory
            .player_inventory_capacity(actor)
            .ok_or(Reject::NotInSource)? as f32;
        let unlimited = self.player_unlimited_carry(actor);
        for _ in 0..(3 + rng.below(4)) {
            let id = self.inventory.allocate_container_id();
            let item = self
                .inventory
                .build_item(registry, id)
                .ok_or(Reject::Unsupported("invalid grass tuft"))?;
            let mass = self.inventory.catalog().weight(&item);
            if !unlimited && (weight * 100.).round() / 100. + mass > capacity {
                drops.push(item);
            } else {
                weight += mass;
                edits.push(ItemEdit {
                    container: root.clone(),
                    remove: None,
                    insert: Some(item.clone()),
                });
                items.push(item);
            }
        }
        let first = if drops.is_empty() {
            0
        } else {
            let count = self.site(at).ok_or(Reject::NotOnTheFloor)?.authored_len()
                + self.object_rows(at).len();
            let left = count
                .checked_sub(cut.floor.removed_count())
                .ok_or(Reject::NotOnTheFloor)?;
            self.append_topology_drops(at, left, &drops, &mut edits)
                .map_err(Reject::Unsupported)?
        };
        self.commit_mown_square(actor, at, edits, records)
            .map_err(Reject::Unsupported)?;
        self.bite_rng = rng;
        self.finish_grazing(at, cut);
        let (x, y, z) = at;
        let notice = Command {
            slot: 0,
            module: "square".into(),
            verb: "removeGrass".into(),
            args: [("x", x), ("y", y), ("z", z)]
                .into_iter()
                .map(|(key, n)| (Value::Text(key.into()), Value::Number(n.into())))
                .collect(),
        };
        self.announce_m8_square(at, PacketType::ClientCommand, notice.encode_server());
        self.tell_topology_drops(at, first, drops);
        if !items.is_empty() {
            self.push(
                Target::Player(actor),
                PacketType::AddInventoryItemToContainer,
                inventory::encode_add_items(&root, &items),
            );
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::fixtures::store_with_failure_injection;
    use nec_persist::MemoryStore;

    #[test]
    fn rake_preserves_world_item_ids_and_filters_the_complete_area_atomically() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let (store, fail) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 42));
        game.set_world(data.world.clone());
        game.prepare_character(1, "keeper", 0, &[], &[], &[])
            .unwrap();
        game.slots.insert(1, 0);
        let pos = (10702.5, 9252.5, 0.0);
        assert!(game.player_ready(1, pos));
        let root = ContainerId::PlayerInventory { player: 1 };
        let center = floor((10702, 9252, 0));
        let edge = floor((10703, 9253, 0));
        let beyond = floor((10704, 9253, 0));
        let rake = 1196264764;
        for (src, id, name) in [
            (&root, rake, "Base.Rake"),
            (&center, 10, "Base.Dung_Cow"),
            (&center, 11, "Base.Stone2"),
            (&edge, 12, "Base.Dung_Chicken"),
            (&beyond, 13, "Base.Dung_Cow"),
        ] {
            let reg = game.inventory.catalog().lookup(name).unwrap();
            let it = game.inventory.build_item(reg, id).unwrap();
            game.inventory.insert_item(src, it).unwrap();
        }
        // Native rakeFast request, stock42 frame 92, connection slot zero.
        let hex="0e010000000c49535069636b757044756e67000000000004010009636861726163746572080000000100046974656d06070000474d8d3c01000273710d000029cd0000242300010006726164697573024008000000000000";
        let wire: Vec<_> = (0..hex.len())
            .step_by(2)
            .map(|p| u8::from_str_radix(&hex[p..p + 2], 16).unwrap())
            .collect();
        let req = timed_action::NetTimedAction::decode(&wire)
            .unwrap()
            .request
            .unwrap();
        assert!(game.prepare_field_action(1, &req).is_err());
        game.hands.insert(1, (rake, rake));
        let job = game.prepare_field_action(1, &req).unwrap();
        assert_eq!(job.radius, 3);
        assert!(game.prepare_field_action(2, &req).is_err());
        for r in [0., 1.5, 4., f64::NAN] {
            let mut bad = req.clone();
            let n = bad.arguments.len();
            bad.arguments[n - 8..].copy_from_slice(&r.to_be_bytes());
            assert!(game.prepare_field_action(1, &bad).is_err());
        }
        game.outbox.clear();
        game.positions.insert(1, (10710.5, 9252.5, 0.0));
        assert!(game.finish_field_action(1, job.clone()).is_err());
        game.positions.insert(1, pos);
        game.hands.remove(&1);
        assert!(game.finish_field_action(1, job.clone()).is_err());
        game.hands.insert(1, (rake, rake));
        fail();
        assert!(game.finish_field_action(1, job.clone()).is_err());
        assert!(game.outbox.is_empty());
        assert_eq!(game.inventory.items_in(&center).unwrap().len(), 2);
        assert_eq!(game.inventory.items_in(&edge).unwrap().len(), 1);
        game.finish_field_action(1, job.clone()).unwrap();
        assert_eq!(
            game.outbox
                .iter()
                .filter(|p| p.kind == PacketType::AddInventoryItemToContainer)
                .count(),
            9
        );
        assert!(game
            .outbox
            .iter()
            .any(|p| p.kind == PacketType::ClientCommand
                && p.target == Target::Near
                && p.payload == job.notice()));
        assert!(game.finish_field_action(1, job).is_err());
        let remaining = game.inventory.items_in(&center).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id(), 11);
        assert!(game.inventory.items_in(&edge).unwrap().is_empty());
        assert_eq!(game.inventory.items_in(&beyond).unwrap()[0].id(), 13);
        let items = game.inventory.items_in(&root).unwrap();
        for id in [10, 12] {
            assert_eq!(items.iter().filter(|i| i.id() == id).count(), 1);
        }
    }

    #[test]
    fn native_scythe_commits_each_cut_once_and_overflow_stays_on_its_square() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let (store, fail) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 42));
        game.set_world(data.world.clone());
        game.prepare_character(1, "keeper", 0, &[], &[], &[])
            .unwrap();
        game.slots.insert(1, 0);
        let pos = (10702.5, 9252.5, 0.0);
        assert!(game.player_ready(1, pos));
        let root = ContainerId::PlayerInventory { player: 1 };

        let at = (10702, 9252, 0);
        let id = 456563679;
        let tool = game.inventory.catalog().lookup("Base.HandScythe").unwrap();
        let it = game.inventory.build_item(tool, id).unwrap();
        game.inventory.insert_item(&root, it).unwrap();
        game.hands.insert(1, (id, -1));
        // stock43 handCut frame 151
        let hex = "02010000000a49535363797468696e67000000000004010009636861726163746572080000000100046974656d060700001b369bdf01000273710d000029ce0000242400010006726164697573023ff0000000000000";
        let wire: Vec<_> = (0..hex.len())
            .step_by(2)
            .map(|p| u8::from_str_radix(&hex[p..p + 2], 16).unwrap())
            .collect();
        let req = timed_action::NetTimedAction::decode(&wire)
            .unwrap()
            .request
            .unwrap();

        let job = game.prepare_field_action(1, &req).unwrap();
        assert_eq!(job.origin, at);
        assert!(job.scythe);
        assert!(game.prepare_field_action(2, &req).is_err());
        let mut wide = job.clone();
        wide.radius = 3;
        assert!(game.finish_field_action(1, wide).is_err());
        let tuft = game.inventory.catalog().lookup("Base.GrassTuft").unwrap();
        let count = |game: &mut Game, source: &ContainerId| {
            game.inventory
                .items_in(source)
                .unwrap()
                .iter()
                .filter(|item| item.registry_id() == tuft)
                .count()
        };
        assert!(game.uncut_grass(at));
        game.outbox.clear();
        fail();
        assert!(game.finish_field_action(1, job.clone()).is_err());
        assert_eq!(count(&mut game, &root), 0);
        assert!(game.uncut_grass(at));
        assert!(!game.outbox.iter().any(|p| matches!(
            p.kind,
            PacketType::AddInventoryItemToContainer
                | PacketType::UpdateItemSprite
                | PacketType::ClientCommand
        )));
        game.finish_field_action(1, job.clone()).unwrap();
        let n = count(&mut game, &root);
        assert!((3..=6).contains(&n));
        game.load_pasture().unwrap();
        assert!(!game.uncut_grass(at));
        game.finish_field_action(1, job).unwrap();
        assert_eq!(count(&mut game, &root), n);
        for id in [21, 22] {
            let heavy = game.inventory.catalog().lookup("Base.LargeStone").unwrap();
            let it = game.inventory.build_item(heavy, id).unwrap();
            game.inventory.insert_item(&root, it).unwrap();
        }
        let other = (10702, 9253, 0);
        assert!(game.uncut_grass(other));
        game.finish_field_action(
            1,
            Job {
                tool: id,
                scythe: true,
                origin: other,
                radius: 1,
            },
        )
        .unwrap();
        assert_eq!(count(&mut game, &root), n);
        assert!((3..=6).contains(&count(&mut game, &floor(other))));
        assert_eq!(count(&mut game, &floor(at)), 0);
        game.load_pasture().unwrap();
        assert!(!game.uncut_grass(at) && !game.uncut_grass(other));
    }
}
