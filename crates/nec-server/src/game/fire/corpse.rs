use super::*;
use crate::game::{CHARACTER_PLAYER, CHARACTER_ZOMBIE};
use nec_persist::CorpseSquare;
use nec_proto::lifecycle::DeadBody;

#[derive(Default)]
pub(super) struct BurnTimers {
    next: u64,
    progress: HashMap<(At, i16), Exposure>,
}

#[derive(Default)]
struct Exposure {
    last: Option<f64>,
    seconds: f64,
}

impl Exposure {
    fn update(&mut self, burning: bool, hour: f64, minutes_per_day: f64) -> bool {
        if let (true, Some(last)) = (burning, self.last) {
            // One game hour lasts minutes_per_day * 60 / 24 seconds.
            self.seconds += (hour - last).max(0.0) * minutes_per_day * 2.5;
        }
        self.last = burning.then_some(hour);
        self.seconds >= 10.0
    }
}

impl Game {
    // BurnCorpsePacket carries a connection-local player index, not an online ID.
    pub(crate) fn on_burn_corpse(&mut self, owner: i16, bytes: &[u8]) {
        let [a, b, c, d, kind] = *bytes else { return };
        let Ok(slot) = u8::try_from(i16::from_be_bytes([a, b])) else {
            return;
        };
        let Some(actor) = self.local_player(owner, slot) else {
            return;
        };
        if self.dead.contains(&actor) || self.pending_player_deaths.contains_key(&actor) {
            return;
        }
        let Some(square) = self.find_butchery_body(actor, (i16::from_be_bytes([c, d]), kind))
        else {
            return;
        };
        let Some(appearance) = self.inventory.store().get(&Key::CorpseAppearance(square)) else {
            return;
        };
        let Ok([x, y, _]) = DeadBody::saved_position(&appearance) else {
            return;
        };
        let (px, py, _) = self.positions[&actor];
        if (x - px).hypot(y - py) <= 1.8 {
            let _ = self.ignite_body((square.x, square.y, square.z), &[], Vec::new());
        }
    }

    pub(super) fn validate_burn(
        &self,
        actor: i16,
        body: (i16, u8),
        lighter: &ItemRef,
        petrol: &ItemRef,
    ) -> Result<At, &'static str> {
        let square = self
            .find_butchery_body(actor, body)
            .ok_or("corpse unavailable")?;
        let bag = ContainerId::PlayerInventory { player: actor };
        if lighter.0 != bag
            || petrol.0 != bag
            || lighter.1 == petrol.1
            || self.hands.get(&actor) != Some(&(lighter.1, petrol.1))
        {
            return Err("equip the starter and petrol first");
        }
        Ok((square.x, square.y, square.z))
    }

    pub(super) fn finish_burn(
        &mut self,
        actor: i16,
        body: (i16, u8),
        lighter: ItemRef,
        petrol: ItemRef,
    ) -> Result<(), &'static str> {
        let at = self.validate_burn(actor, body, &lighter, &petrol)?;
        let hands = (-1, petrol.1);
        let fuel = self.camping_petrol_edit(actor, petrol)?;
        let starter = self.camping_starter_edit(actor, lighter)?;
        let depleted = starter.insert.as_ref().map(|i| i.id()) != starter.remove;
        let mut writes = Vec::new();
        if depleted {
            let profile = self.bodies.get(&actor).ok_or("missing profile")?;
            writes.push(
                self.profile_write_with_hands(actor, profile, hands)
                    .ok_or("cannot save hands")?,
            );
        }
        let edits = [fuel, starter];
        self.ignite_body(at, &edits, writes)?;
        if depleted {
            self.hands.insert(actor, hands);
            self.send_equip(actor, Target::OthersOfPlayer(actor));
        }
        self.publish_fire_consumption(actor, edits);
        Ok(())
    }

    fn ignite_body(
        &mut self,
        at: At,
        edits: &[ItemEdit],
        writes: Vec<StoreWrite>,
    ) -> Result<(), &'static str> {
        if self.fires.flames.len() >= MAX_FIRES || !self.brush_fire_allowed(at, false, true) {
            // The Lua action still spends the items when StartFire declines.
            if !edits.is_empty() {
                self.inventory
                    .apply_item_edits(edits, writes)
                    .map_err(|_| "cannot save equipment")?;
            }
            return Ok(());
        }
        let id = self.next_object_id().ok_or("no flame ID")?;
        let sprite = self.fire_sprite().ok_or("no flame sprite")?;
        let site = self.site(at).ok_or("missing corpse square")?;
        let tiles = self.map.as_ref().ok_or("missing tiles")?.tiles();
        let vegetation = site
            .sprites
            .iter()
            .copied()
            .chain(self.object_rows(at).iter().map(|row| row.sprite))
            .any(|s| tiles.fire_properties(s).is_some_and(|p| p.vegetation));
        let mut rng = self.bite_rng.clone();
        let mut flame = self.stock_ignition(at, id, 100, self.world_age, vegetation, &mut rng);
        if !edits.is_empty() {
            // IsoGameCharacter.burnCorpse on the server specifies life explicitly.
            flame.life = 700;
            flame.spread_delay = rng.below(350) as i32;
        }
        self.commit_ignition(at, flame, sprite, edits, writes)?;
        self.bite_rng = rng;
        Ok(())
    }

    pub(super) fn tick_burning_corpses(&mut self, now: u64) {
        if now < self.fires.corpse_burns.next {
            return;
        }
        self.fires.corpse_burns.next = now.saturating_add(100);
        let mut active = HashSet::new();
        let mut sites = self
            .fires
            .flames
            .keys()
            .chain(
                self.fires
                    .campfires
                    .iter()
                    .filter_map(|(at, camp)| (camp.lit && camp.flame.is_some()).then_some(at)),
            )
            .copied()
            .collect::<Vec<_>>();
        // IsoDeadBody.Burn pauses its timer on cold squares. Recheck a
        // paused body periodically so removal or pickup also drops the timer.
        sites.extend(self.fires.corpse_burns.progress.keys().map(|(at, _)| *at));
        sites.sort_unstable();
        sites.dedup();
        for at in sites {
            let count = self.inventory.corpses_on(at.0, at.1, at.2);
            if count == 0 {
                continue;
            }
            let burning = self.live_flame_contact(at);
            // Reverse index order keeps remaining entries valid during compaction.
            for index in (0..count).rev() {
                let square = CorpseSquare {
                    x: at.0,
                    y: at.1,
                    z: at.2,
                    index: index as _,
                };
                let Some(bytes) = self.inventory.store().get(&Key::CorpseAppearance(square)) else {
                    continue;
                };
                let Ok((id, kind)) = DeadBody::saved_id(&bytes) else {
                    continue;
                };
                let timers = &mut self.fires.corpse_burns.progress;
                if !burning && !timers.contains_key(&(at, id)) {
                    continue;
                }
                active.insert((at, id));
                if !timers.entry((at, id)).or_default().update(
                    burning,
                    self.world_age,
                    self.sandbox.minutes_per_day(),
                ) {
                    continue;
                }
                let Ok(human) = DeadBody::saved_human(&bytes) else {
                    continue;
                };
                let character = if let Some(human) = human {
                    let next = self.reanimations.cancel_waiting(id);
                    let mut writes = vec![self.world_age_write()];
                    if let Some(state) = &next {
                        writes.push(state.write());
                    }
                    if self.retire_burned(square, writes).is_err() {
                        continue;
                    }
                    if let Some(state) = next {
                        self.reanimations = state;
                    }
                    if human.was_zombie {
                        CHARACTER_ZOMBIE
                    } else {
                        CHARACTER_PLAYER
                    }
                } else {
                    if self
                        .retire_ground_carcass_with(id, |game, writes| {
                            game.retire_burned(square, writes)
                        })
                        .is_err()
                    {
                        continue;
                    }
                    0
                };
                self.publish_retired_body(square, id, kind, character);
                active.remove(&(at, id));
            }
        }
        self.fires
            .corpse_burns
            .progress
            .retain(|key, _| active.contains(key));
    }

    fn retire_burned(
        &mut self,
        square: CorpseSquare,
        writes: Vec<StoreWrite>,
    ) -> Result<(), &'static str> {
        let at = (square.x, square.y, square.z);
        let mut rows = self.objects_on_site(at);
        if rows.iter().any(|r| r.name == "burnedCorpse") {
            return self
                .inventory
                .retire_corpse(square, writes)
                .map_err(|_| "cannot retire corpse");
        }
        let mut rng = self.bite_rng.clone();
        let name = format!("floors_burnt_01_{}", 1 + rng.below(2));
        let sprite = self
            .map
            .as_ref()
            .and_then(|m| m.tiles().sprite_id(&name))
            .ok_or("missing burned sprite")?;
        let index = self.site(at).ok_or("missing square")?.sprites.len() + rows.len();
        let mut body = vec![0x18];
        put_utf(&mut body, "burnedCorpse");
        put_i32(&mut body, sprite);
        let row = Object {
            id: self.next_object_id().ok_or("missing marker ID")?,
            name: "burnedCorpse".into(),
            sprite,
            health: 1,
            max_health: 1,
            form: Form::Fixture {
                class: 0,
                special: false,
                header: 4,
                body,
            },
        };
        rows.push(row.clone());
        self.commit_topology_records(
            vec![(at, rows)],
            &[],
            writes,
            None,
            |inventory, records, _| inventory.retire_corpse(square, records),
        )?;
        self.bite_rng = rng;
        self.tell_topology_added(at, index, &row);
        Ok(())
    }
}

#[test]
fn interrupted_corpse_burn_counts_only_time_in_fire() {
    let mut timer = Exposure::default();
    assert!(!timer.update(true, 0.0, 60.0));
    assert!(!timer.update(true, 6.0 / 150.0, 60.0));
    assert!(!timer.update(false, 0.1, 60.0));
    assert!(!timer.update(true, 1.0, 60.0));
    assert!(!timer.update(true, 1.0 + 3.9 / 150.0, 60.0));
    assert!(timer.update(true, 1.0 + 4.1 / 150.0, 60.0));
}
