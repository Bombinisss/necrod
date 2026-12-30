//! Native garment menu padding, repair and patch recovery.
use super::*;
use nec_proto::{
    classes::ClothingPatch,
    timed_action::{self, Argument, TimedRequest},
};

const FABRICS: [(&str, &str, i16, i16); 3] = [
    ("Base.RippedSheets", "Cotton", 5, 0),
    ("Base.DenimStrips", "Denim", 10, 5),
    ("Base.LeatherStrips", "Leather", 20, 10),
];

#[derive(Clone, Debug, PartialEq)]
pub(in crate::game) struct Job {
    garment: i32,
    part: u8,
    needle: i32,
    supplies: Option<(i32, i32)>,
    pub(in crate::game) duration: i64,
}

struct Work {
    garment: ItemRecord,
    visual: ItemVisual,
    tail: ClothingTail,
    material: usize,
    thread: Option<ItemRecord>,
}

fn covered(script: &ItemScript, index: usize) -> bool {
    match Part::ALL.get(index) {
        Some(part) => covers(script, *part),
        None => index == 17 && script.blood_location.iter().any(|kind| covers_back(kind)),
    }
}

impl Work {
    fn alter(&mut self, script: &ItemScript, index: usize, level: u8) -> Option<()> {
        let condition = self.garment.condition().unwrap_or(script.condition_max);
        let holes = &mut self.visual.arrays[2];
        let torn = holes.get(index).copied().unwrap_or(0) != 0;
        if self.thread.is_some() {
            let (_, name, scratch, bite) = FABRICS[self.material];
            let loss = loss_per_hole(script);
            if torn {
                holes[index] = 0;
                if level > 7 && script.fabric_type.as_deref() == Some(name) {
                    self.garment
                        .set_condition(condition.saturating_add(loss).min(script.condition_max))?;
                    self.garment.set_visual(&self.visual)?;
                    return Some(());
                }
            }
            let level = level.max(1);
            let gain = if torn {
                let penalty = match level {
                    1..=2 => 2,
                    3..=5 => 1,
                    _ => 0,
                };
                let gain = loss.saturating_sub(penalty).max(1);
                self.garment
                    .set_condition(condition.saturating_add(gain).min(script.condition_max))?;
                gain
            } else {
                0
            };
            let marks = &mut self.visual.arrays[3 + self.material];
            marks.resize(marks.len().max(18), 0);
            marks[index] = u8::MAX;
            let defense = |max: i16| {
                if max == 0 {
                    0
                } else {
                    (max * i16::from(level) / 10).max(1) as i8
                }
            };
            self.tail.patches.get_or_insert_with(Vec::new).push((
                index as i8,
                ClothingPatch {
                    tailor_level: level as i8,
                    fabric_type: self.material as i8 + 1,
                    scratch_defense: defense(scratch),
                    bite_defense: defense(bite),
                    has_hole: torn,
                    condition_gain: i16::from(gain),
                },
            ));
        } else {
            let patches = self.tail.patches.as_mut()?;
            let at = patches.iter().position(|(i, _)| *i as usize == index)?;
            let (_, patch) = patches.remove(at);
            if patches.is_empty() {
                self.tail.patches = None;
            }
            if patch.has_hole {
                holes.resize(holes.len().max(18), 0);
                holes[index] = u8::MAX;
                self.garment.set_condition(
                    condition.saturating_sub(u8::try_from(patch.condition_gain).ok()?),
                )?;
            }
            for marks in &mut self.visual.arrays[3..=5] {
                if let Some(mark) = marks.get_mut(index) {
                    *mark = 0;
                }
            }
        }
        self.garment.set_clothing_tail(&self.tail)?;
        self.garment.set_visual(&self.visual)
    }
}

impl Game {
    pub(in crate::game) fn prepare_tailoring(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args = timed_action::arguments(&request.arguments)
            .map_err(|_| "invalid tailoring arguments")?;
        let arg = |key| Argument::named(&args, key);
        let (Some(Argument::Player(id, 0)), Some(Argument::BloodPart(part))) =
            (arg("character"), arg("part"))
        else {
            return Err("missing tailoring actor or part");
        };
        if !self.wire_player_is(actor, *id) {
            return Err("wrong tailoring actor");
        }
        let item = |key| match arg(key) {
            Some(Argument::Item(ContainerId::PlayerInventory { player }, id))
                if self.wire_player_is(actor, *player) =>
            {
                Ok(*id)
            }
            _ => Err("expected personal tailoring item"),
        };
        let level = self
            .bodies
            .get(&actor)
            .ok_or("missing tailor")?
            .condition
            .skill_level("Tailoring");
        let job = Job {
            garment: item("clothing")?,
            needle: item("needle")?,
            part: *part,
            supplies: match request.kind.as_str() {
                "ISRepairClothing" => Some((item("fabric")?, item("thread")?)),
                "ISRemovePatch" => None,
                _ => return Err("unknown tailoring action"),
            },
            duration: (150 - 6 * i64::from(level)) * timed_action::DURATION_UNIT_MS,
        };
        self.tailoring_work(actor, &job)?;
        Ok(job)
    }

    fn tailoring_work(&mut self, actor: i16, job: &Job) -> Result<Work, &'static str> {
        if self.dead.contains(&actor) || self.pending_player_deaths.contains_key(&actor) {
            return Err("tailor unavailable");
        }
        let root = ContainerId::PlayerInventory { player: actor };
        let items = self
            .inventory
            .items_in(&root)
            .map_err(|_| "missing tailoring inventory")?;
        let catalog = self.inventory.catalog();
        let mut used = BTreeSet::new();
        let mut get = |id| {
            if !used.insert(id) {
                return Err("duplicate tailoring item");
            }
            let item = items
                .iter()
                .find(|it| it.id() == id)
                .ok_or("missing tailoring item")?;
            let info = catalog
                .info(item.registry_id())
                .ok_or("unknown tailoring item")?;
            Ok((item, info))
        };
        let (_, needle) = get(job.needle)?;
        if !needle
            .script
            .tags
            .iter()
            .any(|tag| tag == "base:sewingneedle")
        {
            return Err("invalid sewing needle");
        }
        let (garment, info) = get(job.garment)?;
        let script = &info.script;
        if script.fabric_type.is_none() || !covered(script, job.part as usize) {
            return Err("invalid garment coverage");
        }
        let tail = clothing(garment, script).ok_or("invalid garment")?;
        let visual = wear_visual(garment, info).ok_or("missing garment visual")?;
        let existing = tail
            .patches
            .iter()
            .flatten()
            .find(|(i, _)| *i == job.part as i8);
        let (material, thread) = match (job.supplies, existing) {
            (Some((fabric, thread)), None) => {
                let (_, fabric) = get(fabric)?;
                let material = FABRICS
                    .iter()
                    .position(|(name, ..)| fabric.full_type.eq_ignore_ascii_case(name))
                    .ok_or("invalid patch material")?;
                let (spool, thread) = get(thread)?;
                if !thread.script.tags.iter().any(|tag| tag == "base:thread")
                    || spool.base_fields().and_then(|f| f.uses).unwrap_or(1) < 1
                {
                    return Err("invalid thread");
                }
                (material, Some(spool.clone()))
            }
            (None, Some((_, patch))) if (1..=3).contains(&patch.fabric_type) => {
                ((patch.fabric_type - 1) as usize, None)
            }
            _ => return Err("unexpected patch state"),
        };
        Ok(Work {
            garment: garment.clone(),
            visual,
            tail,
            material,
            thread,
        })
    }

    pub(in crate::game) fn finish_tailoring(&mut self, actor: i16, job: Job) -> Result<(), Reject> {
        let mut work = self
            .tailoring_work(actor, &job)
            .map_err(Reject::Unsupported)?;
        let mut body = self
            .bodies
            .get(&actor)
            .cloned()
            .ok_or(Reject::Unsupported("missing tailor"))?;
        let level = body.condition.skill_level("Tailoring");
        let root = ContainerId::PlayerInventory { player: actor };
        let edit = |remove, insert| ItemEdit {
            container: root.clone(),
            remove,
            insert,
        };
        let catalog = self.inventory.catalog();
        let script = &catalog.info(work.garment.registry_id()).unwrap().script;
        work.alter(script, job.part as usize, level)
            .ok_or(Reject::Unsupported("cannot alter garment"))?;
        let worn = self
            .worn_garments
            .get(&actor)
            .is_some_and(|items| items.iter().any(|g| g.item_id == job.garment));
        let mut fields = Vec::new();
        if !worn {
            fields.push(
                work.garment
                    .clothing_field_sync(
                        actor,
                        &root,
                        &work.tail,
                        script.condition_max,
                        script.weight,
                    )
                    .ok_or(Reject::Unsupported("cannot sync garment"))?,
            );
        }
        let mut edits = vec![edit(Some(job.garment), Some(work.garment))];
        let mut rng = self.craft_wear_rng.clone();
        let earn = if let (Some((fabric, thread)), Some(spool)) = (job.supplies, work.thread) {
            edits.push(edit(Some(fabric), None));
            let left = spool.base_fields().and_then(|f| f.uses).unwrap_or(1) - 1;
            let next = if left > 0 {
                let updated = catalog
                    .with_item_uses(&spool, left)
                    .ok_or(Reject::Unsupported("cannot consume thread"))?;
                let script = &catalog.info(updated.registry_id()).unwrap().script;
                fields.push(
                    updated
                        .base_field_sync(actor, &root, script.condition_max, script.weight)
                        .ok_or(Reject::Unsupported("cannot sync thread"))?,
                );
                Some(updated)
            } else {
                None
            };
            edits.push(edit(Some(thread), next));
            true
        } else if rng.below(100) < 10 + 5 * u32::from(level) {
            let reg = catalog
                .lookup(FABRICS[work.material].0)
                .ok_or(Reject::Unsupported("unknown recovered fabric"))?;
            let id = self.inventory.allocate_container_id();
            let recovered = self
                .inventory
                .build_item(reg, id)
                .ok_or(Reject::Unsupported("cannot recover fabric"))?;
            edits.push(edit(None, Some(recovered)));
            true
        } else {
            false
        };
        let mut records = Vec::new();
        if earn {
            self.award_xp(actor, &mut body.condition, "Tailoring", 2.);
            records.push(
                self.profile_write(actor, &body)
                    .ok_or(Reject::Unsupported("missing tailoring profile"))?,
            );
        }
        self.inventory.apply_item_edits(&edits, records)?;
        self.craft_wear_rng = rng;
        edits.retain(|e| e.remove.is_none() || e.insert.is_none());
        self.publish_item_edits(actor, edits);
        for packet in fields {
            self.push(Target::Player(actor), PacketType::SyncItemFields, packet);
        }
        if worn {
            if let Some(armor) = Armor::read(self, actor) {
                armor.publish_visuals(self, actor, false);
            }
        }
        if earn {
            let xp = body.condition.player_xp(actor);
            self.bodies.insert(actor, body);
            self.push(Target::Player(actor), PacketType::PlayerXp, xp);
        }
        self.sync_carry_change(actor);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::fixtures::store_with_failure_injection;
    use nec_persist::MemoryStore;

    fn native(hex: &str) -> TimedRequest {
        let wire: Vec<_> = (0..hex.len())
            .step_by(2)
            .map(|p| u8::from_str_radix(&hex[p..p + 2], 16).unwrap())
            .collect();
        timed_action::NetTimedAction::decode(&wire)
            .unwrap()
            .request
            .unwrap()
    }

    #[test]
    fn native_padding_is_atomic_and_recovery_cannot_be_replayed() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let (store, fail) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 42));
        game.prepare_character(1, "tailor", 0, &[], &[], &[])
            .unwrap();
        game.slots.insert(1, 0);
        assert!(game.player_ready(1, (10702.5, 9252.5, 0.0)));
        let root = ContainerId::PlayerInventory { player: 1 };
        let shirt = 0x1ef220a1;
        let needle = 0x51c1a2a4;
        let thread = 0x47db9253;
        let denim = 0x328bfef4;
        let mut insert = |id, name| {
            let reg = game.inventory.catalog().lookup(name).unwrap();
            let it = game.inventory.build_item(reg, id).unwrap();
            game.inventory.insert_item(&root, it).unwrap();
        };
        insert(shirt, "Base.Shirt_Denim");
        insert(needle, "Base.Needle");
        insert(denim, "Base.DenimStrips");
        // Stock 42.23.0 garment menu, stock44 frames 97 and 80.
        let pad = native(concat!(
            "0201000000104953526570616972436c6f7468696e670000000000060100096368617261637465",
            "7208000000010008636c6f7468696e67060700001ef220a1010004706172740f00000006010006",
            "66616272696306070000328bfef40100067468726561640607000047db92530100066e6565646c",
            "650607000051c1a2a4",
        ));
        let undo = native(concat!(
            "03010000000d495352656d6f766550617463680000000000040100096368617261637465720800",
            "0000010008636c6f7468696e67060700001ef220a1010004706172740f000000060100066e6565",
            "646c650607000051c1a2a4",
        ));
        assert!(game.prepare_tailoring(1, &pad).is_err());
        assert!(game.prepare_tailoring(1, &undo).is_err());
        let reg = game.inventory.catalog().lookup("Base.Thread").unwrap();
        game.inventory
            .insert_item(&root, ItemRecord::fresh_drainable(reg, thread, 1))
            .unwrap();
        let job = game.prepare_tailoring(1, &pad).unwrap();
        assert_eq!(job.duration, 3000);
        let mut wrong = pad.clone();
        let at = wrong
            .arguments
            .windows(4)
            .position(|w| w == [8, 0, 0, 0])
            .unwrap();
        wrong.arguments[at + 2] = 7;
        assert!(game.prepare_tailoring(1, &wrong).is_err());
        for invalid in [
            Job {
                part: 16,
                ..job.clone()
            },
            Job {
                needle: denim,
                ..job.clone()
            },
            Job {
                supplies: Some((denim, needle)),
                ..job.clone()
            },
        ] {
            assert!(game.finish_tailoring(1, invalid).is_err());
        }
        let xp = |game: &Game| game.bodies[&1].condition.skill_xp("Tailoring");
        let before = game.inventory.items_in(&root).unwrap();
        game.outbox.clear();
        fail();
        assert!(game.finish_tailoring(1, job.clone()).is_err());
        assert!(game.outbox.is_empty());
        assert_eq!(before, game.inventory.items_in(&root).unwrap());
        assert_eq!(xp(&game), 0.);
        game.finish_tailoring(1, job.clone()).unwrap();
        assert!(game.finish_tailoring(1, job).is_err());
        let items = game.inventory.items_in(&root).unwrap();
        assert!(!items.iter().any(|it| [thread, denim].contains(&it.id())));
        assert!(items.iter().any(|it| it.id() == needle));
        let patched = items.iter().find(|it| it.id() == shirt).unwrap();
        assert_eq!(patched.visual().unwrap().arrays[4][6], 255);
        assert_eq!(
            patched.clothing().unwrap().patches.unwrap()[0]
                .1
                .fabric_type,
            2
        );
        let first = xp(&game);
        assert!(first > 0.);
        let remove = game.prepare_tailoring(1, &undo).unwrap();
        game.craft_wear_rng = (1..1000)
            .map(Rng::new)
            .find(|rng| rng.clone().below(100) < 10)
            .unwrap();
        fail();
        assert!(game.finish_tailoring(1, remove.clone()).is_err());
        assert_eq!(items, game.inventory.items_in(&root).unwrap());
        assert_eq!(xp(&game), first);
        game.finish_tailoring(1, remove.clone()).unwrap();
        assert!(game.finish_tailoring(1, remove).is_err());
        let recovered = game.inventory.items_in(&root).unwrap();
        assert_eq!(recovered.len(), items.len() + 1);
        assert!(!recovered.iter().any(|it| it.id() == denim));
        assert_eq!(
            recovered
                .iter()
                .filter(|it| Some(it.registry_id())
                    == game.inventory.catalog().lookup("Base.DenimStrips"))
                .count(),
            1
        );
        assert_eq!(xp(&game), first * 2.);
    }

    #[test]
    fn holes_restore_by_skill_and_only_matching_expert_repairs_leave_no_patch() {
        let script = ItemScript {
            kind: "clothing".into(),
            condition_max: 60,
            fabric_type: Some("Denim".into()),
            blood_location: vec!["ShirtNoSleeves".into()],
            ..ItemScript::default()
        };
        let loss = loss_per_hole(&script);
        assert!(loss > 2);
        for (lvl, material, penalty, permanent, scratch, bite) in [
            (0, 0, 2, false, 1, 0),
            (3, 1, 1, false, 3, 1),
            (6, 2, 0, false, 12, 6),
            (7, 1, 0, false, 7, 3),
            (8, 1, 0, true, 0, 0),
            (10, 2, 0, false, 20, 10),
        ] {
            let mut work = Work {
                garment: ItemRecord::fresh_clothing(0, 10, &Default::default()),
                tail: ClothingTail::default(),
                visual: ItemVisual {
                    full_type: "Base.Test".into(),
                    clothing_item_name: "Test".into(),
                    ..Default::default()
                },
                material,
                thread: Some(ItemRecord::fresh_drainable(1, 11, 2)),
            };
            work.garment.set_condition(60 - loss).unwrap();
            work.visual.arrays[2] = vec![255; 18];
            work.alter(&script, 6, lvl).unwrap();
            assert_eq!(work.garment.condition(), Some(60 - penalty));
            let visual = work.garment.visual().unwrap();
            assert_eq!(&visual.arrays[2][5..8], &[255, 0, 255]);
            let tail = work.garment.clothing().unwrap();
            assert_eq!(tail.patches.is_none(), permanent);
            if permanent {
                continue;
            }
            let patch = &tail.patches.unwrap()[0].1;
            assert_eq!((patch.scratch_defense, patch.bite_defense), (scratch, bite));
            assert_eq!(patch.condition_gain, i16::from(loss - penalty));
            work.thread = None;
            work.alter(&script, 6, lvl).unwrap();
            assert_eq!(work.garment.condition(), Some(60 - loss));
            assert_eq!(work.garment.visual().unwrap().arrays[2][6], 255);
            assert!(work.garment.clothing().unwrap().patches.is_none());
        }
    }
}
