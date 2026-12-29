use super::{At, Flame, Game, Object, MAX_FIRES};
use crate::game::topology::{Form, MAX_DYNAMIC_OBJECTS};
use nec_game::inventory::{ApplianceFoodPass, ApplianceFoodUpdates, Reject};
use nec_game::loot::Rng;
use nec_persist::StoreWrite;
use nec_proto::inventory::ContainerId;
use nec_proto::map_object::CLASS_FIREPLACE;
use std::collections::BTreeMap;

#[cfg(test)]
mod tests;

pub(in crate::game) struct CookingFires {
    rng: Rng,
    fires: BTreeMap<At, (Flame, bool)>,
    squares: Vec<(At, Vec<Object>)>,
    writes: Vec<StoreWrite>,
}

impl CookingFires {
    pub(in crate::game) fn commit(
        &mut self,
        game: &mut Game,
        pass: ApplianceFoodPass,
        mut writes: Vec<StoreWrite>,
    ) -> Result<ApplianceFoodUpdates, Reject> {
        if self.squares.is_empty() {
            return game.inventory.commit_appliance_food(pass, writes);
        }
        writes.append(&mut self.writes);
        game.commit_cooking_topology(std::mem::take(&mut self.squares), pass, writes)
    }

    pub(in crate::game) fn publish(self, game: &mut Game) {
        game.bite_rng = self.rng;
        for (at, (flame, sound)) in self.fires {
            game.publish_flame_with_noise(at, flame, sound.then_some((20, 20)), true);
        }
    }
}

impl Game {
    pub(in crate::game) fn stage_cooking_fires(
        &mut self,
        pass: &mut ApplianceFoodPass,
    ) -> Result<CookingFires, Reject> {
        let mut candidates = pass.take_cooking_ignitions();
        candidates.sort_unstable_by_key(|(_, id)| *id);
        let mut pending = CookingFires {
            rng: self.bite_rng.clone(),
            fires: BTreeMap::new(),
            squares: Vec::new(),
            writes: Vec::new(),
        };
        let mut next = self.next_object_id();
        for (container, item) in candidates {
            let ContainerId::ObjectContainer { x, y, z, index, .. } = container else {
                continue;
            };
            let at = (x, y, i32::from(z));
            let (Some(site), Ok(index)) = (self.site(at), usize::try_from(index)) else {
                continue;
            };
            let derelict = site
                .room
                .is_some_and(|room| room.to_ascii_lowercase().contains("derelict"));
            let no_power = derelict || self.pump_grid_excluded(x, y);
            if !nec_game::electricity::grid_available(&self.sandbox, self.world_age, no_power) {
                continue;
            }

            // Dedicated Rand.AdjustForFramerate(200) truncates to 66.
            if pending.rng.below(66) != 0 {
                continue;
            }
            let live = self.object_rows(at);
            let excluded = if let Some(&sprite) = site.sprites.get(index) {
                self.authored_fireplace(sprite)
            } else {
                let Some(row) = live.get(index - site.sprites.len()) else {
                    continue;
                };
                row.name == "Campfire"
                    || matches!(
                        row.form,
                        Form::Fixture {
                            class: CLASS_FIREPLACE,
                            ..
                        }
                    )
            };
            if excluded {
                continue;
            }

            // Food.update disables the item after calling StartFire, including policy refusals.
            pass.disable_food_cooking(item)?;
            if self.fires.flames.len() + pending.fires.len() >= MAX_FIRES
                || live.len() >= MAX_DYNAMIC_OBJECTS
                || pending.fires.contains_key(&at)
                || !self.brush_fire_allowed(at, false, true)
            {
                continue;
            }
            let (Some(id), Some(sprite), Some(map)) = (next, self.fire_sprite(), &self.map) else {
                continue;
            };
            let tiles = map.tiles();
            let vegetation = site
                .sprites
                .iter()
                .copied()
                .chain(live.iter().map(|row| row.sprite))
                .any(|sprite| {
                    tiles
                        .fire_properties(sprite)
                        .is_some_and(|fire| fire.vegetation)
                });
            let flame = self.stock_ignition(at, id, 500_000, self.world_age, vegetation, &mut pending.rng);
            let sound = pending.rng.below(5) == 0;
            let row = flame
                .object(self.world_age, sprite)
                .ok_or_else(|| Reject::Storage("invalid cooking fire".into()))?;
            let mut rows = live.to_vec();
            rows.push(row);
            let write = flame
                .write(at)
                .map_err(|error| Reject::Storage(error.into()))?;
            // This square has no existing fire. Character contact is clipped
            // to the new flame's start, so it can advance after the food commit.
            pending.squares.push((at, rows));
            pending.writes.push(write);
            pending.fires.insert(at, (flame, sound));
            next = id.checked_add(1);
        }
        Ok(pending)
    }
}
