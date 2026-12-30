use super::{animal, Game, Place, Target};
use nec_proto::{animal::TrailerRemoval, PacketType};

pub(in crate::game) struct TrailerInjury(i16, super::Record);

// IsoAnimal.carCrash delegates to AnimalData.getHealthLoss. With no
// resistance allele the stock getter returns the base before division.
fn crash_loss(delta: f32, front: bool, base: f32, resistance: Option<f32>) -> f32 {
    let divisor = if front { 15.0 } else { 30.0 };
    delta * resistance.map_or(base, |value| base * (1.5 - value) / divisor)
}

impl Game {
    // ISVehicleAnimalUI sends BaseVehicle.getId and IsoAnimal.getAnimalID.
    // The latter is a durable ID, unlike the online ID used by animal.kill.
    pub(super) fn kill_trailer_resident(&mut self, actor: i16, command: &nec_proto::table::Command) -> Option<()> {
        if command.args.len() != 2 {
            return None;
        }
        let vehicle = i16::try_from(command.integer("vehicle")?).ok()?;
        let (durable, _, _) = self.animal_trailer(actor, vehicle)?;
        let animal = command.integer("id")?;
        let known = self.animals.known.get(&actor)?;
        let (&id, current) = self.animals.records.iter().find(|(id, record)| {
            record.id == animal && record.place == Place::Trailer(durable) && known.contains(id)
        })?;
        if current.health <= 0. || current.invincible {
            return None;
        }
        // Like crash deaths, leave the body in its slot until an unload.
        let mut next = current.clone();
        next.health = 0.;
        self.commit_animal(id, next, &[], vec![]).ok()?;
        self.publish_animal(id, true);
        Some(())
    }

    // AnimalPacket.isConsistent drops a trailer baseline if the client
    // hasn't installed the vehicle yet. Repeat once after initial streaming,
    // rechecking the recipient, current trailer and live visibility.
    pub(super) fn refresh_trailer_arrivals(&mut self, now: u64) {
        if self.animals.trailer_arrivals.is_empty() {
            return;
        }
        let mut due = std::collections::BTreeMap::<i16, Vec<i16>>::new();
        self.animals.trailer_arrivals.retain(|&(actor, id), &mut (durable, at)| {
            if !self.animals.known.get(&actor).is_some_and(|ids| ids.contains(&id))
                || !self.animals.records.get(&id).is_some_and(|a| a.place == Place::Trailer(durable))
            {
                return false;
            }
            if now < at {
                return true;
            }
            due.entry(actor).or_default().push(id);
            false
        });
        for (actor, mut ids) in due {
            ids.sort_unstable();
            for batch in ids.chunks(20) {
                self.animal_update(actor, batch, &[], true);
            }
        }
    }

    pub(in crate::game) fn stage_trailer_crash(
        &self,
        durable: i32,
        delta: f32,
        front: bool,
        writes: &mut Vec<nec_persist::StoreWrite>,
    ) -> Result<Vec<TrailerInjury>, &'static str> {
        let mut injuries = Vec::new();
        if delta < 2.0 {
            return Ok(injuries);
        }
        for (&id, animal) in &self.animals.records {
            if animal.place != Place::Trailer(durable) || animal.health < 0.0 || animal.invincible {
                continue;
            }
            let species = self
                .animals
                .species
                .get(&animal.kind)
                .ok_or("missing trailer species")?;
            let resistance = match self.animals.live_resistance.get(&animal.id) {
                Some(value) => *value,
                None => Self::select_animal_resistance(animal)?,
            };
            let mut record = animal.clone();
            let scale = if resistance.is_some() { self.animal_speed().health() } else { 1.0 };
            record.health -= crash_loss(delta, front, species.health_loss_multiplier, resistance) * scale;
            if !record.health.is_finite() {
                return Err("invalid trailer health");
            }
            // The body occupies its original trailer slot until unloaded.
            writes.push(record.write()?);
            injuries.push(TrailerInjury(id, record));
        }
        Ok(injuries)
    }

    pub(in crate::game) fn publish_trailer_crash(&mut self, injuries: Vec<TrailerInjury>) {
        for TrailerInjury(id, record) in injuries {
            self.animals.records.insert(id, record);
            self.publish_animal(id, true);
        }
    }

    pub(super) fn publish_mature_animal(&mut self, id: i16) {
        let Place::Trailer(durable) = self.animals.records[&id].place else {
            self.publish_animal_baseline(id);
            return;
        };
        for (actor, runtime) in self.trailer_animal_recipients(id, durable) {
            // The old instance still has the size used by the client's
            // cache. Unlink it before loading the adult under the same ID.
            // Loading into an empty slot calls addAnimalInTrailer/recalc.
            self.push_trailer_removal(actor, actor, id, runtime, TrailerRemoval::Unlink);
            if self.visible_animal(actor, &self.animals.records[&id]) {
                self.animal_update(actor, &[id], &[], true);
            } else {
                self.animals.known.entry(actor).or_default().remove(&id);
            }
        }
    }

    pub(super) fn publish_trailer_departure(
        &mut self,
        id: i16,
        durable: i32,
        actor: i16,
        native_landing: bool,
    ) -> Vec<i16> {
        let recipients = self.trailer_animal_recipients(id, durable);
        for &(observer, runtime) in &recipients {
            // Subtype 3 creates a ground instance at the stock AnimalEntry.
            // A carried, promoted-on-exit, fallback, or unstreamed
            // destination must leave construction to the real destination.
            let ground =
                native_landing && self.visible_animal(observer, &self.animals.records[&id]);
            let (player, removal) = if ground {
                // The stock handler validates its player field but makes no
                // changes to that player. A distant recipient may know the
                // trailer without having the actor's remote player yet.
                let player =
                    if observer == actor || self.remote_players.contains(&(observer, actor)) {
                        actor
                    } else {
                        observer
                    };
                (player, TrailerRemoval::GroundAtEntry)
            } else {
                (observer, TrailerRemoval::Unlink)
            };
            self.push_trailer_removal(observer, player, id, runtime, removal);
            self.animals.known.entry(observer).or_default().remove(&id);
        }
        recipients
            .into_iter()
            .map(|(observer, _)| observer)
            .collect()
    }

    fn trailer_animal_recipients(&self, id: i16, durable: i32) -> Vec<(i16, i16)> {
        self.known_animal_recipients(id)
            .into_iter()
            .filter_map(|actor| {
                self.vehicle_for_animal(actor, durable)
                    .map(|runtime| (actor, runtime))
            })
            .collect()
    }

    fn push_trailer_removal(
        &mut self,
        observer: i16,
        player: i16,
        id: i16,
        runtime: i16,
        removal: TrailerRemoval,
    ) {
        // The default AnimalCommand channel differs from the baseline and
        // inventory channel. These structural messages go ahead of both.
        self.outbox.push(crate::game::Outgoing {
            target: Target::Player(observer),
            kind: PacketType::AnimalCommand,
            payload: animal::trailer_removal(removal, id, player, runtime),
            ordered_with_profile: true,
        });
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::game::animals::{animal_chunk_at, AnimalRules, Job, Operation, Record};
    use crate::game::VehicleRules;
    use nec_game::{fixtures::store_with_failure_injection, GameData};
    use nec_persist::{Key, MemoryStore, StoreWrite};
    use nec_proto::inventory::ContainerId;

    pub(in crate::game::animals) fn shared_livestock_trailer() -> (Game, i16, (i32, i32, i32), impl Fn()) {
        let media = nec_game::find_media_dir().unwrap();
        let data = GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 41));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.load_animals(Some(&media), &data.game_map, AnimalRules::default())
            .unwrap();
        let at = (11_026, 9_426, 0);
        let chunk = animal_chunk_at(at.0, at.1);
        let row = serde_json::json!({
            "durable": 99, "spawn": "", "script": "Base.Trailer_Livestock",
            "position": [11026.5, 9426.5, 0.0], "quaternion": [0.0, 0.0, 0.0, 1.0],
            "skin": 0, "condition": [150, 150], "key_id": 0, "ignition": null,
            "hotwired": false, "alarms": false, "headlights": false, "lightbar": 0,
            "siren": 0, "parts": {}, "towing": null, "moved": false
        });
        game.inventory
            .store_mut()
            .commit(&[StoreWrite::put(
                Key::Meta("m8:vehicle:99".into()),
                serde_json::to_vec(&row).unwrap(),
            )])
            .unwrap();
        game.set_vehicle_content(
            data.vehicles.clone(),
            VehicleRules::default().overlay("CarSpawnRate = 1"),
        )
        .unwrap();
        for player in [1, 2] {
            game.prepare_character(player, &format!("trailer{player}"), 0, &[], &[], &[])
                .unwrap();
            game.positions.insert(player, (11026.5, 9426.5, 0.0));
            game.vehicle_chunk(player, chunk.0, chunk.1);
            game.note_animal_chunk(player, chunk.0, chunk.1);
        }
        game.tick_vehicles();
        let vehicle = game.vehicle_for_animal(1, 99).unwrap();
        (game, vehicle, at, fail)
    }

    #[test]
    fn trailer_editor_binds_durable_animal_to_visible_vehicle_and_keeps_body_inside() {
        use nec_proto::table::{Command, Value};
        let (mut game, vehicle, at, fail) = shared_livestock_trailer();
        game.console_command("adduser trailer1 necrod-fixture");
        game.login_account(1, "127.0.0.1".parse().unwrap(), &nec_proto::Login {
            username: "trailer1".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        }).unwrap();
        game.mark_services_joined(1);
        let mut hen = Record::newborn(1, "hen".into(), at, 0.);
        hen.id = 5332;
        hen.place = Place::Trailer(99);
        game.commit_animal(1, hen, &[], vec![]).unwrap();
        game.tick_animals(0);
        let kill = |v: i16, id: i32| Command {
            slot: 255,
            module: "animal".into(),
            verb: "killInTrailer".into(),
            args: vec![
                (Value::Text("vehicle".into()), Value::Number(v.into())),
                (Value::Text("id".into()), Value::Number(id.into())),
            ],
        };
        let cmd = kill(vehicle, 5332);
        game.on_animal_command(1, &cmd);
        assert!(game.animals.records[&1].health > 0.);
        game.console_command("setrole trailer1 admin");
        game.outbox.clear();
        game.on_animal_command(1, &kill(vehicle, 1));
        game.on_animal_command(1, &kill(-1, 5332));
        game.animals.known.get_mut(&1).unwrap().remove(&1);
        game.on_animal_command(1, &cmd);
        game.animals.known.get_mut(&1).unwrap().insert(1);
        game.animals.records.get_mut(&1).unwrap().invincible = true;
        game.on_animal_command(1, &cmd);
        game.animals.records.get_mut(&1).unwrap().invincible = false;
        fail();
        game.on_animal_command(1, &cmd);
        assert!(game.outbox.is_empty());
        assert!(game.animals.records[&1].health > 0.);
        game.on_animal_command(1, &cmd);
        let resident = &game.animals.records[&1];
        assert_eq!(resident.health, 0.);
        assert_eq!(resident.place, Place::Trailer(99));
        assert!(resident.carcass.is_none());
        for actor in [1, 2] {
            assert!(game.outbox.iter().any(|m| m.target == Target::Player(actor)
                && m.kind == PacketType::AnimalUpdateReliable));
        }
        game.outbox.clear();
        game.on_animal_command(1, &cmd);
        assert!(game.outbox.is_empty());
    }

    #[test]
    fn trailer_crash_matches_stock_health_and_unloads_dead_cargo_once() {
        let (mut game, vehicle, at, fail) = shared_livestock_trailer();
        let exit = game.animal_trailer_entry(vehicle).unwrap();
        for id in 1..=3 {
            let mut hen = Record::newborn(id, "hen".into(), at, 0.0);
            hen.place = Place::Trailer(99);
            hen.health = if id == 1 { 1.0 } else { 0.053333335 };
            game.commit_animal(id, hen, &[], vec![]).unwrap();
            game.animals
                .live_resistance
                .insert(i32::from(id), Some(0.5));
        }
        game.tick_animals(0);
        game.outbox.clear();
        assert_eq!(game.animals.trailer_arrivals.len(), 6);
        game.refresh_trailer_arrivals(1199);
        assert!(game.outbox.is_empty());
        game.animals.known.get_mut(&1).unwrap().remove(&1);
        game.animals.records.get_mut(&2).unwrap().place = Place::Trailer(100);
        game.refresh_trailer_arrivals(1200);
        assert_eq!(game.outbox.len(), 2);
        for (index, message) in game.outbox.iter().enumerate() {
            assert_eq!(message.kind, PacketType::AnimalUpdateReliable);
            assert!(message.ordered_with_profile);
            assert!(message.target == Target::Player(index as i16 + 1));
            assert_eq!(message.payload[4..8], (index as i32 + 1).to_be_bytes());
        }
        game.outbox.clear();
        game.refresh_trailer_arrivals(2400);
        assert!(game.outbox.is_empty());
        game.animals.known.get_mut(&1).unwrap().insert(1);
        game.animals.records.get_mut(&2).unwrap().place = Place::Trailer(99);
        let mut writes = vec![];
        assert!(game
            .stage_trailer_crash(99, 1.999, true, &mut writes)
            .unwrap()
            .is_empty());
        assert!(writes.is_empty());
        assert!((crash_loss(2.0, false, 0.1, Some(1.0)) - 0.1 / 30.0).abs() < 1e-6);
        assert_eq!(
            game.stage_trailer_crash(99, 2.0, false, &mut vec![])
                .unwrap()
                .len(),
            3
        );
        // Stock driver command, frame 170 of the retained-hitch capture.
        let injuries = game
            .stage_trailer_crash(99, 40.56 / 1.3 / 1.3, true, &mut writes)
            .unwrap();
        assert_eq!(game.animal_health(1), Some(1.0));
        assert!(game.outbox.is_empty());
        game.inventory.store_mut().commit(&writes).unwrap();
        game.publish_trailer_crash(injuries);
        assert_eq!(game.animal_health(1), Some(0.84));
        assert!((game.animal_health(2).unwrap() + 0.10666669).abs() < 1e-6);
        for actor in [1, 2] {
            let health: Vec<_> = game
                .outbox
                .iter()
                .filter(|m| {
                    m.kind == PacketType::AnimalUpdateReliable && m.target == Target::Player(actor)
                })
                .map(|m| *m.payload.last().unwrap() as i8)
                .collect();
            assert_eq!(health.len(), 3);
            assert!(health.contains(&84));
            assert_eq!(health.iter().filter(|&&v| v == -10).count(), 2);
        }
        assert_eq!(game.inventory.corpses_on(exit.0, exit.1, exit.2), 0);
        game.outbox.clear();
        game.tick_animals(2_099);
        assert!(game.outbox.is_empty());
        game.tick_animals(2_100);
        for actor in [1, 2] {
            let refreshes = game.outbox.iter().filter(|msg| {
                msg.target == Target::Player(actor)
                    && msg.kind == PacketType::AnimalUpdateUnreliable
                    && msg.payload.last() == Some(&(-10_i8 as u8))
            });
            assert_eq!(refreshes.count(), 2);
        }
        for (id, grab) in [(2, false), (3, true)] {
            let job = Job {
                id,
                target: Some(("hen".into(), Place::Trailer(99))),
                operation: Operation::Trailer {
                    vehicle,
                    remove: true,
                    grab,
                },
                duration: 1600,
            };
            game.outbox.clear();
            fail();
            assert!(game.finish_animal_action(1, job.clone()).is_err());
            assert!(game.outbox.is_empty());
            assert_eq!(game.animals.records[&id].place, Place::Trailer(99));
            game.finish_animal_action(1, job.clone()).unwrap();
            assert!(game.finish_animal_action(2, job).is_err());
            assert_eq!(
                game.outbox
                    .iter()
                    .filter(|m| m.kind == PacketType::AnimalCommand)
                    .count(),
                2
            );
            assert_eq!(game.inventory.corpses_on(exit.0, exit.1, exit.2), 1);
        }
        let Place::CarcassItem(item) = game.animals.records[&3].place else {
            panic!()
        };
        assert_eq!(game.hands[&1], (item, item));
        let inventory = game
            .inventory
            .items_in(&ContainerId::PlayerInventory { player: 1 })
            .unwrap();
        assert_eq!(inventory.len(), 1);
        assert_eq!(inventory[0].id(), item);
        assert_eq!(game.animals.records[&1].place, Place::Trailer(99));
        assert_eq!(game.animals.records[&2].place, Place::Dead);
        game.outbox.clear();
        game.tick_animals(4_200);
        assert!(!game.outbox.iter().any(|m| m.kind == PacketType::AnimalUpdateUnreliable));
    }
}
