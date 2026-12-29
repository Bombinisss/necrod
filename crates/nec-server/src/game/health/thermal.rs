use super::armor::{self, Armor};
use super::{Game, Target};
use crate::game::Effect;
use nec_game::condition::{Activity, Exertion};
use nec_game::thermal::loose_clothing::WetDry;
use nec_game::thermal::{self, Enclosure, Exposure, RespiratoryClock, Weather};
use nec_proto::health::thermal::{clothing_wetness, STEP_MS};
use nec_proto::PacketType;
use std::collections::BTreeMap;

mod activity;
mod garment_moves;
mod heat;
mod symptoms;

const CLOTHING_SYNC_MS: u64 = 3_000;

pub(in crate::game) struct Track {
    pub(super) reported_speed_class: Option<usize>,
    respiratory: RespiratoryClock,
    sampled_ms: u64,
    exposure: Option<Exposure>,
    site: Option<([i32; 3], Enclosure)>,
    next_clothing_sync: u64,
    sent_wetness: BTreeMap<i32, f32>,
}

impl Game {
    pub(super) fn start_thermal_clock(&mut self, player: i16, now: u64) {
        if let Some(body) = self.bodies.get_mut(&player) {
            thermal::initialize(&mut body.condition);
            self.thermal_players.insert(
                player,
                Track {
                    reported_speed_class: None,
                    respiratory: RespiratoryClock::default(),
                    sampled_ms: now,
                    exposure: None,
                    site: None,
                    next_clothing_sync: now + CLOTHING_SYNC_MS,
                    sent_wetness: BTreeMap::new(),
                },
            );
        }
    }

    pub(super) fn advance_thermal(
        &mut self,
        player: i16,
        now: u64,
        weather: Weather,
        exertion: Exertion,
        ratio: f32,
        speed: f32,
    ) {
        let Some(mut track) = self.thermal_players.remove(&player) else {
            return;
        };
        let current =
            self.sample_thermal_exposure(player, weather, exertion, ratio, &mut track.site);
        let Some(body) = self.bodies.get(&player) else {
            return;
        };
        let elapsed = now.saturating_sub(track.sampled_ms);
        // Stock samples all characters on the same simulation frame. Derive
        // the phase from this server's clock, even after a rejoin or stall.
        let remainder = track.sampled_ms % u64::from(STEP_MS);
        let mut broke_clothing = false;
        if exertion.god_mode {
            thermal::reset(
                &mut self
                    .bodies
                    .get_mut(&player)
                    .expect("living player")
                    .condition,
            );
        } else if elapsed + remainder >= u64::from(STEP_MS) {
            let mut next = body.clone();
            if let Some(state) = next.condition.body.thermal.as_mut() {
                state.remainder_ms = remainder as u16;
            }
            let mut armor = Armor::read(self, player);
            // The interval uses the last environment but the current world
            // clock. Sleep scales GameTime, not the number of body callbacks.
            let mut exposure = track.exposure.unwrap_or(current);
            exposure.multiplier *= speed;
            exposure.world_seconds_per_step *= speed;
            if let Some(armor) = &mut armor {
                let (worn, loose) = if track.site.is_some_and(|(_, state)| state.known_square) {
                    // Stock flushWetness evaluates cover and rain at the time of the flush.
                    let worn = if current.garment_sheltered {
                        WetDry::Dryer
                    } else {
                        current.rain.map_or(WetDry::Dryer, WetDry::Wetter)
                    };
                    (worn, WetDry::Dryer)
                } else {
                    (WetDry::Unknown, WetDry::Unknown)
                };
                let hands = self.hands.get(&player).copied().unwrap_or((-1, -1));
                broke_clothing = armor.settle_clothing_wetness(
                    self.inventory.catalog(),
                    self.world_age as f32,
                    worn,
                    loose,
                    hands,
                );
            }
            let (ids, mut layers) = armor.as_ref().map_or_else(
                || (Vec::new(), Vec::new()),
                |armor| armor.thermal_layers(self.inventory.catalog()),
            );
            let mut respiratory = track.respiratory;
            let mut rng = self.bite_rng.clone();
            let mut symptom = None;
            thermal::advance_active(
                &mut next.condition,
                elapsed,
                exposure,
                &mut layers,
                |condition, previous_cold, world_seconds| {
                    // The dedicated server relays chat. Its players do not run local chat bubbles.
                    if let Some(event) =
                        respiratory.update(condition, previous_cold, world_seconds, false, &mut rng)
                    {
                        symptom = Some(event);
                    }
                },
            );
            let mut muffler = None;
            let committed = (|| {
                if let Some(armor) = &mut armor {
                    broke_clothing |=
                        armor.apply_thermal_layers(self.inventory.catalog(), &ids, &layers);
                    if symptom.is_some() {
                        muffler = self.prepare_sneeze_muffler(player, armor)?;
                        if let Some(edit) = &muffler {
                            armor.apply_held_item_edit(edit);
                        }
                    }
                }
                if symptom.is_some() || armor.as_ref().is_some_and(Armor::changed) {
                    let edits = muffler.as_ref().map_or(&[][..], std::slice::from_ref);
                    let hands = self.hands_after_edits(player, edits);
                    let write = self.profile_write_with_hands(player, &next, hands).ok_or(
                        nec_game::inventory::Reject::Unsupported("thermal owner profile"),
                    )?;
                    if let Some(armor) = &armor {
                        armor.commit(self, player, vec![write])?;
                        if broke_clothing {
                            armor.publish(self, player);
                        }
                    } else {
                        self.inventory
                            .store_mut()
                            .commit(&[write])
                            .map_err(|error| {
                                nec_game::inventory::Reject::Storage(error.to_string())
                            })?;
                    }
                    if let Some(edit) = muffler.clone() {
                        self.send_medical_edits(player, vec![edit]);
                        self.publish_edited_hands(player, hands);
                    }
                }
                Ok::<_, nec_game::inventory::Reject>(())
            })();
            if let Err(error) = committed {
                eprintln!("could not persist thermal state for player {player}: {error:?}");
                self.thermal_players.insert(player, track);
                return;
            }
            track.respiratory = respiratory;
            self.bite_rng = rng;
            if let Some(event) = symptom {
                self.publish_respiratory_event(player, event, muffler.is_some());
            }
            self.bodies.insert(player, next);
        }
        let state = self.bodies.get_mut(&player).expect("living player")
            .condition.body.thermal.as_mut().expect("thermal clock initialized");
        state.remainder_ms = (now % u64::from(STEP_MS)) as u16;
        track.exposure = Some(current);
        track.sampled_ms = now;
        if now >= track.next_clothing_sync || broke_clothing {
            self.publish_clothing_wetness(player, &mut track);
            track.next_clothing_sync = now.saturating_add(CLOTHING_SYNC_MS);
        }
        self.thermal_players.insert(player, track);
    }

    fn publish_clothing_wetness(&mut self, player: i16, track: &mut Track) {
        let Some(inventory) = self.inventory.player_inventory(player) else {
            return;
        };
        let catalog = self.inventory.catalog();
        let wetness: BTreeMap<_, _> = inventory
            .items
            .iter()
            .filter_map(|item| {
                let script = &catalog.info(item.registry_id())?.script;
                armor::item_wetness(item, script).map(|amount| (item.id(), amount))
            })
            .collect();
        let changed: Vec<_> = wetness
            .iter()
            .filter_map(|(&id, &amount)| {
                track
                    .sent_wetness
                    .get(&id)
                    .is_none_or(|previous| previous.ceil() != amount.ceil())
                    .then_some((id, amount))
            })
            .collect();
        track.sent_wetness = wetness;
        for batch in changed.chunks(usize::from(u8::MAX)) {
            self.push(
                Target::Player(player),
                PacketType::ClothingWetness,
                clothing_wetness(player, batch),
            );
        }
    }

    fn sample_thermal_exposure(
        &mut self,
        player: i16,
        weather: Weather,
        exertion: Exertion,
        ratio: f32,
        cache: &mut Option<([i32; 3], Enclosure)>,
    ) -> Exposure {
        let seat = self.seat_exposure(player);
        let position = seat
            .as_ref()
            .map(|seat| seat.position)
            .or_else(|| self.positions.get(&player).map(|&(x, y, z)| [x, y, z]));
        let square = position.map(|coords| coords.map(|value| value.floor() as i32));
        let mut enclosure = square.map_or(Enclosure::default(), |at| {
            if let Some((known, enclosure)) = cache {
                if *known == at {
                    return *enclosure;
                }
            }
            let enclosure = self.thermal_enclosure(at);
            *cache = Some((at, enclosure));
            enclosure
        });
        enclosure.hydro =
            nec_game::electricity::grid_available(&self.sandbox, self.world_age, false);
        if enclosure.known_square && !enclosure.roof {
            enclosure.roof = square.is_some_and(|[x, y, z]| self.built_roof_above((x, y, z)));
        }
        let garment_sheltered = enclosure.room || enclosure.roof
            || seat.as_ref().is_some_and(|seat| seat.has_roof && seat.windshield_hittable);
        if let Some(seat) = &seat {
            enclosure.vehicle = true;
            enclosure.roof |= seat.has_roof;
        }
        let mut sample = weather.exposure(enclosure);
        sample.garment_sheltered = garment_sheltered;
        sample.broken_windshield_speed =
            seat.as_ref().and_then(|seat| seat.broken_windshield_speed);
        if let Some(at) = square.filter(|_| enclosure.known_square) {
            let (air, wind) = self.local_fire_heat(at, sample.air, sample.air_with_wind);
            let cabin = seat.as_ref().map_or(0.0, |seat| seat.temperature_delta);
            let cabin = if enclosure.room {
                cabin.max(0.0)
            } else {
                cabin
            };
            sample.air = air + cabin;
            sample.air_with_wind = wind + cabin;
        }
        sample.world_seconds_per_step =
            (f64::from(STEP_MS) / 1_000.0 * 1_440.0 / self.sandbox.minutes_per_day()) as f32;
        let hands = self.hands.get(&player).copied().unwrap_or((-1, -1));
        sample.umbrella = [hands.0, hands.1]
            .into_iter()
            .any(|id| id != -1 && self.thermal_rain_protection(player, id));
        let motion_met: f32 = match exertion.activity {
            Activity::Walk if exertion.sneaking => 1.9,
            Activity::Walk => 3.1,
            Activity::Run => 6.9,
            Activity::Sprint => 9.5,
            Activity::Seated => 1.0,
            Activity::Asleep => 0.8,
            _ => 0.0,
        };
        sample.activity_met = motion_met.max(self.action_metabolic_target(player));
        sample.carry_weight_ratio = ratio;
        sample
    }

    pub(in crate::game) fn action_metabolic_target(&self, player: i16) -> f32 {
        // Dedicated NetTimedAction skips Lua update(), but Java BuildAction
        // offers HeavyWork directly. Fitness uses the server's current exercise.
        if self.has_build_action(player)
            || self.timed.iter().any(|action| {
                action.online_id == player && matches!(action.effect, Effect::Fitness(_))
            })
        {
            6.0
        } else {
            0.0
        }
    }

    pub(in crate::game) fn thermal_enclosure(&self, [x, y, level]: [i32; 3]) -> Enclosure {
        let mut enclosure = Enclosure {
            level,
            ..Enclosure::default()
        };
        let Some(map) = &self.map else {
            return enclosure;
        };
        let Some(chunk) = map.chunk(x.div_euclid(8), y.div_euclid(8)) else {
            return enclosure;
        };
        for square in chunk.squares {
            if i32::from(square.x) != x.rem_euclid(8) || i32::from(square.y) != y.rem_euclid(8) {
                continue;
            }
            if square.z == level {
                enclosure.known_square = true;
                enclosure.room = square.room.is_some();
            } else if square.z > 0 && square.z > level {
                enclosure.roof |= square
                    .sprites
                    .iter()
                    .any(|&sprite| map.tiles().blocks_rain(sprite));
            }
        }
        enclosure.roof &= enclosure.known_square;
        enclosure
    }

    fn thermal_rain_protection(&mut self, player: i16, id: i32) -> bool {
        let Some(item) = self.held_item(player, id) else {
            return false;
        };
        let Ok(record) = nec_proto::item::ItemRecord::from_bytes(item) else {
            return false;
        };
        self.inventory
            .catalog()
            .info(record.registry_id())
            .is_some_and(|info| info.script.rain_protection_when_held)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::fixtures::store_with_failure_injection;
    use nec_proto::health::{TEMPERATURE, WETNESS};
    use nec_proto::inventory::ContainerId;
    use nec_proto::Reader;

    fn layer_test_game(data: &nec_game::GameData, store: Box<dyn nec_persist::Store>) -> Game {
        let mut game = Game::new(data.inventory(store, 12));
        game.set_world(data.world.clone());
        game.set_sandbox(nec_game::population::Sandbox::parse(
            "ElecShutModifier = -1,",
        ));
        game
    }

    fn shirt_wetness(game: &mut Game, actor: i16, id: i32) -> f32 {
        let inventory = game.inventory.player_inventory(actor).unwrap();
        let item = inventory.items.iter().find(|item| item.id() == id).unwrap();
        item.clothing().unwrap().wetness.unwrap_or(0.0)
    }

    #[test]
    fn loose_thermal_clothing_follows_ground_rain_carry_drying_and_worn_steps() {
        use nec_proto::inventory::{ItemTransaction, TransactionEntry, TransactionState};
        let media = nec_game::find_media_dir().expect("thermal fixture requires installed assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail_next) =
            store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = layer_test_game(&data, store);
        let desc = nec_proto::player::default_survivor_desc("Loose", "Clothing");
        game.prepare_character(1, "loose-clothes", 0, &[], &desc, &[])
            .unwrap();
        game.player_ready(1, (10755.5, 9413.5, 0.0));
        let owner = ContainerId::PlayerInventory { player: 1 };
        let floor = ContainerId::Floor {
            x: 10755,
            y: 9413,
            z: 0,
            squares: Vec::new(),
        };
        let id = 201;
        let registry = game
            .inventory
            .catalog()
            .lookup("Base.Tshirt_DefaultTEXTURE_TINT")
            .unwrap();
        let item = game.inventory.build_item(registry, id).unwrap();
        game.inventory.insert_item(&owner, item).unwrap();
        let request = |id, source, destination| ItemTransaction {
            id,
            state: TransactionState::Request,
            player: 1,
            entries: vec![TransactionEntry {
                item_id: 201,
                source,
                destination,
            }],
            extra: None,
            direction: None,
            offset: None,
            duration: None,
        };
        let peer = "127.0.0.1:16262".parse().unwrap();
        game.world_age = 1.0;
        game.on_item_transaction(peer, 1, &request(1, owner.clone(), floor.clone()).encode());
        game.tick_inventory_transfers(10_000);
        assert_eq!(
            game.inventory.items_in(&floor).unwrap()[0]
                .clothing()
                .unwrap()
                .last_wetness_update,
            Some(1.0)
        );

        game.world_age = 1.5;
        game.farm_weather_fixture(0.8, false, false);
        game.on_item_transaction(peer, 1, &request(2, floor.clone(), owner.clone()).encode());
        fail_next();
        game.tick_inventory_transfers(10_000);
        assert_eq!(
            game.inventory.items_in(&floor).unwrap()[0]
                .clothing()
                .unwrap()
                .wetness,
            None
        );
        game.on_item_transaction(peer, 1, &request(3, floor, owner).encode());
        game.tick_inventory_transfers(10_000);
        assert!((shirt_wetness(&mut game, 1, id) - 40.0).abs() < 1e-4);

        let exertion = Exertion::default();
        let weather = game.thermal_weather();
        game.world_age = 2.0;
        game.start_thermal_clock(1, 0);
        game.advance_thermal(1, 100, weather, exertion, 0.0, 1.0);
        assert!((shirt_wetness(&mut game, 1, id) - 30.0).abs() < 1e-4);
        game.complete_wear(1, id).unwrap();
        game.advance_thermal(1, 200, weather, exertion, 0.0, 1.0);
        let worn_wetness = shirt_wetness(&mut game, 1, id);
        assert!(worn_wetness >= 30.0);
        let inventory = game.inventory.player_inventory(1).unwrap();
        assert_eq!(
            inventory.items[0].clothing().unwrap().last_wetness_update,
            Some(-1.0)
        );
        game.remove_worn_item(1, id).unwrap();
        game.advance_thermal(1, 300, weather, exertion, 0.0, 1.0);
        assert_eq!(shirt_wetness(&mut game, 1, id), worn_wetness);
        game.world_age = 2.5;
        game.advance_thermal(1, 400, weather, exertion, 0.0, 1.0);
        assert!((shirt_wetness(&mut game, 1, id) - worn_wetness + 10.0).abs() < 1e-4);
    }

    #[test]
    fn thermal_sneezes_commit_the_held_stock_muffler_before_publishing() {
        let media = nec_game::find_media_dir().expect("thermal fixture requires installed assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail_next) =
            store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = layer_test_game(&data, store);
        let descriptor = nec_proto::player::default_survivor_desc("Cold", "Fixture");
        for (id, name, x) in [(1, "cold-owner", 10755.5), (2, "cold-observer", 10756.5)] {
            game.prepare_character(id, name, 0, &[], &descriptor, &[])
                .unwrap();
            game.player_ready(id, (x, 9413.5, 0.0));
        }
        game.remote_players.insert((2, 1));
        let napkins = game
            .inventory
            .catalog()
            .lookup("Base.PaperNapkins2")
            .unwrap();
        let item = game.inventory.build_item(napkins, 71).unwrap();
        assert_eq!(item.base_fields().unwrap().uses.unwrap_or(1), 1);
        let owned = ContainerId::PlayerInventory { player: 1 };
        game.inventory.insert_item(&owned, item).unwrap();
        game.complete_equip(1, 71, false, false).unwrap();
        game.start_thermal_clock(1, 0);
        let illness = &mut game.bodies.get_mut(&1).unwrap().condition.body;
        illness.has_cold = true;
        illness.cold_strength = 50.0;
        illness.sneeze_time = 1;
        let weather = Weather {
            air: 28.0,
            wind: 0.0,
            humidity: 0.4,
            rain: None,
            daylight: 0.5,
        };
        let exertion = Exertion::default();
        game.outbox.clear();
        fail_next();
        game.advance_thermal(1, 100, weather, exertion, 0.0, 1.0);
        assert_eq!(game.hands[&1].1, 71);
        assert_eq!(game.bodies[&1].condition.body.sneeze_time, 1);
        assert!(game.outbox.is_empty());
        game.advance_thermal(1, 200, weather, exertion, 0.0, 1.0);
        assert_eq!(game.hands[&1].1, -1);
        assert!(game.inventory.items_in(&owned).unwrap().is_empty());
        for recipient in [1, 2] {
            assert!(game.outbox.iter().any(|out| {
                out.kind == PacketType::SneezeCough
                    && out.target == Target::Player(recipient)
                    && out.payload[..2] == 1i16.to_be_bytes()
                    && out.payload[2] & 3 == 2
            }));
        }
        game.tick_sounds(200);
        assert!(!game
            .outbox
            .iter()
            .any(|out| out.kind == PacketType::WorldSoundPacket));

        game.outbox.clear();
        for time in (300..=2700).step_by(100) {
            game.advance_thermal(1, time, weather, exertion, 0.0, 1.0);
        }
        game.bodies.get_mut(&1).unwrap().condition.body.sneeze_time = 1;
        game.advance_thermal(1, 2800, weather, exertion, 0.0, 1.0);
        game.tick_sounds(325);
        let world = game
            .outbox
            .iter()
            .find(|out| out.kind == PacketType::WorldSoundPacket)
            .unwrap();
        assert_eq!(
            i32::from_be_bytes(world.payload[12..16].try_into().unwrap()),
            20
        );
        assert_eq!(
            i32::from_be_bytes(world.payload[16..20].try_into().unwrap()),
            25
        );
        assert_eq!(world.payload[31], 0);
    }

    #[test]
    fn thermal_tissue_use_publishes_stock_drainable_fraction() {
        use nec_game::inventory::ItemEdit;

        let media = nec_game::find_media_dir().expect("thermal fixture requires installed assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = layer_test_game(&data, Box::new(nec_persist::MemoryStore::new()));
        let registry = game.inventory.catalog().lookup("Base.Tissue").unwrap();
        let item = game.inventory.build_item(registry, 71).unwrap();
        let item = game.inventory.catalog().with_item_uses(&item, 31).unwrap();
        let container = ContainerId::PlayerInventory { player: 1 };
        let offset = container.encode().len() + 12;
        game.send_medical_edits(1, vec![ItemEdit {
            container,
            remove: Some(71),
            insert: Some(item),
        }]);
        let packet = game.outbox.last().unwrap();
        assert_eq!(packet.kind, PacketType::ItemStats);
        let used_delta = f32::from_be_bytes(packet.payload[offset..offset + 4].try_into().unwrap());
        assert_eq!(used_delta, 31.0 / 32.0);
    }

    #[test]
    fn thermal_room_hydro_switches_at_the_world_cutoff_without_reloading_the_square() {
        let media = nec_game::find_media_dir().expect("thermal fixture requires installed assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = layer_test_game(&data, Box::new(nec_persist::MemoryStore::new()));
        game.set_sandbox(nec_game::population::Sandbox::parse(
            "ElecShutModifier = 1,\nTimeSinceApo = 1,",
        ));
        let weather = Weather {
            air: 8.0,
            wind: 0.25,
            humidity: 0.5,
            rain: None,
            daylight: 0.0,
        };
        let mut cache = None;
        game.positions.insert(1, (10753.5, 9411.5, 0.0));
        assert!(game.thermal_enclosure([10753, 9411, 0]).room);
        game.world_age = 24.0;
        let room_on = game.sample_thermal_exposure(1, weather, Exertion::default(), 1.0, &mut cache);
        assert_eq!(room_on.air, 22.0);
        game.world_age = 24.001;
        let room_off = game.sample_thermal_exposure(1, weather, Exertion::default(), 1.0, &mut cache);
        assert!((room_off.air - 13.6).abs() < 0.0001);
        // ClimateManager.getAirTemperatureForSquare uses global hydro even
        // when an outdoor generator is supplying the room's appliances.
        let room = (10753, 9411, 0);
        let source = (10743, 9404, 0);
        assert!(!game.generator_power_at(room, false));
        let row = crate::game::generators::tests::running_row(&game, 1, 5.0, 24);
        game.commit_topologies(vec![(source, vec![row])], &[], Vec::new()).unwrap();
        assert!(game.generator_power_at(room, false));
        let local = game.sample_thermal_exposure(1, weather, Exertion::default(), 1.0, &mut cache);
        assert_eq!(local.air, room_off.air);
        game.commit_topologies(vec![(source, vec![])], &[], Vec::new()).unwrap();
        assert!(!game.generator_power_at(room, false));
        let restored = game.sample_thermal_exposure(1, weather, Exertion::default(), 1.0, &mut cache);
        assert_eq!(restored.air, room_off.air);
        game.positions.insert(1, (10743.5, 9404.5, 0.0));
        let outdoors = game.sample_thermal_exposure(1, weather, Exertion::default(), 1.0, &mut cache);
        assert_eq!(outdoors.air, 8.0);
    }

    #[test]
    fn thermal_rain_cover_follows_committed_built_roofs_without_movement() {
        use crate::game::topology::{Form, Object};

        let media = nec_game::find_media_dir().expect("thermal fixture requires installed assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail_next) =
            store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = layer_test_game(&data, store);
        let sprite = data.world.tiles().sprite_id("carpentry_02_58").unwrap();
        assert!(data.world.tiles().blocks_rain(sprite));
        let (x, y) = (10755, 9413);
        game.positions
            .insert(1, (x as f32 + 0.5, y as f32 + 0.5, 0.0));
        let roof = Object {
            id: 1,
            name: "WoodFloorLvl1".into(),
            sprite,
            health: 100,
            max_health: 100,
            form: Form::Fixture {
                class: 0,
                special: false,
                header: 0,
                body: Vec::new(),
            },
        };
        let weather = Weather {
            air: 5.0,
            wind: 0.5,
            humidity: 0.8,
            rain: Some(1.0),
            daylight: 0.5,
        };
        let exertion = Exertion::default();
        let mut cache = None;
        let mut sample =
            |game: &mut Game| game.sample_thermal_exposure(1, weather, exertion, 0.0, &mut cache);
        let exposed = sample(&mut game);
        assert!(!exposed.sheltered);
        game.commit_topology((x, y + 1, 1), vec![roof.clone()], &[], vec![])
            .unwrap();
        assert!(!sample(&mut game).sheltered);

        let above = (x, y, 2);
        let mut overhead = roof;
        overhead.id = 2;
        fail_next();
        assert!(game
            .commit_topology(above, vec![overhead.clone()], &[], vec![])
            .is_err());
        assert!(!sample(&mut game).sheltered);
        game.commit_topology(above, vec![overhead], &[], vec![])
            .unwrap();
        let covered = sample(&mut game);
        assert!(covered.sheltered && !covered.room);
        assert_eq!(covered.air_with_wind, exposed.air_with_wind);

        game.commit_topology(above, vec![], &[], vec![]).unwrap();
        assert!(!sample(&mut game).sheltered);
    }

    #[test]
    fn mapped_rain_commits_worn_and_body_wetness_together_and_resumes_cold() {
        let media = nec_game::find_media_dir().expect("thermal fixture requires installed assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let file = std::env::temp_dir().join(format!(
            "necrod-thermal-{}-{}.db",
            std::process::id(),
            crate::server_nanos(),
        ));
        let open = || Box::new(nec_persist::SqliteStore::open(&file).unwrap());
        let (store, fail_next) = store_with_failure_injection(open());
        let mut game = layer_test_game(&data, store);
        let outdoor = [10755, 9413, 0];
        let room = [10748, 9410, 0];
        let outside = game.thermal_enclosure(outdoor);
        assert!(outside.known_square && !outside.room && !outside.roof);
        assert!(game.thermal_enclosure(room).room);

        let shirt = game
            .inventory
            .catalog()
            .lookup("Base.Tshirt_WhiteLongSleeveTINT")
            .unwrap();
        let script = &game.inventory.catalog().info(shirt).unwrap().script;
        assert!(script.insulation > 0.0);
        assert!(script.wind_resistance > 0.0);
        let umbrella = game
            .inventory
            .catalog()
            .lookup("Base.UmbrellaBlack")
            .unwrap();
        assert!(
            game.inventory
                .catalog()
                .info(umbrella)
                .unwrap()
                .script
                .rain_protection_when_held
        );

        let descriptor = nec_proto::player::default_survivor_desc("Thermal", "Fixture");
        for (player, name, at) in [(1, "thermal-owner", outdoor), (2, "thermal-observer", room)] {
            game.prepare_character(player, name, 0, &[], &descriptor, &[])
                .unwrap();
            let location = (at[0] as f32 + 0.5, at[1] as f32 + 0.5, at[2] as f32);
            game.player_ready(player, location);
            let id = 70 + i32::from(player);
            let item = game.inventory.build_item(shirt, id).unwrap();
            game.inventory
                .insert_item(&ContainerId::PlayerInventory { player }, item)
                .unwrap();
            game.complete_wear(player, id).unwrap();
            let (_, layers) = Armor::read(&mut game, player)
                .unwrap()
                .thermal_layers(game.inventory.catalog());
            assert_eq!(layers[0].rain_covered_parts, 7);
            game.start_thermal_clock(player, 0);
        }
        let weather = Weather {
            air: 5.0,
            wind: 0.5,
            humidity: 0.8,
            rain: Some(1.0),
            daylight: 0.5,
        };
        let exertion = Exertion::default();
        game.outbox.clear();
        fail_next();
        game.advance_thermal(1, 100, weather, exertion, 0.0, 1.0);
        assert_eq!(shirt_wetness(&mut game, 1, 71), 0.0);
        assert_eq!(game.bodies[&1].condition.stats[TEMPERATURE], 37.0);
        assert_eq!(game.bodies[&1].condition.stats[WETNESS], 0.0);
        game.advance_thermal(1, 200, weather, exertion, 0.0, 1.0);
        game.advance_thermal(2, 200, weather, exertion, 0.0, 1.0);
        assert!(shirt_wetness(&mut game, 1, 71) > 0.0);
        assert_eq!(shirt_wetness(&mut game, 2, 72), 0.0);
        assert!(game.bodies[&1].condition.stats[WETNESS] > 0.0);
        assert_eq!(game.bodies[&2].condition.stats[WETNESS], 0.0);
        assert!(
            game.bodies[&1].condition.stats[TEMPERATURE]
                < game.bodies[&2].condition.stats[TEMPERATURE]
        );

        let before_move = shirt_wetness(&mut game, 1, 71);
        game.positions.insert(1, (10748.5, 9410.5, 0.0));
        game.advance_thermal(1, 300, weather, exertion, 0.0, 1.0);
        let after_move = shirt_wetness(&mut game, 1, 71);
        assert!(
            after_move > before_move,
            "outdoor exposure applied through the observed transition"
        );
        game.advance_thermal(1, 400, weather, exertion, 0.0, 1.0);
        assert!(shirt_wetness(&mut game, 1, 71) < after_move);

        game.advance_thermal(1, 3_000, weather, exertion, 0.0, 1.0);
        for packet in game
            .outbox
            .iter()
            .filter(|packet| packet.kind == PacketType::ClothingWetness)
        {
            assert_eq!(packet.target, Target::Player(1));
            let mut reader = Reader::new(&packet.payload);
            assert_eq!(reader.i16().unwrap(), 1);
            assert_eq!(reader.u8().unwrap(), 1);
            assert_eq!(reader.i32().unwrap(), 71);
        }
        assert!(game
            .outbox
            .iter()
            .any(|packet| packet.kind == PacketType::ClothingWetness));

        let wetness = shirt_wetness(&mut game, 1, 71);
        let body = game.bodies[&1].condition.clone();
        game.save_profile(1);
        drop(game);
        let mut game = layer_test_game(&data, open());
        let rejoined = game.resume_profile(11, "thermal-owner", 0).unwrap();
        assert_eq!(rejoined.condition, body);
        assert_eq!(shirt_wetness(&mut game, 11, 71), wetness);
        assert!(game.thermal_players.is_empty());
        drop(game);
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn physiology_reads_the_published_air_wind_and_humidity() {
        let mut game = Game::new(nec_game::fixtures::World::new().inventory);
        game.world_age = 24.25;
        let sample = game.thermal_weather();
        let bytes = game.climate_payload();
        let mut reader = Reader::new(&bytes);
        assert_eq!(reader.u8().unwrap(), 0);
        let values = std::array::from_fn::<_, 13, _>(|_| reader.f32().unwrap());
        assert_eq!(sample.air, values[4]);
        assert_eq!(sample.wind, values[6]);
        assert_eq!(sample.humidity, values[12]);
    }
}
