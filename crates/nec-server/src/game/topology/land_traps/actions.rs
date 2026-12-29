use super::{position_square, At, Form, Game, LandTrap, Target};
use crate::game::{
    animals::trapping::{scale_catch_food, Grant, Release},
    farming::argument_square,
    medical::{consumption::scale_food_remainder, evolved::effective_hunger},
};
use nec_game::{inventory::ItemEdit, loot::Rng};
use nec_persist::StoreWrite;
use nec_proto::{
    inventory::ContainerId,
    item::ItemRecord,
    timed_action::{self, Argument, ItemRef, TimedRequest, DURATION_UNIT_MS},
    PacketType,
};

const BAIT_HUNGER: f32 = 0.05;

#[derive(Clone, Debug, PartialEq)]
pub(in crate::game) struct Job {
    at: At,
    object: i32,
    action: Action,
}

#[derive(Clone, Debug, PartialEq)]
enum Action {
    AddBait(ItemRef),
    RemoveBait,
    RemoveTrap,
    Collect,
}

impl Job {
    pub(in crate::game) fn handles(kind: &str) -> bool {
        matches!(
            kind,
            "ISAddBaitAction" | "ISRemoveBaitAction" | "ISRemoveTrapAction" | "ISCheckTrapAction"
        )
    }

    pub(in crate::game) fn duration(&self) -> i64 {
        let units = if matches!(self.action, Action::RemoveTrap | Action::Collect) {
            40
        } else {
            20
        };
        units * DURATION_UNIT_MS
    }
}

impl Game {
    pub(in crate::game) fn prepare_land_trap_action(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args =
            timed_action::arguments(&request.arguments).map_err(|_| "invalid trap arguments")?;
        let at = Argument::named(&args, "trap")
            .and_then(argument_square)
            .ok_or("missing trap square")?;
        let object = self
            .object_rows(at)
            .iter()
            .find(|row| matches!(row.form, Form::LandTrap(_)))
            .map(|row| row.id)
            .ok_or("trap square is empty")?;
        let action = match request.kind.as_str() {
            "ISAddBaitAction" => {
                let Some(Argument::Item(container, id)) = Argument::named(&args, "bait") else {
                    return Err("missing bait item");
                };
                let mut container = container.clone();
                self.resolve_container_player(actor, &mut container);
                Action::AddBait(ItemRef { container, id: *id })
            }
            "ISRemoveBaitAction" => Action::RemoveBait,
            "ISRemoveTrapAction" => Action::RemoveTrap,
            "ISCheckTrapAction" => Action::Collect,
            _ => return Err("unsupported trap action"),
        };
        let job = Job { at, object, action };
        let (_, _, trap) = self.land_trap_action_site(actor, &job)?;
        match &job.action {
            Action::AddBait(reference) if trap.bait.is_none() && trap.caught.is_none() => {
                self.land_trap_bait(actor, reference)?;
            }
            Action::RemoveTrap if trap.caught.is_none() => (),
            Action::RemoveBait if trap.bait.is_some() => (),
            Action::Collect if trap.caught.is_some() => (),
            _ => return Err("trap bait state changed"),
        }
        Ok(job)
    }

    fn land_trap_action_site(
        &self,
        actor: i16,
        job: &Job,
    ) -> Result<(usize, usize, LandTrap), &'static str> {
        let at = job.at;
        if self.dead.contains(&actor)
            || !self.near_site(actor, at, 2.0)
            || !self.house_interaction_allowed(actor, at.0, at.1)
        {
            return Err("invalid trap access");
        }
        let site = self.site(at).ok_or("missing trap square")?;
        self.object_rows(at)
            .iter()
            .enumerate()
            .find_map(|(offset, row)| {
                let Form::LandTrap(trap) = &row.form else {
                    return None;
                };
                (row.id == job.object).then(|| (offset, site.sprites.len() + offset, trap.clone()))
            })
            .ok_or("trap was removed or replaced")
    }

    fn land_trap_bait(
        &mut self,
        actor: i16,
        reference: &ItemRef,
    ) -> Result<(ItemRecord, String), &'static str> {
        let mut record = self
            .own_inventory_item(actor, &reference.container, reference.id)
            .ok_or("bait is no longer owned")?;
        self.inventory
            .preview_carried_food(&reference.container, &mut record)
            .map_err(|_| "could not sample bait age")?;
        let food = record.food().ok_or("trap bait must be food")?;
        let info = self
            .inventory
            .catalog()
            .info(record.registry_id())
            .ok_or("unknown trap bait")?;
        let edible = effective_hunger(&food) <= -BAIT_HUNGER
            || self.topology.land_traps.baits.contains(&info.full_type);
        if !edible
            || food.cooked
            || food
                .hunger_change
                .is_none_or(|hunger| !hunger.is_finite() || hunger >= 0.0)
            || record
                .item_stats_fields()
                .is_some_and(|fields| !fields.extra_items.is_empty())
        {
            return Err("food is not eligible as trap bait");
        }
        Ok((record, info.full_type.clone()))
    }

    pub(in crate::game) fn finish_land_trap_action(
        &mut self,
        actor: i16,
        job: Job,
    ) -> Result<(), &'static str> {
        let (offset, index, mut trap) = self.land_trap_action_site(actor, &job)?;
        let at = job.at;
        let mut rows = self.objects_on_site(at);
        let mut edits = Vec::new();
        let mut writes = Vec::new();
        let mut updated_body = None;
        let mut animal_grant = None;
        let mut floor_drops = None;
        let mut releases = Vec::new();
        let mut sprite = None;
        let remove = matches!(&job.action, Action::RemoveTrap);
        match job.action {
            Action::AddBait(reference) if trap.bait.is_none() && trap.caught.is_none() => {
                let (record, name) = self.land_trap_bait(actor, &reference)?;
                let mut food = record.food().ok_or("invalid trap bait")?;
                let hunger = food.hunger_change.ok_or("invalid trap bait hunger")?;
                scale_food_remainder(&mut food, 1.0 - (-BAIT_HUNGER / hunger).min(1.0));
                trap.bait = Some(name);
                trap.bait_age = food.age;
                trap.bait_hunger = (hunger - food.hunger_change.unwrap_or_default()).min(0.0);
                trap.last_update = self.world_age / 24.0;
                trap.owner = self
                    .names
                    .get(&actor)
                    .cloned()
                    .ok_or("missing trap owner")?;
                if effective_hunger(&food) > -0.01 {
                    edits.push(
                        self.use_medical_item(reference)
                            .map_err(|_| "could not consume trap bait")?,
                    );
                } else {
                    edits.push(ItemEdit {
                        container: reference.container,
                        remove: Some(reference.id),
                        insert: Some(
                            record
                                .with_food(&food)
                                .ok_or("could not reduce trap bait portion")?,
                        ),
                    });
                }
            }
            Action::RemoveBait if trap.bait.is_some() => {
                trap.discard_bait();
            }
            Action::RemoveTrap if trap.caught.is_none() => {
                let registry = self
                    .inventory
                    .catalog()
                    .lookup(&trap.trap_type)
                    .ok_or("missing trap item script")?;
                let id = self.inventory.allocate_container_id();
                let item = self
                    .inventory
                    .build_item(registry, id)
                    .ok_or("could not return trap item")?;
                edits.push(ItemEdit {
                    container: ContainerId::PlayerInventory { player: actor },
                    remove: None,
                    insert: Some(item),
                });
                rows.remove(offset);
            }
            Action::Collect if trap.caught.is_some() => {
                let (reward, grant, xp) = self.land_trap_reward(actor, at, job.object, &trap)?;
                edits.push(reward);
                animal_grant = grant;
                if self.names.get(&actor) == Some(&trap.owner) {
                    let mut body = self
                        .bodies
                        .get(&actor)
                        .cloned()
                        .ok_or("missing trapper profile")?;
                    self.award_xp(actor, &mut body.condition, "Trapping", xp);
                    updated_body = Some(body);
                }
                floor_drops =
                    self.stage_trap_hand_drops(actor, &mut edits, &mut writes, &mut releases)?;
                trap.clear_catch();
                rows[offset].sprite = trap.open_sprite_id;
                sprite = Some(trap.open_sprite_id);
            }
            _ => return Err("trap bait state changed"),
        }
        if !remove {
            rows[offset].form = Form::LandTrap(trap.clone());
        }
        if let Some(grant) = &mut animal_grant {
            writes.append(&mut grant.writes);
        }
        let grip = animal_grant.as_ref().and_then(|grant| grant.grip);
        let hands = grip.unwrap_or_else(|| self.hands_after_edits(actor, &edits));
        if let Some(body) = &updated_body {
            writes.push(
                self.profile_write_with_hands(actor, body, hands)
                    .ok_or("could not encode trapper profile")?,
            );
        } else if hands != self.hands.get(&actor).copied().unwrap_or((-1, -1)) {
            writes.push(
                self.hand_profile_write(actor, hands)
                    .map_err(|_| "could not encode trapper hands")?,
            );
        }
        self.commit_topology(at, rows, &edits, writes)?;
        for release in releases {
            self.publish_caught_animal_release(release);
        }
        if remove {
            self.tell_topology_removed(at, index);
        } else {
            self.announce_land_trap_state(at, index, &trap, sprite);
        }
        if let Some(body) = updated_body {
            self.push(
                Target::Player(actor),
                PacketType::PlayerXp,
                body.condition.player_xp(actor),
            );
            self.bodies.insert(actor, body);
        }
        if let Some(grant) = animal_grant {
            self.publish_caught_animal(grant);
        }
        if !edits.is_empty() {
            edits.retain(|edit| {
                !matches!(edit.container, ContainerId::Floor { .. })
                    && !edit
                        .insert
                        .as_ref()
                        .zip(grip)
                        .is_some_and(|(item, grip)| item.id() == grip.0)
            });
            self.publish_item_edits(actor, edits);
            if self.set_hotbar_aware_hands(actor, hands) {
                self.send_equip(actor, Target::Near);
            }
            self.sync_carry_change(actor);
        }
        if let Some((square, first, drops)) = floor_drops {
            self.tell_topology_drops(square, first, drops);
        }
        Ok(())
    }

    fn land_trap_reward(
        &mut self,
        actor: i16,
        at: At,
        object: i32,
        trap: &LandTrap,
    ) -> Result<(ItemEdit, Option<Grant>, f32), &'static str> {
        let animal = self
            .topology
            .land_traps
            .animals
            .iter()
            .find(|animal| Some(&animal.kind) == trap.caught.as_ref())
            .cloned()
            .ok_or("unknown trapped animal")?;
        let mut rng = Rng::new(self.zombie_seed ^ object as u64 ^ self.world_age.to_bits());
        if !animal.species.is_empty() {
            let grant =
                self.stage_caught_animal(actor, at, &animal, trap.caught_hours, &mut rng)?;
            let xp = grant.xp;
            return Ok((grant.edit.clone(), Some(grant), xp));
        }
        let id = self.inventory.allocate_container_id();
        let catalog = self.inventory.catalog();
        let registry = catalog
            .lookup(&animal.item)
            .ok_or("unknown trapped food item")?;
        let script = &catalog
            .info(registry)
            .ok_or("missing trapped food weight")?
            .script;
        let record = self
            .inventory
            .build_item(registry, id)
            .ok_or("cannot build trapped food item")?;
        let mut food = record.food().ok_or("trapped food layout missing")?;
        let size = animal.min_size + rng.below(animal.max_size.saturating_sub(animal.min_size));
        let scale = scale_catch_food(&mut food, size);
        // Stock samples Food.getActualWeight() after changing the hunger value,
        // then applies the catch's size modifier a second time to that result.
        let sized = record
            .with_food(&food)
            .ok_or("cannot scale trapped food values")?;
        let weight = catalog
            .food_actual_weight(&sized, script)
            .ok_or("invalid trapped food weight")?;
        let item = sized
            .with_custom_weight(weight * scale)
            .ok_or("cannot scale trapped food item")?;
        let edit = ItemEdit {
            container: ContainerId::PlayerInventory { player: actor },
            remove: None,
            insert: Some(item),
        };
        Ok((edit, None, (size as f32 / 3.0).max(3.0)))
    }

    pub(in crate::game) fn heavy_hand_items(&mut self, actor: i16) -> Vec<ItemRecord> {
        let root = ContainerId::PlayerInventory { player: actor };
        let (primary, secondary) = self.hands.get(&actor).copied().unwrap_or((-1, -1));
        let mut drops = Vec::new();
        for id in [Some(primary), (secondary != primary).then_some(secondary)]
            .into_iter()
            .flatten()
            .filter(|id| *id >= 0)
        {
            let Some(item) = self.own_inventory_item(actor, &root, id) else {
                continue;
            };
            let heavy = self
                .inventory
                .catalog()
                .info(item.registry_id())
                .is_some_and(|info| {
                    matches!(
                        info.full_type.as_str(),
                        "Base.Animal"
                            | "Base.CorpseAnimal"
                            | "Base.CorpseMale"
                            | "Base.CorpseFemale"
                            | "Base.Generator"
                    ) || info.script.tags.iter().any(|tag| tag == "base:heavyitem")
                });
            if heavy {
                drops.push(item);
            }
        }
        drops
    }

    fn stage_trap_hand_drops(
        &mut self,
        actor: i16,
        edits: &mut Vec<ItemEdit>,
        writes: &mut Vec<StoreWrite>,
        releases: &mut Vec<Release>,
    ) -> Result<Option<(At, usize, Vec<ItemRecord>)>, &'static str> {
        let &(x, y, z) = self
            .positions
            .get(&actor)
            .ok_or("missing trapper position")?;
        let square = position_square([x, y, z]).ok_or("invalid trapper position")?;
        let root = ContainerId::PlayerInventory { player: actor };
        let mut drops = Vec::new();
        for item in self.heavy_hand_items(actor) {
            let id = item.id();
            edits.push(ItemEdit {
                container: root.clone(),
                remove: Some(id),
                insert: None,
            });
            if let Some(release) = self.stage_caught_animal_release(actor, square, &item)? {
                writes.push(release.write.clone());
                releases.push(release);
            } else {
                drops.push(item);
            }
        }
        if drops.is_empty() {
            return Ok(None);
        }
        let base = self
            .site(square)
            .ok_or("missing heavy item drop square")?
            .sprites
            .len();
        let first = self.append_topology_drops(
            square,
            base + self.object_rows(square).len(),
            &drops,
            edits,
        )?;
        Ok(Some((square, first, drops)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::topology::land_traps::{BuildJob, Placement};
    use std::path::Path;

    #[test]
    fn hourly_land_trap_updates_preserve_the_catch_and_authored_destruction_drops() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        game.load_topology(Some(&assets)).unwrap();
        game.prepare_character(1, "trapper", 0, &[], &[], &[])
            .unwrap();
        let at = (10654, 10266, 0);
        let position = (10655.5, 10266.5, 0.0);
        game.positions.insert(1, position);
        game.world_age = 2.0;
        let root = ContainerId::PlayerInventory { player: 1 };
        for (id, name) in [(21, "Base.TrapStick"), (22, "Base.Worm")] {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            let item = game.inventory.build_item(registry, id).unwrap();
            game.inventory.insert_item(&root, item).unwrap();
        }
        let open = data
            .world
            .tiles()
            .sprite_id("constructedobjects_01_13")
            .unwrap();
        let closed = data
            .world
            .tiles()
            .sprite_id("constructedobjects_01_12")
            .unwrap();
        game.finish_build(&BuildJob {
            actor: 1,
            id: 1,
            at,
            recipe: String::new(),
            north: false,
            sprite: open,
            open_sprite: None,
            due: 0,
            material_sources: Vec::new(),
            entity_recipe: false,
            land_trap: Some(Placement {
                container: root.clone(),
                item: 21,
                trap_type: "Base.TrapStick".into(),
            }),
        })
        .unwrap();
        let object = game.object_rows(at)[0].id;
        let mut rows = game.objects_on_site(at);
        let Form::LandTrap(trap) = &mut rows[0].form else {
            panic!("expected a land trap")
        };
        trap.zones.insert("TownZone".to_owned());
        game.commit_topology(at, rows, &[], Vec::new()).unwrap();
        game.finish_land_trap_action(
            1,
            Job {
                at,
                object,
                action: Action::AddBait(ItemRef {
                    container: root.clone(),
                    id: 22,
                }),
            },
        )
        .unwrap();
        // The real stick/worm and TownZone probabilities admit a bird at this seed.
        let seed = (0..1000_u64)
            .find(|seed| {
                let make = |hour: u64| Rng::new(seed ^ object as u64 ^ hour.rotate_left(32));
                let mut unloaded = make(4);
                make(3).below(25) != 0 && unloaded.below(100) < 90 && unloaded.below(100) < 30
            })
            .unwrap();
        game.set_zombie_seed(seed);
        game.tick_land_traps();
        game.world_age = 3.0;
        game.tick_land_traps();
        assert_eq!(game.object_rows(at)[0].sprite, open);
        // The cell remains loaded. A player exactly at the boundary allows the roll.
        game.positions.insert(1, (at.0 as f32 + 30.0, at.1 as f32, 0.0));
        assert!(game.land_trap_cell_loaded(at));
        game.world_age = 4.0;
        game.tick_land_traps();
        assert_eq!(game.object_rows(at)[0].sprite, closed);
        game.load_topology(Some(&assets)).unwrap();
        let Form::LandTrap(trap) = &game.object_rows(at)[0].form else {
            panic!("expected restored catch")
        };
        assert_eq!(trap.caught.as_deref(), Some("bird"));
        assert_eq!(trap.caught_hours, 1);
        assert_eq!(trap.bait, None);
        game.positions.insert(1, position);
        let collect = Job {
            at,
            object,
            action: Action::Collect,
        };
        game.finish_land_trap_action(1, collect.clone()).unwrap();
        assert!(game.finish_land_trap_action(1, collect).is_err());
        assert_eq!(game.object_rows(at)[0].sprite, open);
        let bird = game.inventory.catalog().lookup("Base.DeadBird").unwrap();
        let items = game.inventory.items_in(&root).unwrap();
        let catches: Vec<_> = items
            .iter()
            .filter(|item| item.registry_id() == bird)
            .collect();
        assert_eq!(catches.len(), 1);
        let hunger = catches[0].food().unwrap().hunger_change.unwrap();
        assert!((-0.32..=-0.02).contains(&hunger));
        let weight = catches[0].base_fields().unwrap().weight.unwrap();
        assert!((weight - 0.1 * (hunger / -0.15).powi(2)).abs() < 1e-6);

        let worm = game.inventory.catalog().lookup("Base.Worm").unwrap();
        let item = game.inventory.build_item(worm, 23).unwrap();
        game.inventory.insert_item(&root, item).unwrap();
        game.finish_land_trap_action(
            1,
            Job {
                at,
                object,
                action: Action::AddBait(ItemRef {
                    container: root,
                    id: 23,
                }),
            },
        )
        .unwrap();
        let hourly_roll =
            |seed: u64, hour: u64| Rng::new(seed ^ object as u64 ^ hour.rotate_left(32));
        let bait_theft = (0..1000)
            .find(|&seed| hourly_roll(seed, 5).below(25) == 0)
            .unwrap();
        game.set_zombie_seed(bait_theft);
        game.world_age = 5.0;
        game.tick_land_traps();
        let Form::LandTrap(trap) = &game.object_rows(at)[0].form else {
            panic!("expected empty trap")
        };
        assert_eq!(trap.bait, None);

        let destruction = (0..10000)
            .find(|&seed| {
                let mut rng = hourly_roll(seed, 6);
                rng.below(40) == 0 && rng.below(15) == 0
            })
            .unwrap();
        game.set_zombie_seed(destruction);
        game.positions
            .insert(1, (position.0 + 300.0, position.1, position.2));
        game.world_age = 6.0;
        game.tick_land_traps();
        assert!(game.object_rows(at).is_empty());
        let floor = ContainerId::Floor {
            x: at.0,
            y: at.1,
            z: 0,
            squares: Vec::new(),
        };
        let drops = game.inventory.items_in(&floor).unwrap();
        let twine = game.inventory.catalog().lookup("Base.Twine").unwrap();
        let wood = game
            .inventory
            .catalog()
            .lookup("Base.UnusableWood")
            .unwrap();
        assert_eq!(drops.len(), 2);
        assert_eq!(
            drops
                .iter()
                .filter(|item| item.registry_id() == wood)
                .count(),
            1
        );
        assert_eq!(
            drops
                .iter()
                .filter(|item| item.registry_id() == twine
                    && item.base_fields().unwrap().uses.unwrap_or(1) == 1)
                .count(),
            1
        );
    }

    #[test]
    fn a_replaced_trap_cannot_accept_a_queued_action_for_the_previous_object() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        game.load_topology(Some(&assets)).unwrap();
        game.prepare_character(1, "trapper", 0, &[], &[], &[])
            .unwrap();
        game.positions.insert(1, (10655.5, 10266.5, 0.0));
        let at = (10654, 10266, 0);
        let root = ContainerId::PlayerInventory { player: 1 };
        let crate_type = "Base.TrapCrate";
        let registry = game.inventory.catalog().lookup(crate_type).unwrap();
        for id in [21, 22] {
            let item = game.inventory.build_item(registry, id).unwrap();
            game.inventory.insert_item(&root, item).unwrap();
        }
        let sprite = data
            .world
            .tiles()
            .sprite_id("constructedobjects_01_3")
            .unwrap();
        let build = |item| BuildJob {
            actor: 1,
            id: 1,
            at,
            recipe: String::new(),
            north: false,
            sprite,
            open_sprite: None,
            due: 0,
            material_sources: Vec::new(),
            entity_recipe: false,
            land_trap: Some(Placement {
                container: root.clone(),
                item,
                trap_type: crate_type.to_owned(),
            }),
        };
        game.finish_build(&build(21)).unwrap();
        assert!(game.finish_build(&build(22)).is_err());
        let remove = Job {
            at,
            object: game.object_rows(at)[0].id,
            action: Action::RemoveTrap,
        };
        game.finish_land_trap_action(1, remove.clone()).unwrap();
        game.finish_build(&build(22)).unwrap();
        assert!(game.finish_land_trap_action(1, remove).is_err());
        assert_eq!(game.object_rows(at).len(), 1);
        let items = game.inventory.items_in(&root).unwrap();
        assert_eq!(
            items
                .iter()
                .filter(|item| item.registry_id() == registry)
                .count(),
            1
        );
    }
}
