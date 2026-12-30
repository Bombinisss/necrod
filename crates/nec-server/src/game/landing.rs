//! Authoritative landing effects, committed before they are published.

use std::collections::HashMap;

use super::{ground_add_packet, health::armor::Armor, worn_indices, Game, Target};
use nec_game::{
    body_damage::{BodyHealth, Part},
    condition,
    falling::{self, LandingInputs},
    loot::Rng,
};
use nec_proto::{
    inventory::{self, ContainerId},
    PacketType,
};

impl Game {
    fn supporting_drop_floor(&self, x: i32, y: i32, z: i8, lowest: i8) -> Option<i8> {
        let Some(map) = self.map.as_ref() else { return Some(z) };
        let tiles = map.tiles();
        (lowest..=z).rev().find(|&level| {
            let at = (x, y, i32::from(level));
            self.site(at).is_some_and(|square| tiles.supports_standing(&square.sprites))
                || self.object_rows(at).iter().any(|object| tiles.supports_standing(&[object.sprite]))
        })
    }

    /// IsoGameCharacter.die applies IsoMovingObject.getFallZ before
    /// building the death packet, corpse inventory and reanimation entry.
    pub(super) fn player_death_height(&self, x: f32, y: f32, z: f32) -> f32 {
        let Some(map) = self.map.as_ref() else { return z };
        let (gx, gy) = (x.floor() as i32, y.floor() as i32);
        let Some(level) = self.supporting_drop_floor(
            gx, gy, z.floor() as i8, nec_world::cell::LOWEST_LEVEL as i8,
        ) else {
            return z;
        };
        let at = (gx, gy, i32::from(level));
        let mut sprites = self.site(at).map_or_else(Vec::new, |square| square.sprites);
        sprites.extend(self.object_rows(at).iter().map(|object| object.sprite));
        f32::from(level) + map.tiles().apparent_floor_height(&sprites, x.fract(), y.fract())
    }

    fn held_item_offsets(
        &self,
        ids: &[i32],
        at: (i32, i32, i8),
        rng: &mut Rng,
    ) -> HashMap<i32, (f32, f32, f32)> {
        let at = (at.0, at.1, i32::from(at.2));
        let mut sprites = self.site(at).map_or_else(Vec::new, |square| square.sprites);
        sprites.extend(self.object_rows(at).iter().map(|object| object.sprite));
        ids.iter().map(|&id| {
            let x = 0.1 + 0.8 * condition::random_unit(rng);
            let y = 0.1 + 0.8 * condition::random_unit(rng);
            let z = self.map.as_ref().map_or(0.0, |map| map.tiles().apparent_floor_height(&sprites, x, y));
            (id, (x, y, z))
        }).collect()
    }

    pub(crate) fn on_drop_held_items(&mut self, player: i16, payload: &[u8]) {
        let Ok(request) = nec_proto::equip::DropHeldItems::decode(payload) else {
            return;
        };
        if !self.wire_player_is(player, request.player)
            || self.dead.contains(&player)
            || self.pending_player_deaths.contains_key(&player)
        {
            return;
        }
        if request.target.is_some() {
            if let Err(error)=self.launch_player_projectile(player,request,self.now_ms()) {
                eprintln!("player {player} throw rejected: {error}");
            }
            return;
        }
        let Some(&(x, y, z)) = self.positions.get(&player) else {
            return;
        };
        let (gx, gy, gz) = request.position;
        if (x - gx as f32 - 0.5).abs() > 2.0
            || (y - gy as f32 - 0.5).abs() > 2.0
            || (z - f32::from(gz)).abs() > 1.0
        {
            return;
        }
        let Some(gz) = self.supporting_drop_floor(gx, gy, gz, 0) else {
            return;
        };
        let hands = self.hands.get(&player).copied().unwrap_or((-1, -1));
        let mut ids = Vec::new();
        for (index, id) in [(1, hands.0), (2, hands.1)] {
            if request.flags & index != 0 && id >= 0 && !ids.contains(&id) {
                ids.push(id);
            }
        }
        if ids.is_empty() {
            return;
        }
        let next = (
            if ids.contains(&hands.0) { -1 } else { hands.0 },
            if ids.contains(&hands.1) { -1 } else { hands.1 },
        );
        let Some(write) = self
            .bodies
            .get(&player)
            .and_then(|body| self.profile_write_with_hands(player, body, next))
        else {
            return;
        };
        let mut rng = self.bite_rng.clone();
        let offsets = self.held_item_offsets(&ids, (gx, gy, gz), &mut rng);
        let Ok(dropped) =
            self.inventory
                .drop_player_items(player, &ids, (gx, gy, gz), |id| offsets[&id], vec![write])
        else {
            return;
        };
        self.bite_rng = rng;
        self.push(
            Target::Player(player),
            PacketType::RemoveInventoryItemFromContainer,
            inventory::encode_remove_items(&ContainerId::PlayerInventory { player }, &ids),
        );
        for (index, item) in dropped {
            self.push(
                Target::Near,
                PacketType::AddItemToMap,
                ground_add_packet(item.drop_time.unwrap_or(-1.0), gx, gy, i32::from(gz), index, item.offset, item.record),
            );
        }
        self.transferred_attachment_links(player, &ids);
        if self.set_hotbar_aware_hands(player, next) {
            self.send_equip(player, Target::Near);
        }
        if let Some(worn) = self.worn_garments.get(&player).cloned() {
            if worn.iter().any(|garment| ids.contains(&garment.item_id)) {
                let remaining = worn
                    .into_iter()
                    .filter(|garment| !ids.contains(&garment.item_id))
                    .collect();
                if let Some(inventory) = self.inventory.player_inventory(player) {
                    let _ = self.save_and_sync_worn(player, &inventory.items, remaining);
                }
            }
        }
        self.sync_carry_change(player);
    }

    pub(super) fn apply_landing(
        &mut self,
        player: i16,
        position: [f32; 3],
        impact: f32,
        climbing: bool,
        exit: Option<&[u8]>,
    ) -> bool {
        let Some(mut body) = self.bodies.get(&player).cloned() else {
            return false;
        };
        let Some((capacity, _, weight)) = self.player_carry_sample(player) else {
            return false;
        };
        let at = (
            position[0].floor() as i32,
            position[1].floor() as i32,
            position[2].floor() as i32,
        );
        let natural = self.map.as_ref().is_some_and(|map| {
            self.site(at)
                .is_some_and(|site| map.tiles().soft_landing_floor(&site.sprites))
        });
        let fitness = nec_proto::health::perk_level(body.condition.fitness_xp, true);
        let nimble = nec_proto::health::perk_level(
            *body.condition.other_skill_xp.get("Nimble").unwrap_or(&0.0),
            false,
        );
        let has = |trait_name| condition::has_trait(&body.condition, trait_name);
        let weight_trait_multiplier = if has("obese") || has("emaciated") {
            1.4
        } else if has("overweight") || has("very underweight") {
            1.2
        } else {
            1.0
        };
        let mut input = LandingInputs {
            impact,
            carried_weight: weight,
            capacity: capacity as f32,
            fitness,
            nimble,
            natural_floor: natural,
            weight_trait_multiplier,
            randomizer: 1.0,
            unscratch: false,
            climbing,
            ragdoll: false,
        };
        let mut rng = self.bite_rng.clone();
        let mut dirt_rng = rng.clone();
        let mut helmet = None;
        let mut armor = None;
        let mut sync_kneeling_visuals = false;
        let mut kneeling_voice = None;
        let outcome = falling::resolve_landing(
            &mut input,
            &mut body,
            self.sandbox.injury_severity,
            self.sandbox.bone_fracture,
            &mut rng,
            |hard, body, rng| {
                let kneel = hard && !self.player_god_mode(player);
                if !hard || kneel {
                    helmet = self.roll_landing_headgear(player, hard, rng);
                }
                if kneel {
                    armor = Armor::read(self, player);
                    if let (Some(armor), Some(helmet)) = (&mut armor, helmet) {
                        armor.forget_dropped_wear(&[helmet]);
                    }
                    (sync_kneeling_visuals, kneeling_voice) =
                        self.apply_landing_kneel(body, armor.as_mut(), nimble, rng, &mut dirt_rng);
                }
            },
        );
        // Stock DoLand calls BodyDamage.Update before checking for death.
        // Restore the staged body before committing drops or queuing a corpse.
        if self.player_god_mode(player) && outcome.health_reduction > 0.0 {
            body.condition.restore_full_health();
        }
        let dead = body.overall() <= 0.0;
        let hands = self.hands.get(&player).copied().unwrap_or((-1, -1));
        let drop_z = i8::try_from(at.2).ok().filter(|_| dead || outcome.try_drop_helmet).and_then(|z| {
            self.supporting_drop_floor(at.0, at.1, z, nec_world::cell::LOWEST_LEVEL as i8)
                .or(Some(z))
        });
        let mut ids = Vec::new();
        // Stock dedicated only drops a remote player's hand items on death.
        if dead && drop_z.is_some_and(|z| self.supporting_drop_floor(at.0, at.1, z, 0) == Some(z)) {
            for id in [hands.0, hands.1] {
                if id >= 0 && !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
        let helmet = helmet.filter(|_| drop_z.is_some());
        let hand_drops: Vec<_> = ids.iter().copied().filter(|id| Some(*id) != helmet).collect();
        if let Some(helmet) = helmet.filter(|id| !ids.contains(id)) {
            ids.push(helmet);
        }
        let next_hands = (
            if ids.contains(&hands.0) { -1 } else { hands.0 },
            if ids.contains(&hands.1) { -1 } else { hands.1 },
        );
        let mut armor = armor.as_mut().filter(|armor| armor.changed() || sync_kneeling_visuals);
        if let Some(armor) = armor.as_deref_mut() {
            armor.forget_dropped_wear(&ids);
        }
        let Some(write) = self.profile_write_with_visual(
            player, &body, next_hands, armor.as_ref().map(|armor| armor.skin.as_slice()),
        ) else {
            return false;
        };
        let edits = armor.as_ref().map_or_else(Vec::new, |armor| armor.item_edits(player).collect());
        let dropped = if ids.is_empty() {
            if self.inventory.apply_item_edits(&edits, vec![write]).is_err() {
                return false;
            }
            Vec::new()
        } else {
            let Some(z) = drop_z else {
                return false;
            };
            let offsets = if hand_drops.is_empty() {
                HashMap::new()
            } else {
                self.held_item_offsets(&hand_drops, (at.0, at.1, z), &mut rng)
            };
            let helmet_offset = if helmet.is_some() {
                let x = position[0] - at.0 as f32;
                let y = position[1] - at.1 as f32;
                let square = (at.0, at.1, i32::from(z));
                let mut sprites = self.site(square).map_or_else(Vec::new, |square| square.sprites);
                sprites.extend(self.object_rows(square).iter().map(|object| object.sprite));
                let height = self.map.as_ref().map_or(0.0, |map| {
                    map.tiles().apparent_floor_height(&sprites, x, y)
                });
                (x, y, height)
            } else {
                (0.0, 0.0, 0.0)
            };
            match self.inventory.drop_player_items_with_edits(
                player,
                &ids,
                (at.0, at.1, z),
                |id| offsets.get(&id).copied().unwrap_or(helmet_offset),
                edits,
                vec![write],
            ) {
                Ok(dropped) => dropped,
                Err(error) => {
                    eprintln!("could not commit landing for player {player}: {error:?}");
                    return false;
                }
            }
        };
        self.bite_rng = rng;
        self.bodies.insert(player, body);
        if let Some(z) = drop_z.filter(|_| !ids.is_empty()) {
            let container = ContainerId::PlayerInventory { player };
            if !hand_drops.is_empty() {
                self.push(
                    Target::Player(player),
                    PacketType::RemoveInventoryItemFromContainer,
                    inventory::encode_remove_items(&container, &hand_drops),
                );
            }
            for (index, item) in dropped {
                if Some(item.record.id()) == helmet {
                    // This stock packet removes worn clothing and creates the
                    // client's floor item when its falling animation finishes.
                    let mut payload = vec![0]; // Player, rather than zombie.
                    payload.extend(player.to_be_bytes());
                    payload.extend((at.0 as f32 + item.offset.0).to_be_bytes());
                    payload.extend((at.1 as f32 + item.offset.1).to_be_bytes());
                    payload.extend((f32::from(z) + item.offset.2).to_be_bytes());
                    let record = item.record.as_bytes();
                    payload.extend((record.len() as i32).to_be_bytes());
                    payload.extend_from_slice(record);
                    for peer in self.zombie_connections() {
                        let range = f32::from(peer.relevant_range) * 8.0;
                        if peer.relevant_to(position[0], position[1], range) {
                            self.push(
                                Target::Player(peer.id),
                                PacketType::ZombieHelmetFalling,
                                payload.clone(),
                            );
                        }
                    }
                } else {
                    self.push(
                        Target::Near,
                        PacketType::AddItemToMap,
                        ground_add_packet(item.drop_time.unwrap_or(-1.0), at.0, at.1, i32::from(z), index, item.offset, item.record),
                    );
                }
            }
            self.transferred_attachment_links(player, &ids);
            if self.set_hotbar_aware_hands(player, next_hands) {
                self.send_equip(player, Target::Near);
            }
            if let Some(worn) = self.worn_garments.get(&player).cloned() {
                let remaining: Vec<_> = worn
                    .into_iter()
                    .filter(|item| !ids.contains(&item.item_id))
                    .collect();
                if let Some(inventory) = self.inventory.player_inventory(player) {
                    let indices = worn_indices(&inventory.items, &remaining);
                    self.garments
                        .insert(player, self.inventory.garments(player, &indices));
                    let payload = nec_proto::equip::encode_sync_clothing_with_patches(
                        player,
                        &remaining,
                        |id| {
                            let item = inventory.items.iter().find(|item| item.id() == id)?;
                            item.clothing()
                                .or_else(|| Some(item.alarm_clothing()?.clothing))?
                                .patches
                        },
                    );
                    self.worn_garments.insert(player, remaining);
                    self.push(Target::Near, PacketType::SyncClothing, payload);
                }
            }
            self.sync_carry_change(player);
        }
        if let Some(armor) = armor {
            armor.apply_committed(self, player);
            if sync_kneeling_visuals {
                armor.publish(self, player);
            }
        }
        let body = &self.bodies[&player];
        if dead {
            // Stock syncs the landing wounds even when the impact kills the player.
            let capacity = condition::carry_capacity(body);
            let rate = self.corpse_sickness_rates.get(&player).copied().unwrap_or_default();
            let damage = body.condition.body.player_damage(player, capacity, rate);
            self.push(Target::Player(player), PacketType::PlayerDamage, damage);
        }
        self.sync_injury(player);
        if let Some(voice) = kneeling_voice {
            self.emit_character_voice(player, voice);
        }
        if outcome.health_reduction > 0.0
            && falling::severity(impact) == falling::Severity::Lethal
            && !input.unscratch
        {
            self.save_impact_floor_blood(&[position; 4]);
        }
        if dead {
            // Stock processes the impact on exit but PlayerOnGroundState calls
            // die() after knockdown. In discoverfall the gap was 1,001 ms.
            // DeadCharacterPacket checks the square, not interpolated Z, so
            // publishing death immediately can leave the corpse in midair.
            if let Some(exit) = exit {
                self.positions.insert(player, (position[0], position[1], position[2]));
                self.queue_impact_death(player, (-1, 0));
                let idle = nec_proto::player_state::idle_entry(player, position);
                for observer in self.zombie_connections() {
                    if observer.id != player
                        && self.remote_players.contains(&(observer.id, player))
                        && observer.relevant_to(
                            position[0], position[1], f32::from(observer.relevant_range) * 8.0,
                        )
                    {
                        self.push(Target::Player(observer.id), PacketType::State, exit.to_vec());
                        self.push(Target::Player(observer.id), PacketType::State, idle.clone());
                    }
                }
            } else {
                self.kill_player_by(player, (-1, 0), 0.0);
            }
        }
        true
    }

    fn roll_landing_headgear(&mut self, player: i16, hard: bool, rng: &mut Rng) -> Option<i32> {
        let inventory = self.inventory.player_inventory(player)?;
        let worn = self.worn_garments.get(&player)?;
        worn.iter().find_map(|garment| {
            let item = inventory.items.iter().find(|item| item.id() == garment.item_id)?;
            let info = self.inventory.catalog().info(item.registry_id())?;
            let chance = info.script.chance_to_fall;
            (matches!(info.script.kind.as_str(), "clothing" | "alarmclockclothing")
                && chance > 0
                && rng.below(100) <= chance as u32 + if hard { 40 } else { 0 })
                .then(|| item.id())
        })
    }

    fn apply_landing_kneel(
        &self,
        body: &mut BodyHealth,
        mut armor: Option<&mut Armor>,
        nimble: u8,
        rng: &mut Rng,
        dirt_rng: &mut Rng,
    ) -> (bool, Option<&'static str>) {
        let contact = |rng: &mut Rng| {
            let arm = rng.below(6) as usize;
            Part::ALL[if rng.below(2) == 0 { 11 + rng.below(6) as usize } else { arm }]
        };
        let wound_part = contact(rng);
        let catalog = self.inventory.catalog();
        for _ in 0..4 {
            let part = contact(rng);
            let splats = 2 + rng.below(4);
            if let Some(armor) = armor.as_deref_mut() {
                armor.landing_stain(catalog, part, self.sandbox.clothing_degradation, splats, dirt_rng, true);
            }
        }
        if rng.below(4 + u32::from(nimble)) != 0 {
            return (false, None);
        }
        // Stock rolls for a hand-item drop here, but skips remote hands.
        rng.below(4);
        let defense = armor.as_deref_mut().map_or(0.0, |armor| {
            armor.add_hole(catalog, wound_part, rng);
            armor.blunt_defense(catalog, wound_part)
        });
        if (rng.below(100) as f32) < defense {
            return (true, None);
        }
        if let Some(armor) = armor {
            armor.landing_stain(catalog, wound_part, self.sandbox.clothing_degradation, 5, dirt_rng, false);
        }
        let severity = self.sandbox.injury_severity;
        let voice = if body.part_mut(wound_part).scratched {
            falling::apply_injury(body, falling::LandingInjury {
                part: wound_part, kind: falling::InjuryKind::DeepWound,
            }, severity, rng);
            "PainFromLacerate"
        } else {
            let wound = body.part_mut(wound_part);
            if wound.stitched {
                super::medical::remove_stitch(wound, rng);
            }
            super::medical::expose_wound(wound);
            let mut duration = 7.0 + 8.0 * condition::random_unit(rng);
            if condition::has_trait(&body.condition, "fasthealer") {
                duration = 4.0 + 6.0 * condition::random_unit(rng);
            } else if condition::has_trait(&body.condition, "slowhealer") {
                duration = 15.0 + 10.0 * condition::random_unit(rng);
            }
            let wound = body.part_mut(wound_part);
            wound.scratched = true;
            wound.scratch_time = duration * match severity { 1 => 0.5, 3 => 1.5, _ => 1.0 };
            "PainFromScratch"
        };
        (true, Some(voice))
    }
}
