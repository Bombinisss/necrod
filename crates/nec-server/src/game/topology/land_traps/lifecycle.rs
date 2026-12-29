use super::{At, Form, Game, LandTrap};
use nec_game::{
    land_traps::{Animal, Definitions},
    loot::Rng,
};
use nec_proto::item::ItemRecord;

// STrapGlobalObject checks all online players in 2D from the square origin.
fn players_clear(at: At, range: f32, players: impl Iterator<Item = (f32, f32, f32)>) -> bool {
    players.into_iter().all(|(x, y, _)| {
        let dx = x - at.0 as f32;
        let dy = y - at.1 as f32;
        (dx * dx + dy * dy).sqrt() >= range
    })
}

fn roll_catch<'a>(
    trap: &LandTrap,
    bait: &str,
    hour: u8,
    definitions: &'a Definitions,
    rng: &mut Rng,
) -> Option<&'a Animal> {
    let mut candidates = Vec::new();
    let skill = f64::from(trap.skill) * 1.5;
    for zone in &trap.zones {
        for animal in &definitions.animals {
            let (Some(trap_weight), Some(bait_weight)) =
                (animal.traps.get(&trap.trap_type), animal.baits.get(bait))
            else {
                continue;
            };
            if f64::from(rng.below(100)) >= f64::from(trap_weight + bait_weight) + skill
                || !animal.active_at(hour)
            {
                continue;
            }
            if animal
                .zones
                .get(zone)
                .is_some_and(|&weight| f64::from(rng.below(100)) < f64::from(weight) + skill)
            {
                candidates.push(animal);
            }
        }
    }
    (!candidates.is_empty()).then(|| candidates[rng.below(candidates.len() as u32) as usize])
}

impl Game {
    pub(in crate::game::topology) fn tick_land_traps(&mut self) {
        let hour = self.world_age.floor() as i64;
        let sound_tick = (self.world_age * 6.0).floor() as i64;
        let previous = self.topology.land_trap_hour.replace(hour).unwrap_or(hour);
        let play_sound = self
            .topology
            .land_trap_sound_tick
            .replace(sound_tick)
            .is_some_and(|last| last < sound_tick);
        if previous >= hour && !play_sound {
            return;
        }
        let sites: Vec<_> = self.topology.land_trap_sites.iter().copied().collect();
        for at in sites {
            let loaded = self.land_trap_cell_loaded(at);
            for step in previous + 1..=hour {
                if let Err(reason) = self.advance_land_trap(at, step, loaded) {
                    eprintln!("land trap at {at:?} could not advance: {reason}");
                    break;
                }
            }
            if play_sound && loaded {
                self.sound_land_trap(at, sound_tick);
            }
        }
    }

    // Stock ServerMap.characterIn loads whole 64-square cells intersecting each player's view.
    pub(super) fn land_trap_cell_loaded(&self, at: At) -> bool {
        let (cx, cy) = (at.0.div_euclid(64), at.1.div_euclid(64));
        let contains = |x: f32, y: f32, width: u8| {
            let distance = f32::from(width / 2) * 8.0;
            let cell = |value: f32| (value / 64.0).floor() as i32;
            (cell(x - distance)..=cell(x + distance)).contains(&cx)
                && (cell(y - distance)..=cell(y + distance)).contains(&cy)
        };
        self.positions.iter().any(|(id, &(x, y, _))| {
            contains(
                x,
                y,
                self.population_history
                    .view_widths
                    .get(id)
                    .copied()
                    .unwrap_or(21),
            )
        }) || self
            .population_history
            .connect_areas
            .values()
            .any(|&((x, y), width)| contains(x, y, width))
    }

    fn advance_land_trap(&mut self, at: At, step: i64, loaded: bool) -> Result<(), &'static str> {
        let mut rows = self.objects_on_site(at);
        let Some((offset, row)) = rows
            .iter_mut()
            .enumerate()
            .find(|(_, row)| matches!(row.form, Form::LandTrap(_)))
        else {
            return Ok(());
        };
        let Form::LandTrap(trap) = &mut row.form else {
            unreachable!()
        };
        if trap.processed_hour.is_some_and(|last| last >= step) {
            return Ok(());
        }
        let Some(definition) = self.topology.land_traps.traps.get(&trap.trap_type) else {
            return Ok(());
        };
        let strength = definition.strength;
        let range = definition.minimum_range;
        let previous_sprite = row.sprite;
        let previous_bait = trap.bait.clone();
        let hour = (step + 7).rem_euclid(24) as u8;
        let midnight = hour == 0 && trap.bait.is_some();
        if midnight {
            trap.last_update = step as f64 / 24.0;
            trap.bait_age += 1.0;
        }
        let mut rng = Rng::new(self.zombie_seed ^ (row.id as u64) ^ (step as u64).rotate_left(32));
        if loaded
            && trap.bait.is_some()
            && self
                .site(at)
                .is_some_and(|site| self.land_trap_wall_exploit(at, &site))
        {
            trap.clear_catch();
            trap.discard_bait();
            row.sprite = trap.open_sprite_id;
        }
        if let Some(bait) = trap.bait.as_deref() {
            if !loaded || players_clear(at, range, self.positions.values().copied()) {
                let catalog = self.inventory.catalog();
                let fresh = catalog
                    .lookup(bait)
                    .and_then(|id| catalog.info(id))
                    .is_some_and(|info| {
                        trap.bait_age < info.script.food.days_fresh.unwrap_or(1_000_000_000) as f32
                    });
                if fresh {
                    if let Some(animal) =
                        roll_catch(trap, bait, hour, &self.topology.land_traps, &mut rng)
                    {
                        row.sprite = self
                            .map
                            .as_ref()
                            .and_then(|map| map.tiles().sprite_id(&trap.closed_sprite))
                            .ok_or("missing closed trap sprite")?;
                        trap.caught = Some(animal.kind.clone());
                        trap.caught_hours = 0;
                        trap.discard_bait();
                    }
                }
            }
        }
        let mut destroyed = false;
        if trap.caught.is_some() {
            trap.caught_hours = trap.caught_hours.saturating_add(1);
        } else {
            if trap.bait.is_some() && rng.below(strength + 10) == 0 {
                trap.discard_bait();
            }
            destroyed = !loaded && rng.below(40) == 0 && rng.below(strength) == 0;
        }
        if !destroyed
            && !midnight
            && trap.caught.is_none()
            && trap.bait == previous_bait
            && row.sprite == previous_sprite
        {
            return Ok(());
        }
        trap.processed_hour = Some(step);
        let base = self
            .site(at)
            .ok_or("missing land-trap square")?
            .sprites
            .len();
        let index = base + offset;
        let clock = self.world_age_write();
        if destroyed {
            let trap_type = trap.trap_type.clone();
            let drops = self.land_trap_debris(&trap_type, &mut rng)?;
            rows.remove(offset);
            let mut edits = Vec::new();
            let first = self.append_topology_drops(at, base + rows.len(), &drops, &mut edits)?;
            self.commit_topology(at, rows, &edits, vec![clock])?;
            self.tell_topology_removed(at, index);
            self.tell_topology_drops(at, first, drops);
        } else {
            let state = trap.clone();
            let sprite = (row.sprite != previous_sprite).then_some(row.sprite);
            self.commit_topology(at, rows, &[], vec![clock])?;
            if loaded {
                self.announce_land_trap_state(at, index, &state, sprite);
            }
        }
        Ok(())
    }

    pub(in crate::game::topology) fn land_trap_debris(
        &mut self,
        trap_type: &str,
        rng: &mut Rng,
    ) -> Result<Vec<ItemRecord>, &'static str> {
        let items = self
            .topology
            .land_traps
            .traps
            .get(trap_type)
            .map(|trap| trap.debris.clone())
            .unwrap_or_else(|| vec!["Base.UnusableWood".to_owned()]);
        items
            .into_iter()
            .map(|name| {
                let id = self.inventory.allocate_container_id();
                let catalog = self.inventory.catalog();
                let registry = catalog.lookup(&name).ok_or("unknown trap debris item")?;
                let mut item = self
                    .inventory
                    .build_item(registry, id)
                    .ok_or("cannot build trap debris item")?;
                let delta = catalog
                    .info(registry)
                    .and_then(|info| info.script.use_delta)
                    .unwrap_or(1.0 / 32.0);
                let uses = match name.as_str() {
                    "Base.Twine" => Some(1),
                    "Base.Wire" => Some(
                        ((1 + rng.below(5).min(rng.below(5))) as f32 / (10.0 * delta)).round()
                            as i32,
                    ),
                    _ => None,
                };
                if let Some(uses) = uses {
                    item = catalog
                        .with_item_uses(&item, uses.max(1))
                        .ok_or("cannot set trap debris uses")?;
                }
                Ok(item)
            })
            .collect()
    }

    fn sound_land_trap(&mut self, at: At, tick: i64) {
        let Some((id, kind, trap_type)) = self.object_rows(at).iter().find_map(|row| {
            let Form::LandTrap(trap) = &row.form else {
                return None;
            };
            Some((row.id, trap.caught.clone()?, trap.trap_type.clone()))
        }) else {
            return;
        };
        let mut rng = Rng::new(self.zombie_seed ^ (id as u64) ^ (tick as u64).rotate_left(40));
        if rng.below(4) == 0 {
            self.inject_world_noise(at, 40, 10, -1, 0, false, false);
        }
        let metal = trap_type == "Base.TrapCage";
        let wooden = matches!(
            trap_type.as_str(),
            "Base.TrapCrate" | "Base.TrapBox" | "Base.TrapStick"
        );
        let sound = match (kind == "bird", metal, wooden) {
            (true, true, _) => "BirdInMetalTrap",
            (true, _, true) => "BirdInWoodTrap",
            (false, true, _) => "AnimalTrappedMetal_0",
            (false, _, true) => "AnimalInWoodTrap",
            _ => return,
        };
        self.emit_world_audio(at, sound);
    }
}

#[test]
fn broken_traps_return_single_use_twine_and_stock_wire_rolls() {
    let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
    game.load_topology(Some(&assets)).unwrap();
    let catalog = game.inventory.catalog();
    let twine = catalog.lookup("Base.Twine").unwrap();
    let wood = catalog.lookup("Base.UnusableWood").unwrap();
    let wire = catalog.lookup("Base.Wire").unwrap();
    assert_eq!(catalog.info(twine).unwrap().script.use_delta, Some(0.2));
    assert_eq!(catalog.info(wire).unwrap().script.use_delta, Some(0.1));
    let mut rng = Rng::new(72);
    for (trap, count) in [("Base.TrapStick", 1), ("Base.TrapSnare", 2)] {
        let drops = game.land_trap_debris(trap, &mut rng).unwrap();
        assert_eq!(drops.len(), count + 1);
        assert_eq!(drops.iter().filter(|i| i.registry_id() == wood).count(), 1);
        let mut ids = std::collections::BTreeSet::new();
        for piece in drops.iter().filter(|i| i.registry_id() == twine) {
            assert_eq!(piece.base_fields().unwrap().uses.unwrap_or(1), 1);
            assert!(ids.insert(piece.id()));
        }
        assert_eq!(ids.len(), count);
    }
    let mut expected = Rng::new(72);
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..256 {
        let drops = game.land_trap_debris("Base.TrapCage", &mut rng).unwrap();
        assert_eq!(drops.len(), 1);
        assert_eq!(drops[0].registry_id(), wire);
        let uses = drops[0].base_fields().unwrap().uses.unwrap_or(1);
        let first = expected.below(5) + 1;
        let second = expected.below(5) + 1;
        assert_eq!(uses, first.min(second) as i32);
        seen.insert(uses);
    }
    assert_eq!(seen, [1, 2, 3, 4, 5].into_iter().collect());
}

#[test]
fn stock_trap_ranges_and_crate_species() {
    let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let defs = Definitions::load(&assets).unwrap();
    let at = (1000, 1000, 0);
    for (ty, range) in [
        ("Base.TrapMouse", 15.),
        ("Base.TrapStick", 30.),
        ("Base.TrapCrate", 80.),
    ] {
        assert_eq!(defs.traps[ty].minimum_range, range);
        let edge = (1000. + range, 1000., 0.);
        for delta in [-0.125, 0., 0.125] {
            let second = (1000., 1000. - range - delta, 2.);
            assert_eq!(
                players_clear(at, range, [edge, second].into_iter()),
                delta >= 0.
            );
        }
        assert!(players_clear(
            at,
            range,
            [(1000. + range * 0.6, 1000. + range * 0.8, 0.)].into_iter()
        ));
    }
    let mut caught = std::collections::BTreeSet::new();
    for animal in &defs.animals {
        let Some(weight) = animal.traps.get("Base.TrapCrate") else {
            continue;
        };
        assert_eq!(*weight, if animal.kind == "rat" { 25 } else { 30 });
        let (zone, _) = animal.zones.iter().max_by_key(|(_, w)| *w).unwrap();
        let (bait, _) = animal.baits.iter().max_by_key(|(_, w)| *w).unwrap();
        let trap = LandTrap {
            trap_type: "Base.TrapCrate".into(),
            zones: [zone.clone()].into(),
            open_sprite: String::new(),
            closed_sprite: String::new(),
            open_sprite_id: 0,
            north: false,
            zone: zone.clone(),
            owner: String::new(),
            skill: 0,
            bait: Some(bait.clone()),
            bait_age: 0.,
            bait_hunger: 0.,
            last_update: 0.,
            caught: None,
            caught_hours: 0,
            processed_hour: None,
        };
        let mut rng = Rng::new(4242);
        for hour in 0..24 {
            for _ in 0..200 {
                if let Some(a) = roll_catch(&trap, bait, hour, &defs, &mut rng) {
                    caught.insert(a.kind.as_str());
                }
            }
        }
    }
    assert_eq!(caught, ["mouse", "rat", "squirrel"].into());
}
