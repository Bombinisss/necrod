//! ISConsolidateDrainable. The client queues each pair in Merge All separately.
use super::{ContainerId, Game, ItemEdit, ItemRecord, ItemRef, Reject, consumption, refused};
use nec_proto::timed_action::{self, Argument, DURATION_UNIT_MS, TimedRequest};

const UNITS: u64 = 90;
pub(in crate::game) const DURATION: i64 = UNITS as i64 * DURATION_UNIT_MS;

#[derive(Debug, Clone, PartialEq)]
pub(in crate::game) struct Job {
    from: ItemRef,
    into: ItemRef,
    registry: i16,
    initial: [i32; 2],
    amount: i32,
    moved: i32,
    start: u64,
    duration: u64,
}

impl Job {
    pub(in crate::game) fn start(&mut self, now: u64, duration: i64) -> u64 {
        self.start = now;
        self.duration = duration.max(1) as u64;
        // serverStart passes getDuration() as milliseconds to the emulator.
        // For a one-unit action publish the final pair together at completion.
        self.duration.min(UNITS)
    }
}

fn uses(item: &ItemRecord) -> i32 {
    item.base_fields().and_then(|b| b.uses).unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::fixtures::store_with_failure_injection;
    use nec_proto::{services::put_utf, timed_action::NetTimedAction};

    const ROOT: ContainerId = ContainerId::PlayerInventory { player: 1 };

    fn fixture() -> (Game, impl Fn()) {
        let assets = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let (store, fail) = store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 42));
        game.prepare_character(1, "merge", 0, &[], &[], &[])
            .unwrap();
        game.player_ready(1, (10752.5, 9410.5, 0.0));
        (game, fail)
    }

    fn give(game: &mut Game, name: &str, id: i32, count: i32) {
        let reg = game.inventory.catalog().lookup(name).unwrap();
        let item = game
            .inventory
            .build_item(reg, id)
            .unwrap()
            .with_uses(count)
            .unwrap();
        game.inventory.insert_item(&ROOT, item).unwrap();
    }

    fn request(from: i32, into: i32, owner: i16) -> Vec<u8> {
        let mut bytes = vec![1, 1, 0, 0];
        put_utf(&mut bytes, "ISConsolidateDrainable");
        put_utf(&mut bytes, "");
        bytes.extend([0, 0, 0, 4, 1]);
        put_utf(&mut bytes, "character");
        bytes.extend([8, 0, 0, 0]);
        for (name, id) in [("drainable", from), ("intoItem", into)] {
            bytes.push(1);
            put_utf(&mut bytes, name);
            bytes.push(6);
            bytes.extend(ContainerId::PlayerInventory { player: owner }.encode());
            bytes.extend(id.to_be_bytes());
        }
        bytes.push(1);
        put_utf(&mut bytes, "otherItems");
        bytes.push(27);
        bytes
    }

    fn prepare(game: &mut Game, from: i32, into: i32, owner: i16) -> Result<Job, &'static str> {
        let action = NetTimedAction::decode(&request(from, into, owner)).unwrap();
        game.prepare_consolidation(1, &action.request.unwrap())
    }

    fn count(game: &mut Game, id: i32) -> Option<i32> {
        game.inventory
            .items_in(&ROOT)
            .unwrap()
            .iter()
            .find(|it| it.id() == id)
            .map(uses)
    }

    #[test]
    fn delayed_instant_merge_is_atomic_capped_and_not_replayed() {
        let (mut game, fail) = fixture();
        give(&mut game, "Base.PillsVitamins", 101, 4);
        give(&mut game, "Base.PillsVitamins", 102, 4);
        let mut job = prepare(&mut game, 101, 102, 0).unwrap();
        assert_eq!(job.start(100, 20), 20);
        fail();
        assert!(matches!(
            game.advance_consolidation(1, &mut job, 162),
            Err(Reject::Storage(_))
        ));
        assert_eq!(
            (count(&mut game, 101), count(&mut game, 102)),
            (Some(4), Some(4))
        );
        assert_eq!(job.moved, 0);
        for now in [262, 362] {
            assert_eq!(game.advance_consolidation(1, &mut job, now).unwrap(), None);
            assert_eq!(
                (count(&mut game, 101), count(&mut game, 102)),
                (Some(3), Some(5))
            );
        }
        assert!(prepare(&mut game, 101, 102, 0).is_err());
    }

    #[test]
    fn ordinary_merge_cancels_with_committed_progress_and_rejects_stale_pairs() {
        let (mut game, _) = fixture();
        give(&mut game, "Base.PillsVitamins", 101, 5);
        give(&mut game, "Base.PillsVitamins", 102, 1);
        give(&mut game, "Base.BathTowel", 103, 1);
        give(&mut game, "Base.BathTowel", 104, 2);
        assert!(prepare(&mut game, 103, 104, 0).is_err());
        assert!(prepare(&mut game, 101, 103, 0).is_err());
        assert!(prepare(&mut game, 102, 102, 0).is_err());
        assert!(prepare(&mut game, 101, 102, 8).is_err());
        let mut stale = prepare(&mut game, 101, 102, 0).unwrap();
        stale.start(0, DURATION);
        game.on_net_timed_action("127.0.0.1:23456".parse().unwrap(), 1, &request(101, 102, 0));
        let first = game.timed[0].due_ms;
        game.finish_after_animals(first + 810);
        assert_eq!(
            (count(&mut game, 101), count(&mut game, 102)),
            (Some(3), Some(3))
        );
        game.stop_timed_actions(1, Some(1));
        game.finish_after_animals(first + 2000);
        assert!(game.advance_consolidation(1, &mut stale, 3000).is_err());
        assert_eq!(
            (count(&mut game, 101), count(&mut game, 102)),
            (Some(3), Some(3))
        );
    }

    #[test]
    fn empty_merge_sources_obey_replace_and_remove_rules() {
        let (mut game, _) = fixture();
        for (id, name) in [
            (101, "Base.PillsVitamins"),
            (103, "Base.CigarettePack"),
            (105, "Base.Sandbag"),
        ] {
            give(&mut game, name, id, 1);
            give(&mut game, name, id + 1, 1);
            game.complete_equip(1, id, true, false).unwrap();
            let mut job = prepare(&mut game, id, id + 1, 0).unwrap();
            job.start(0, 20);
            game.advance_consolidation(1, &mut job, 20).unwrap();
            assert_eq!(count(&mut game, id + 1), Some(2));
            let hand = game.hands[&1].0;
            match id {
                101 | 103 => {
                    assert_eq!(count(&mut game, id), None);
                    assert_eq!(hand, -1);
                }
                _ => {
                    assert_eq!(count(&mut game, id), None);
                    let empty = game
                        .inventory
                        .catalog()
                        .lookup("Base.EmptySandbag")
                        .unwrap();
                    let items = game.inventory.items_in(&ROOT).unwrap();
                    let replacements: Vec<_> =
                        items.iter().filter(|i| i.registry_id() == empty).collect();
                    assert_eq!(replacements.len(), 1);
                    assert_eq!(replacements[0].id(), hand);
                }
            }
        }
    }
}

impl Game {
    pub(in crate::game) fn prepare_consolidation(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args = timed_action::arguments(&request.arguments).map_err(|_| "invalid merge")?;
        if !matches!(Argument::named(&args, "character"), Some(Argument::Player(id, 0)) if self.wire_player_is(actor, *id))
            || self.dead.contains(&actor)
            || !self.bodies.contains_key(&actor)
        {
            return Err("wrong merge actor");
        }
        let owned = |name| {
            let Some(Argument::Item(container, id)) = Argument::named(&args, name) else {
                return Err("missing merge item");
            };
            let mut container = container.clone();
            self.resolve_container_player(actor, &mut container);
            if container != (ContainerId::PlayerInventory { player: actor }) {
                return Err("merge requires both items in main inventory");
            }
            Ok(ItemRef { container, id: *id })
        };
        let from = owned("drainable")?;
        let into = owned("intoItem")?;
        let source = self.lookup_medical_item(&from).ok_or("missing source")?;
        let target = self
            .lookup_medical_item(&into)
            .ok_or("missing destination")?;
        let registry = source.registry_id();
        let info = self
            .inventory
            .catalog()
            .info(registry)
            .ok_or("unknown merge item")?;
        if from == into
            || registry != target.registry_id()
            || info.script.kind != "drainable"
            || info.script.cannot_consolidate
        {
            return Err("incompatible merge items");
        }
        let capacity = nec_game::item_build::full_uses(info.script.use_delta);
        let initial = [uses(&source), uses(&target)];
        if !(1..=capacity).contains(&initial[0]) || !(0..capacity).contains(&initial[1]) {
            return Err("invalid merge quantities");
        }
        Ok(Job {
            from,
            into,
            registry,
            initial,
            amount: initial[0].min(capacity - initial[1]),
            moved: 0,
            start: 0,
            duration: 0,
        })
    }

    pub(in crate::game) fn advance_consolidation(
        &mut self,
        actor: i16,
        job: &mut Job,
        now: u64,
    ) -> Result<Option<u64>, Reject> {
        if self.dead.contains(&actor) || !self.bodies.contains_key(&actor) {
            return Err(refused("inactive merge actor"));
        }
        let elapsed = now.saturating_sub(job.start).min(job.duration);
        let remaining = job.duration - elapsed;
        // Stock's getProgress can exceed 1 on a late server frame. Round a
        // single bounded transfer instead of independently rounding two sides.
        let moved = (f64::from(job.amount) * elapsed as f64 / job.duration as f64).round() as i32;
        if moved > job.moved {
            let source = self
                .lookup_medical_item(&job.from)
                .ok_or(Reject::NotInSource)?;
            let target = self
                .lookup_medical_item(&job.into)
                .ok_or(Reject::NotInSource)?;
            if source.registry_id() != job.registry
                || target.registry_id() != job.registry
                || uses(&source) != job.initial[0] - job.moved
                || uses(&target) != job.initial[1] + job.moved
            {
                return Err(refused("merge inventory changed"));
            }
            let catalog = self.inventory.catalog();
            let info = catalog.info(job.registry).ok_or(Reject::NotInSource)?;
            let script = &info.script;
            let updated = catalog
                .with_item_uses(&target, job.initial[1] + moved)
                .ok_or_else(|| refused("invalid merge destination"))?;
            let left = job.initial[0] - moved;
            let insert = if let (0, Some(name)) = (left, &script.replace_on_deplete) {
                let name = if name.contains('.') {
                    name.clone()
                } else {
                    let (module, _) = info.full_type.rsplit_once('.').ok_or(Reject::NotInSource)?;
                    format!("{module}.{name}")
                };
                self.give_medical_item(actor, &name)?.insert
            } else if left > 0 || script.keep_on_deplete {
                Some(
                    catalog
                        .with_item_uses(&source, left)
                        .ok_or_else(|| refused("invalid merge source"))?,
                )
            } else {
                None
            };
            let edits = [
                consumption::edited(job.into.clone(), updated),
                ItemEdit {
                    container: job.from.container.clone(),
                    remove: Some(job.from.id),
                    insert,
                },
            ];
            let hands = self.hands_after_edits(actor, &edits);
            let mut writes = Vec::new();
            if self.hands.get(&actor).copied().unwrap_or((-1, -1)) != hands {
                let profile = self
                    .profile_write_with_hands(actor, &self.bodies[&actor], hands)
                    .ok_or_else(|| refused("missing merge actor profile"))?;
                writes.push(profile);
            }
            let committed = self.inventory.commit_item_edits(&edits, writes)?;
            job.moved = moved;
            self.send_medical_edits(actor, committed);
            self.publish_edited_hands(actor, hands);
        }
        Ok((remaining > 0).then_some(remaining.min(UNITS)))
    }
}
