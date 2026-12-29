use super::{Game, Target};
use nec_game::{
    condition::{self, Activity},
    fitness::{self, Exercise},
    inventory::Reject,
};
use nec_proto::{
    health::{fitness::Fitness, ENDURANCE, PAIN},
    timed_action::{self, Argument, TimedRequest},
    PacketType,
};

pub(in crate::game) const DURATION: i64 = 5_000_000 * timed_action::DURATION_UNIT_MS;

/// Stock checks AnimEventEmulator on GameServer's 100 ms UpdateLimit.
/// Keep that clock separate from the faster packet and movement loops.
#[derive(Default)]
pub(in crate::game) struct ExerciseClock {
    last_ms: u64,
}

impl ExerciseClock {
    pub(in crate::game) fn poll(&mut self, now: u64) -> bool {
        let elapsed = now.saturating_sub(self.last_ms);
        if elapsed <= 100 {
            return false;
        }
        self.last_ms = if elapsed > 300 { now } else { self.last_ms + 100 };
        true
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(in crate::game) struct Job {
    index: usize,
    pub(in crate::game) enter: Option<Vec<u8>>,
    start: (f32, f32, f32),
    deadline_hours: f64,
}

impl Job {
    pub(in crate::game) fn matches_exercise(&self, index: usize) -> bool {
        self.index == index
    }

    pub(in crate::game) fn exercise(&self) -> Exercise {
        Exercise::definition(self.index)
    }
}

impl Game {
    pub(in crate::game) fn prepare_exercise(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args = timed_action::arguments(&request.arguments)
            .map_err(|_| "invalid exercise arguments")?;
        let (Some(Argument::Text(exercise)), Some(Argument::Text(kind))) = (
            Argument::named(&args, "exercise"),
            Argument::named(&args, "exeDataType"),
        ) else {
            return Err("missing exercise type");
        };
        let index = Exercise::lookup(kind)
            .filter(|_| exercise == kind)
            .ok_or("unknown exercise type")?;
        let minutes = Argument::named(&args, "timeToExe")
            .and_then(Argument::number)
            .filter(|&minutes| (10.0..=60.0).contains(&minutes) && minutes % 10.0 == 0.0)
            .ok_or("invalid exercise time")?;
        let start = self
            .positions
            .get(&actor)
            .copied()
            .ok_or("missing position")?;
        let body = self.bodies.get(&actor).ok_or("missing condition")?;
        let load = self.player_carry(actor).ok_or("missing carry state")?.1;
        if load >= 3 || body.condition.stats[PAIN] > 75.0 || !self.can_exercise(actor, load) {
            return Err("the character cannot start exercising");
        }
        let job = Job {
            index,
            enter: None,
            start,
            // ISFitnessAction.update stops via GeneralAction when the client's
            // whole calendar minute is strictly past the requested end. The
            // client and server can straddle a minute boundary at admission.
            // Bound a missing stop by the longest possible elapsed duration.
            deadline_hours: self.world_age + (minutes + 1.0) / 60.0,
        };
        if !self.exercise_equipped(actor, job.exercise()) {
            return Err("the required exercise equipment is not held");
        }
        Ok(job)
    }

    fn can_exercise(&self, actor: i16, load: u8) -> bool {
        matches!(self.player_exertion(actor, load).activity, Activity::Rest)
            && !self.active_climbs.contains_key(&actor)
            && self.bodies.get(&actor).is_some_and(|body| {
                condition::endurance_level(body.condition.stats[ENDURANCE]) <= 2
            })
    }

    fn exercise_equipped(&mut self, actor: i16, exercise: Exercise) -> bool {
        let Some(required) = exercise.equipment else {
            return true;
        };
        let Some(&(primary, secondary)) = self.hands.get(&actor) else {
            return false;
        };
        if required == "Base.BarBell" && primary != secondary {
            return false;
        }
        let Some(registry) = self.inventory.catalog().lookup(required) else {
            return false;
        };
        self.inventory.player_inventory(actor).is_some_and(|root| {
            root.items.iter().any(|item| {
                (item.id() == primary || item.id() == secondary) && item.registry_id() == registry
            })
        })
    }

    pub(in crate::game) fn advance_exercise(
        &mut self,
        actor: i16,
        job: &Job,
    ) -> Result<Option<u64>, Reject> {
        let Some((_, load)) = self.player_carry(actor) else {
            return Ok(None);
        };
        if self.world_age >= job.deadline_hours
            || !self.can_exercise(actor, load)
            || self.positions.get(&actor).is_none_or(|&(x, y, z)| {
                let (sx, sy, sz) = job.start;
                (x - sx).hypot(y - sy) >= 1.0 || (z - sz).abs() >= 0.5
            })
            || !self.exercise_equipped(actor, job.exercise())
        {
            return Ok(None);
        }
        let mut body = self.bodies[&actor].clone();
        let condition = &mut body.condition;
        let mut rng = self.bite_rng.clone();
        if condition.fitness == Fitness::default() {
            let profession = self
                .descriptors
                .get(&actor)
                .and_then(|desc| nec_proto::survivor_desc_profession(desc));
            let range = match profession.as_deref() {
                Some("fireofficer") => Some((10, 20)),
                Some("fitnessinstructor") => Some((40, 60)),
                Some("securityguard") => Some((7, 12)),
                _ => None,
            };
            if let Some((min, max)) = range {
                for history in &mut condition.fitness.exercises {
                    history.regularity = (min + rng.below(max - min)) as f32;
                }
            }
        }
        fitness::repeat(
            &mut body,
            job.index,
            load,
            Self::world_calendar_ms(self.world_age),
            &self.experience,
        );
        let write = self
            .profile_write(actor, &body)
            .ok_or(Reject::Unsupported("missing exercise profile"))?;
        self.inventory
            .store_mut()
            .commit(&[write])
            .map_err(|error| Reject::Storage(error.to_string()))?;
        self.bite_rng = rng;
        let endurance = body.condition.stats[ENDURANCE];
        self.bodies.insert(actor, body);
        let mut stats = actor.to_be_bytes().to_vec();
        stats.extend((1u32 << ENDURANCE).to_be_bytes());
        stats.extend(endurance.to_be_bytes());
        self.push(Target::Player(actor), PacketType::SyncPlayerStats, stats);
        // Fitness.exerciseRepeat sends only the changed fields and Endurance.
        // Full stats, effects and XP stay on NetworkPlayerManager's clock.
        self.sync_fitness(actor);
        Ok(Some(job.exercise().period_ms))
    }

    pub(super) fn sync_fitness(&mut self, actor: i16) {
        let payload = self.bodies[&actor].condition.fitness.player_fields(actor);
        self.push(Target::Player(actor), PacketType::SyncPlayerFields, payload);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::{fixtures, inventory::Inventory, loot::LootTables};
    use nec_persist::MemoryStore;
    use nec_proto::{
        inventory::TransactionState,
        services::{put_i32, put_utf},
        timed_action::NetTimedAction,
    };

    fn pushup_request(id: u8) -> Vec<u8> {
        let mut bytes = vec![id, TransactionState::Request as u8, 0, 0];
        put_utf(&mut bytes, "ISFitnessAction");
        put_utf(&mut bytes, "");
        put_i32(&mut bytes, 3);
        for key in ["exercise", "exeDataType"] {
            bytes.push(1);
            put_utf(&mut bytes, key);
            bytes.push(1);
            put_utf(&mut bytes, "pushups");
        }
        bytes.push(1);
        put_utf(&mut bytes, "timeToExe");
        bytes.push(2);
        bytes.extend(10.0f64.to_be_bytes());
        bytes
    }

    #[test]
    fn exercise_admission_uses_stock_load_and_pain_boundaries() {
        use nec_game::{
            inventory::ItemCatalog,
            scripts::{ItemScript, ScriptCatalog, ScriptName},
        };
        use nec_proto::inventory::ContainerId;

        let catalog = ItemCatalog::from_scripts(&ScriptCatalog {
            items: vec![ScriptName {
                module: "Base".to_owned(),
                name: "SheetMetal".to_owned(),
            }],
            item_scripts: vec![ItemScript {
                weight: 2.0,
                ..Default::default()
            }],
            ..Default::default()
        });
        let mut game = Game::new(Inventory::new(
            Box::new(fixtures::FakeMap),
            Box::new(MemoryStore::new()),
            catalog,
            LootTables::default(),
            42,
        ));
        let desc = nec_proto::default_survivor_desc("exercise", "");
        game.prepare_character(1, "exercise", 0, &[], &desc, &[])
            .unwrap();
        assert!(game.player_ready(1, (60.5, 0.5, 0.0)));
        let inventory = ContainerId::PlayerInventory { player: 1 };
        for id in 10..18 {
            let sheet = game.inventory.build_item(0, id).unwrap();
            game.inventory.insert_item(&inventory, sheet).unwrap();
        }
        let request = NetTimedAction::decode(&pushup_request(2))
            .unwrap()
            .request
            .unwrap();
        let set_pain =
            |game: &mut Game, value| game.bodies.get_mut(&1).unwrap().condition.stats[PAIN] = value;
        assert_eq!(game.player_carry(1), Some((12, 2)));
        set_pain(&mut game, 75.0);
        assert!(game.prepare_exercise(1, &request).is_ok());
        set_pain(&mut game, 75.01);
        assert_eq!(
            game.prepare_exercise(1, &request),
            Err("the character cannot start exercising")
        );

        // The condition tick must reach the same gate from the wounds themselves.
        use nec_game::body_damage::Part;
        // The 60-point expectation below is for two clean, bandaged cuts.
        // A random infection adds pain independently of the exercise gate.
        game.bite_rng = nec_game::loot::Rng::new(42);
        let wounds = [Part::HandL, Part::HandR];
        set_pain(&mut game, 73.0);
        for part in wounds {
            let wound = game.bodies.get_mut(&1).unwrap().part_mut(part);
            wound.cut = true;
            wound.cut_time = 36.0;
        }
        game.advance_condition(100);
        assert!((game.bodies[&1].condition.stats[PAIN] - 73.034).abs() < 0.00001);
        for now in (200..=7_000).step_by(100) {
            game.advance_condition(now);
        }
        assert!(game.bodies[&1].condition.stats[PAIN] > 75.0);
        assert_eq!(
            game.prepare_exercise(1, &request),
            Err("the character cannot start exercising")
        );
        for part in wounds {
            let wound = game.bodies.get_mut(&1).unwrap().part_mut(part);
            assert!(!wound.infected_wound && wound.wound_infection <= 0.0);
            wound.bandaged = true;
            wound.bandage_life = 10.0;
        }
        game.advance_condition(7_100);
        assert!((game.bodies[&1].condition.stats[PAIN] - 60.0).abs() < 0.001);
        assert!(game.prepare_exercise(1, &request).is_ok());
        let ninth_sheet = game.inventory.build_item(0, 18).unwrap();
        game.inventory.insert_item(&inventory, ninth_sheet).unwrap();
        assert_eq!(game.player_carry(1), Some((12, 3)));
        assert_eq!(
            game.prepare_exercise(1, &request),
            Err("the character cannot start exercising")
        );
    }

    #[test]
    fn exercise_clock_matches_stock_update_limit_and_skips_stalled_ticks() {
        let mut clock = ExerciseClock::default();
        assert!(!clock.poll(100));
        assert!(clock.poll(108));
        assert!(!clock.poll(200));
        assert!(clock.poll(201));
        assert!(clock.poll(500));
        assert!(clock.poll(501));
        assert!(clock.poll(502));
        assert!(!clock.poll(503));
        assert!(clock.poll(801));
        assert!(!clock.poll(901));
        assert!(clock.poll(902));
    }

    #[test]
    fn exercise_includes_the_last_displayed_calendar_minute() {
        let mut game = Game::new(Inventory::new(
            Box::new(fixtures::FakeMap),
            Box::new(MemoryStore::new()),
            fixtures::catalog(),
            LootTables::default(),
            42,
        ));
        let desc = nec_proto::default_survivor_desc("exercise", "");
        game.prepare_character(1, "exercise", 0, &[], &desc, &[])
            .unwrap();
        assert!(game.player_ready(1, (60.5, 0.5, 0.0)));
        let request = NetTimedAction::decode(&pushup_request(2))
            .unwrap()
            .request
            .unwrap();
        game.world_age = 55.75 / 60.0;
        let job = game.prepare_exercise(1, &request).unwrap();
        // The client may have just entered minute 56 when the server is
        // still in minute 55. Allow the last repetition before its stop.
        game.world_age = 66.5 / 60.0;
        assert_eq!(game.advance_exercise(1, &job).unwrap(), Some(1300));
        let after = game.bodies[&1].condition.fitness.clone();
        game.world_age = 66.76 / 60.0;
        assert_eq!(game.advance_exercise(1, &job).unwrap(), None);
        assert_eq!(game.bodies[&1].condition.fitness, after);
    }

    #[test]
    fn repeated_request_and_failed_save_do_not_duplicate_a_repetition() {
        let (store, fail_next) =
            fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(Inventory::new(
            Box::new(fixtures::FakeMap),
            store,
            fixtures::catalog(),
            LootTables::default(),
            42,
        ));
        let desc = nec_proto::default_survivor_desc("exercise", "");
        game.prepare_character(1, "exercise", 0, &[], &desc, &[])
            .unwrap();
        game.slots.insert(1, 0);
        game.player_ready(1, (60.5, 0.5, 0.0));
        let peer = "127.0.0.1:62231".parse().unwrap();
        let request = pushup_request(2);
        game.on_net_timed_action(peer, 1, &request);
        let ack = NetTimedAction::decode(&game.outbox.last().unwrap().payload).unwrap();
        assert_eq!(ack, NetTimedAction::accept(2, 1, DURATION));
        game.on_net_timed_action(peer, 1, &request);
        assert_eq!(game.timed.len(), 1);
        let super::super::super::Effect::Fitness(job) = game.timed[0].effect.clone() else {
            panic!("accepted fitness job missing");
        };
        let index = Exercise::lookup("pushups").unwrap();
        fail_next();
        assert!(matches!(
            game.advance_exercise(1, &job),
            Err(Reject::Storage(_))
        ));
        assert_eq!(
            game.bodies[&1].condition.fitness.exercises[index].regularity,
            0.0
        );
        game.outbox.clear();
        assert_eq!(game.advance_exercise(1, &job).unwrap(), Some(1300));
        assert_eq!(
            game.outbox.iter().map(|event| event.kind).collect::<Vec<_>>(),
            [PacketType::SyncPlayerStats, PacketType::SyncPlayerFields]
        );
        assert_eq!(game.bodies[&1].condition.strength_xp, 37_506.0);
        let saved = game.resume_profile(9, "exercise", 0).unwrap();
        assert_eq!(saved.condition.fitness, game.bodies[&1].condition.fitness);
        assert_eq!(saved.condition.strength_xp, 37_506.0);
        game.on_general_action(1, &[2, 0, 0, 0]);
        game.skew_ms += 2_000;
        game.tick();
        assert!(game.timed.is_empty());
        assert_eq!(
            game.bodies[&1].condition.fitness.exercises[index].regularity,
            0.08
        );
    }
}
