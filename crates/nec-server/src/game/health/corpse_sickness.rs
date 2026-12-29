use std::collections::HashMap;

use nec_game::{
    condition::{self, MAX_CORPSE_SICKNESS_COUNT, REFERENCE_UPDATE_MULTIPLIER},
    inventory::ItemEdit,
    item_build::{DEFAULT_USE_DELTA, FILTER_TYPE_KEY, TANK_TYPE_KEY, USED_DELTA_KEY},
};
use nec_proto::{inventory::ContainerId, item::ItemRecord, PacketType};

use super::{armor::Armor, Game, Target};

pub(super) type CorpseSquares = HashMap<(i32, i32, i32), Vec<(i32, i32, usize)>>;

impl Game {
    pub(crate) fn on_scba_activated(&mut self, player: i16, payload: &[u8]) {
        let Ok(payload) = <&[u8; 11]>::try_from(payload) else {
            return;
        };
        let wire_player = i16::from_be_bytes([payload[0], payload[1]]);
        if !self.wire_player_is(player, wire_player)
            || self.dead.contains(&player)
            || !self.health_sync.contains_key(&player)
        {
            return;
        }
        let id = i32::from_be_bytes([payload[2], payload[3], payload[4], payload[5]]);
        let activated = match payload[6] {
            0 => false,
            1 => true,
            _ => return,
        };
        let Some(inventory) = self.inventory.player_inventory(player) else {
            return;
        };
        let Some(item) = inventory.items.iter().find(|item| item.id() == id) else {
            return;
        };
        let Some(info) = self.inventory.catalog().info(item.registry_id()) else {
            return;
        };
        if !info.script.tags.iter().any(|tag| tag == "base:scba") {
            return;
        }
        let worn = self
            .worn_garments
            .get(&player)
            .is_some_and(|garments| garments.iter().any(|garment| garment.item_id == id));
        if activated
            && (!worn
                || !item.mod_data().is_some_and(|data| {
                    data.get_str(TANK_TYPE_KEY)
                        .is_some_and(|tank| tank != "none")
                        && data
                            .get_num(USED_DELTA_KEY)
                            .is_some_and(|charge| charge > 0.0)
                }))
        {
            self.send_scba_activation(player, item);
            return;
        }
        if let Some(updated) = item.with_activated_state(activated) {
            if self.commit_respirator(player, &updated) {
                self.send_scba_activation(player, &updated);
            }
        }
    }

    pub(super) fn advance_scba(&mut self, player: i16, updates: u64, speed: f32) {
        let Some(worn) = self.worn_garments.get(&player) else {
            return;
        };
        if !worn
            .iter()
            .any(|item| matches!(item.location.as_str(), "base:scba" | "base:fullsuithead"))
        {
            return;
        }
        let Some(inventory) = self.inventory.player_inventory(player) else {
            return;
        };
        let catalog = self.inventory.catalog();
        let active = worn.iter().find_map(|garment| {
            let item = inventory
                .items
                .iter()
                .find(|item| item.id() == garment.item_id)?;
            let info = catalog.info(item.registry_id())?;
            (item.activated() && info.script.tags.iter().any(|tag| tag == "base:scba"))
                .then_some(item)
        });
        let Some(item) = active else { return };
        let mut data = item.mod_data().unwrap_or_default();
        let tank = data.get_str(TANK_TYPE_KEY).filter(|tank| *tank != "none");
        let charge = data.get_num(USED_DELTA_KEY).unwrap_or_default() as f32;
        let next = tank
            .and_then(|tank| {
                catalog
                    .lookup(tank)
                    .or_else(|| catalog.lookup(&format!("Base.{tank}")))
            })
            .and_then(|id| catalog.info(id))
            .map_or(0.0, |info| {
                let use_delta = info.script.use_delta.unwrap_or(DEFAULT_USE_DELTA);
                (charge - 0.001 * use_delta * REFERENCE_UPDATE_MULTIPLIER * speed * updates as f32)
                    .max(0.0)
            });
        data.insert_num(USED_DELTA_KEY, f64::from(next));
        let Some(updated) = item
            .with_mod_data(&data)
            .and_then(|item| item.with_activated_state(next > 0.0))
        else {
            return;
        };
        if self.commit_respirator(player, &updated) {
            if next == 0.0 {
                self.send_scba_activation(player, &updated);
            }
            self.send_respiration_charge(player, &updated);
        }
    }

    // Stock drains SCBA before checking protection, but the last fraction
    // of a mask filter still protects for the update that consumes it.
    pub(super) fn protected_from_exhaust(&mut self, player: i16, speed: f32) -> bool {
        let Some(worn) = self.worn_garments.get(&player) else {
            return false;
        };
        if worn.is_empty() {
            return false;
        }
        let Some(inventory) = self.inventory.player_inventory(player) else {
            return false;
        };
        let catalog = self.inventory.catalog();
        for garment in worn {
            let Some(item) = inventory.items.iter().find(|i| i.id() == garment.item_id) else {
                continue;
            };
            let Some(info) = catalog.info(item.registry_id()) else {
                continue;
            };
            let Some(mut data) = item.mod_data() else {
                continue;
            };
            let charge = data.get_num(USED_DELTA_KEY).unwrap_or_default() as f32;
            if charge <= 0.0 {
                continue;
            }
            let tagged = |tag| info.script.tags.iter().any(|t| t == tag);
            if tagged("base:scba")
                && item.activated()
                && data
                    .get_str(TANK_TYPE_KEY)
                    .is_some_and(|tank| tank != "none")
            {
                return true;
            }
            if !tagged("base:gasmask")
                && !tagged("base:respirator")
                && !tagged("base:improvisedgasmask")
            {
                continue;
            }
            let Some(filter) = data.get_str(FILTER_TYPE_KEY).filter(|v| *v != "none") else {
                continue;
            };
            if let Some(filter) = catalog
                .lookup(filter)
                .or_else(|| catalog.lookup(&format!("Base.{filter}")))
                .and_then(|id| catalog.info(id))
            {
                let drain = 0.01
                    * filter.script.use_delta.unwrap_or(DEFAULT_USE_DELTA)
                    * REFERENCE_UPDATE_MULTIPLIER
                    * speed;
                data.insert_num(USED_DELTA_KEY, f64::from((charge - drain).max(0.0)));
                if let Some(updated) = item.with_mod_data(&data) {
                    if self.commit_respirator(player, &updated) {
                        self.send_respiration_charge(player, &updated);
                    }
                }
            }
            return true;
        }
        false
    }

    fn commit_respirator(&mut self, player: i16, item: &ItemRecord) -> bool {
        self.inventory
            .apply_item_edits(
                &[ItemEdit {
                    container: ContainerId::PlayerInventory { player },
                    remove: Some(item.id()),
                    insert: Some(item.clone()),
                }],
                Vec::new(),
            )
            .is_ok()
    }

    fn send_scba_activation(&mut self, player: i16, item: &ItemRecord) {
        let mut payload = player.to_be_bytes().to_vec();
        payload.extend(item.id().to_be_bytes());
        payload.push(u8::from(item.activated()));
        payload.extend(
            item.base_fields()
                .and_then(|fields| fields.uses)
                .unwrap_or(1)
                .to_be_bytes(),
        );
        self.push(
            Target::Player(player),
            PacketType::SyncItemActivated,
            payload,
        );
    }

    pub(super) fn send_respiration_charge(&mut self, player: i16, item: &ItemRecord) {
        let Some(data) = item.mod_data() else { return };
        let minute = (self.world_age * 60.0).floor() as u64;
        if self
            .respirator_charge_sync
            .insert((player, item.id()), minute)
            == Some(minute)
            && data.get_num(USED_DELTA_KEY) != Some(0.0)
        {
            return;
        }
        let container = ContainerId::PlayerInventory { player };
        let mut packet = container.encode();
        packet.extend(item.id().to_be_bytes());
        data.write(&mut packet);
        self.push(Target::Player(player), PacketType::SyncItemModData, packet);
    }

    pub(super) fn sample_corpse_sickness(
        &mut self,
        player: i16,
        updates: u64,
        squares: &mut CorpseSquares,
    ) -> f32 {
        let impact = self.sandbox.decaying_corpse_health_impact;
        if impact == 1
            || !self.positions.contains_key(&player)
            || !self.bodies.contains_key(&player)
        {
            self.corpse_sickness_rates.remove(&player);
            return 0.0;
        }
        let raw_rate = self
            .health_rules
            .corpse_sickness_rate(self.nearby_corpse_count(player, squares), impact);
        if raw_rate == 0.0 {
            self.corpse_sickness_rates.remove(&player);
            return 0.0;
        }

        let (defense, final_defense) = Armor::read(self, player).map_or((0.0, 0.0), |mut armor| {
            let mut total_defense = 0.0;
            let mut final_defense = 0.0;
            for _ in 0..updates {
                final_defense = armor.corpse_sickness_defense(
                    self.inventory.catalog(),
                    &self.health_rules,
                    raw_rate,
                );
                total_defense += final_defense;
            }
            if armor.changed() {
                let edits: Vec<_> = armor.item_edits(player).collect();
                if self.inventory.apply_item_edits(&edits, Vec::new()).is_ok() {
                    armor.publish_corpse_filters(self, player);
                }
            }
            (total_defense / updates as f32, final_defense)
        });
        let body = &self.bodies[&player].condition;
        let rate = condition::corpse_sickness_after_protection(body, raw_rate, defense);
        let final_rate = condition::corpse_sickness_after_protection(body, raw_rate, final_defense);
        if final_rate > 0.0 {
            self.corpse_sickness_rates.insert(player, final_rate);
        } else {
            self.corpse_sickness_rates.remove(&player);
        }
        rate
    }

    fn nearby_corpse_count(&self, player: i16, squares: &mut CorpseSquares) -> usize {
        let (x, y, z) = self.positions[&player];
        let (x, y, z) = (x.floor() as i32, y.floor() as i32, z.floor() as i32);
        let (wx, wy) = (x.div_euclid(8), y.div_euclid(8));
        let building_at = |x, y| self.map.as_ref()?.building_id_at(x, y, z);
        let building = building_at(x, y);
        let mut count = 0;
        let nearby = squares
            .entry((wx, wy, z))
            .or_insert_with(|| self.inventory.store().nearby_corpse_squares(wx, wy, z));
        for &(x, y, bodies) in nearby.iter() {
            if building_at(x, y) == building {
                count += bodies;
                if count >= MAX_CORPSE_SICKNESS_COUNT {
                    return MAX_CORPSE_SICKNESS_COUNT;
                }
            }
        }
        if self.sandbox.zombie_health_impact {
            let (origin_x, origin_y) = (wx * 8, wy * 8);
            for id in self.zombies.ids_inside((
                (origin_x - 12) as f32,
                (origin_y - 12) as f32,
                (origin_x + 13) as f32,
                (origin_y + 13) as f32,
            )) {
                let Some(zombie) = self.zombies.packet(id) else {
                    continue;
                };
                let (x, y) = (zombie.x.floor() as i32, zombie.y.floor() as i32);
                if i32::from(zombie.z.unwrap_or_default()) == z
                    && (x - origin_x).abs() <= 12
                    && (y - origin_y).abs() <= 12
                    && building_at(x, y) == building
                {
                    count += 1;
                    if count >= MAX_CORPSE_SICKNESS_COUNT {
                        break;
                    }
                }
            }
        }
        count
    }
}
