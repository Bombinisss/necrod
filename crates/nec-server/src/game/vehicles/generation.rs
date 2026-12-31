//! Natural parking initialization. Apply once, before the vehicle and its
//! matching key are committed. A loaded vehicle must never roll a new state.
use super::*;
use nec_game::{loot::Rng, vehicle_content::Parked};

fn between(rng: &mut Rng, low: f32, high: f32) -> f32 {
    low + (high - low) * (rng.below(1 << 24) as f32 / (1 << 24) as f32)
}

// BaseVehicle.doVehicleColor. Special is a property of the selected type,
// not the script: an ordinary and a special lot may use the same model.
pub(super) fn paint(script: &Script, special: bool, rng: &mut Rng) -> [f32; 3] {
    if special {
        return [0., 0.1, 0.9];
    }
    let mut hsv = match rng.below(100) {
        0..20 => [
            between(rng, 0., 0.03),
            between(rng, 0.85, 1.),
            between(rng, 0.55, 0.85),
        ],
        20..32 => [
            between(rng, 0.55, 0.61),
            between(rng, 0.85, 1.),
            between(rng, 0.65, 0.75),
        ],
        32..67 => [0.15, between(rng, 0., 0.1), between(rng, 0.7, 0.8)],
        67..89 => [
            between(rng, 0., 1.),
            between(rng, 0., 0.1),
            between(rng, 0.1, 0.25),
        ],
        _ => [
            between(rng, 0., 1.),
            between(rng, 0.6, 0.75),
            between(rng, 0.3, 0.7),
        ],
    };
    if let Some(forced) = script.forced_color {
        for (value, forced) in hsv.iter_mut().zip(forced) {
            if forced > -1. {
                *value = forced;
            }
        }
    }
    hsv
}

// VehiclePart.setRandomCondition. Stock normalizes installed items to 100.
// Parts without an item use a separate chance and a continuous damage roll.
fn condition(park: &Parked, damage: Option<u32>, good: bool, setting: u8, rng: &mut Rng) -> i32 {
    if good {
        return 67 + rng.below(33) as i32;
    }
    let max = if park.secondary {
        100
    } else {
        (100. * between(rng, park.quality - 0.1, park.quality + 0.1))
            .floor()
            .max(0.) as u32
    };
    let chance = damage.unwrap_or(30).saturating_add(park.part_damage);
    let value = if rng.below(100) >= chance {
        100.
    } else if damage.is_some() {
        (max - max / 2 + rng.below(max / 2)) as f32
    } else {
        between(rng, max as f32 * 0.5, max as f32)
    };
    let value = match setting {
        1 => {
            let high = between(rng, value * 0.3, value * 0.9);
            value - between(rng, value * 0.3, high)
        }
        2 => value - between(rng, value * 0.1, value * 0.3),
        4 => value + between(rng, value * 0.2, value * 0.4),
        5 => value + between(rng, value * 0.5, value * 0.9),
        _ => value,
    };
    value.clamp(0., 100.) as i32
}

pub(super) fn charge(easy: bool, good: bool, hours: f32, months: u8, rng: &mut Rng) -> f32 {
    if easy {
        return 1.;
    }
    if good {
        return between(rng, 0.8, 1.);
    }
    let age = hours / 5000. + f32::from(months.saturating_sub(1)) * 720. / 4500.;
    (1. - between(rng, age - 0.15, age + 0.15)).clamp(0., 1.)
}

impl Game {
    // OnSpawnVehicleStart runs once, before parts and keys are generated.
    // Stage the world-wide unique marker with the car, never on a failed
    // placement or a rejected save. Road stories share this namespace.
    pub(super) fn spawn_script<'a>(
        &self,
        content: &'a VehicleContent,
        original: &'a Script,
        square: (i32, i32),
        rng: &mut Rng,
        writes: &mut Vec<StoreWrite>,
    ) -> io::Result<&'a Script> {
        for alternate in [false, true] {
            let pool = content.spawn_models(&original.name, square.0, square.1, alternate);
            if pool.is_empty() {
                break;
            }
            let name = &pool[rng.below(pool.len() as u32) as usize];
            if name == &original.name {
                break;
            }
            let Some(script) = content.scripts.get(name) else { break };
            if !alternate && content.unique_profession_model(name) {
                let key = format!("story:profession:{name}");
                if writes.iter().any(|w| matches!(&w.key, Key::Meta(id) if id == &key))
                    || self.inventory.store().try_meta(&key)?.is_some()
                {
                    continue;
                }
                writes.push(StoreWrite::put(Key::Meta(key), vec![1]));
            }
            return Ok(script);
        }
        Ok(original)
    }

    // Stock creates the installed items once and applies the scene's final
    // condition to both the part and its removable item. Never reroll on load.
    pub(super) fn finish_story_parts(
        &self,
        saved: &mut Saved,
        script: &Script,
        good: bool,
        zone_quality: Option<f32>,
        smashed: bool,
        empty_tank: bool,
        rng: &mut Rng,
    ) -> Option<()> {
        let rules = self.vehicles.rules;
        if !smashed && saved.parts.contains_key("Engine") {
            saved.engine_quality = if rules.easy {
                100
            } else {
                let base = zone_quality.map_or(100, |quality| {
                    (script.engine_quality as f32 * quality) as i32 + rng.below(20) as i32 - 10
                });
                (base + rng.below(10) as i32 - 5).clamp(0, 100) as u8
            };
        }
        for (name, state) in &mut saved.parts {
            if state.item.is_none() {
                continue;
            }
            let mut item = installed_item(state)?;
            item.set_condition(state.condition as u8)?;
            if name == "Battery" {
                let info = self.inventory.catalog().info(item.registry_id())?;
                if let Some(delta) = info.script.use_delta.filter(|v| *v > 0.) {
                    let amount = charge(rules.easy, good, self.world_age as f32,
                        self.sandbox.time_since_apocalypse, rng);
                    item = item.with_uses((amount / delta).round() as i32)?;
                }
            }
            state.item = Some(item.into_bytes());
            if name == "GasTank" {
                let fuel = if empty_tank { 0. } else {
                    stories::road_fuel(rules, tank_capacity(&self.inventory, state), good, rng)
                };
                state.set_fuel(fuel);
            }
        }
        Some(())
    }

    pub(super) fn initialize_parked(
        &self,
        saved: &mut Saved,
        script: &Script,
        park: &Parked,
        rng: &mut Rng,
    ) -> Option<()> {
        let rules = self.vehicles.rules;
        saved.skin = if park.skin >= script.skins.max(1) as i32 { 0 } else { park.skin };
        saved.quaternion = park.rotation;
        saved.paint = Some(paint(script, park.special, rng));
        saved.rusty = if park.secondary {
            false
        } else if park.traffic_jam {
            rng.below(2) != 0
        } else {
            (rng.below(100) as f32) < 100. - (park.quality * 120.).min(100.)
        };
        let good = fire_crew::zone_car::create_locks(saved, script, rules, rng);
        for (name, state) in &mut saved.parts {
            let item = installed_item(state);
            let info = item
                .as_ref()
                .and_then(|i| self.inventory.catalog().info(i.registry_id()));
            state.condition = condition(
                park,
                info.map(|i| i.script.chance_to_spawn_damaged),
                good,
                rules.general_condition,
                rng,
            );
            if let Some(mut item) = item {
                item.set_condition(state.condition as u8)?;
                if name == "Battery" {
                    if let Some(delta) = info.and_then(|i| i.script.use_delta).filter(|v| *v > 0.) {
                        let amount = charge(
                            rules.easy,
                            good,
                            self.world_age as f32,
                            self.sandbox.time_since_apocalypse,
                            rng,
                        );
                        item = item.with_uses((amount / delta).round() as i32)?;
                    }
                }
                state.item = Some(item.into_bytes());
                if name == "GasTank" {
                    let fuel =
                        stories::road_fuel(rules, tank_capacity(&self.inventory, state), good, rng);
                    state.set_fuel(fuel);
                } else if let Some(pressure) =
                    name.starts_with("Tire").then(|| state.pressure()).flatten()
                {
                    let cap = pressure.max as u32;
                    let low = cap * 2 / 3;
                    state.set_pressure((low + rng.below(cap - low)) as f32)?;
                }
            }
        }
        if saved.parts.contains_key("Engine") {
            saved.engine_quality = if rules.easy {
                100
            } else {
                let base = if park.secondary {
                    100 // No VehicleType on a secondary placement.
                } else {
                    (script.engine_quality as f32 * park.quality) as i32 + rng.below(20) as i32 - 10
                };
                (base + rng.below(10) as i32 - 5).clamp(0, 100) as u8
            };
        }
        Some(())
    }
}

impl Vehicles {
    pub(super) fn parking_overlap(&self, saved: &Saved, script: &Script) -> bool {
        let [x, y, z] = saved.position;
        let origin = [x, y];
        let candidate = Live::new(0, saved.clone(), script);
        let Some(quad) = candidate.footprint(script, origin, 0.) else {
            return true;
        };
        self.live.values().any(|other| {
            let [ox, oy, oz] = other.position();
            if (ox - x).abs() > 20. || (oy - y).abs() > 20. || oz.floor() != z.floor() {
                return false;
            }
            self.content
                .scripts
                .get(&other.saved.script)
                .and_then(|spec| other.footprint(spec, origin, 0.))
                .is_some_and(|q| fire_crew::overlap(quad, q))
        })
    }
}

#[test]
fn stock_condition_rolls_distinguish_item_damage_type_and_sandbox() {
    let mut park = Parked {
        spawn: Spawn { key: String::new(), script: String::new(), position: [0.; 3], facing_east: true },
        skin: 0, rotation: [0.; 4], legacy_key: String::new(), special: false,
        traffic_jam: false, secondary: false, quality: 0.5, part_damage: 10, key_chance: 70,
    };
    let mut rng = Rng::new(449);
    for (damage, expected) in [(Some(0), 10), (Some(25), 35), (None, 40)] {
        let mut damaged = 0;
        for _ in 0..100_000 {
            let value = condition(&park, damage, false, 3, &mut rng);
            if value != 100 {
                assert!((20..60).contains(&value));
                damaged += 1;
            }
        }
        eprintln!("damage {damage:?} {damaged}/100000");
        assert!((damaged - expected * 1000_i32).abs() < 750);
    }
    park.secondary = true;
    park.part_damage = 0;
    for _ in 0..10000 {
        assert!((50..100).contains(&condition(&park, Some(100), false, 3, &mut rng)));
        assert!((67..100).contains(&condition(&park, None, true, 1, &mut rng)));
        let mut previous = 0;
        for setting in 1..=5 {
            let mut draw = rng.clone();
            let value = condition(&park, Some(100), false, setting, &mut draw);
            assert!((previous..=100).contains(&value));
            previous = value;
        }
    }
}
