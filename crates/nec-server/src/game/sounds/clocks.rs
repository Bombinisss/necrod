//! Inventory and loose alarm clocks share stock's ten-minute multiplayer clock.
//! Clients play their item's AlarmSound locally. A generic extra audio loop
//! has no association with that item and cannot be stopped by packets 140/141.
use super::{At, Game, PacketType, Reader, put_i16, put_i32};
use nec_game::inventory::{ItemEdit, Reject};
use nec_proto::{
    inventory::ContainerId,
    item::ItemRecord,
    tails::AlarmTail,
    timed_action::{Argument, ObjectRef, TimedRequest, arguments},
};

#[derive(Debug, Clone, PartialEq)]
pub(in crate::game) struct StopAlarm {
    object: Option<ObjectRef>,
    id: i32,
    registry: i16,
}

#[derive(Clone, Copy)]
enum Change {
    Stop,
    Set(i32, i32, bool),
    Tick,
}

struct Clock {
    container: ContainerId,
    at: At,
    item: ItemRecord,
    alarm: AlarmTail,
    clothing: bool,
    radius: i32,
}

fn advance(alarm: &mut AlarmTail, hour: i32, bucket: i32, age: f32, change: Change) {
    match change {
        Change::Stop => {
            alarm.ring_since = -1.0;
            alarm.force_dont_ring = bucket;
        }
        Change::Set(h, m, enabled) => {
            alarm.hour = h;
            alarm.minutes = m;
            alarm.set = enabled;
            // Both stock settings packets call update() on receipt. Evaluate
            // a due alarm here too. A second settings echo on the next tick
            // would call setAlarmSet/stopRinging on the already playing item.
            alarm.ring_since = if enabled && h == hour && m == bucket {
                age
            } else {
                -1.0
            };
            alarm.force_dont_ring = -1;
        }
        Change::Tick if alarm.set => {
            if alarm.force_dont_ring != bucket {
                alarm.force_dont_ring = -1;
            }
            if alarm.ring_since >= 0.0 {
                alarm.ring_since = alarm.ring_since.min(age);
                if alarm.ring_since + 0.5 < age {
                    advance(alarm, hour, bucket, age, Change::Stop);
                }
            } else if alarm.force_dont_ring != bucket
                && alarm.hour == hour
                && alarm.minutes == bucket
            {
                alarm.ring_since = age;
            }
        }
        Change::Tick => {}
    }
}

fn ground((x, y, z): At, world_item_id: i32) -> ContainerId {
    ContainerId::WorldObject {
        x,
        y,
        z: z as i8,
        world_item_id,
    }
}

impl Game {
    fn clock_item(&self, container: ContainerId, at: At, item: ItemRecord) -> Option<Clock> {
        let script = &self.inventory.catalog().info(item.registry_id())?.script;
        let clothing = script.kind == "alarmclockclothing";
        let alarm = if clothing {
            item.alarm_clothing()?.alarm
        } else if script.kind == "alarmclock" {
            item.alarm_clock()?
        } else {
            return None;
        };
        Some(Clock {
            container,
            at,
            item,
            alarm,
            clothing,
            radius: script.sound_radius,
        })
    }

    fn clock_for_actor(&mut self, actor: i16, site: Option<At>, id: i32) -> Option<Clock> {
        let (container, at) = if let Some(at) = site {
            if !self.near_site(actor, at, 3.0) || !self.house_interaction_allowed(actor, at.0, at.1)
            {
                return None;
            }
            (ground(at, id), at)
        } else {
            (
                ContainerId::PlayerInventory { player: actor },
                self.sound_actor_at(actor)?,
            )
        };
        let item = self
            .inventory
            .items_in(&container)
            .ok()?
            .into_iter()
            .find(|i| i.id() == id)?;
        self.clock_item(container, at, item)
    }

    fn clock_at_index(&self, actor: i16, object: ObjectRef) -> Option<Clock> {
        let at = (object.x, object.y, i32::from(object.z));
        if !self.near_site(actor, at, 3.0) || !self.house_interaction_allowed(actor, at.0, at.1) {
            return None;
        }
        let item = self.floor_object_at(object)?.record;
        self.clock_item(ground(at, item.id()), at, item)
    }

    pub(in crate::game) fn prepare_stop_alarm(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<StopAlarm, &'static str> {
        let args = arguments(&request.arguments).map_err(|_| "invalid alarm arguments")?;
        let Some(Argument::Player(sender, slot)) = Argument::named(&args, "character") else {
            return Err("missing alarm actor");
        };
        if !self.wire_player_is(actor, *sender) || self.slots.get(&actor) != Some(&i16::from(*slot))
        {
            return Err("wrong alarm actor");
        }
        let (object, clock) = match Argument::named(&args, "alarm") {
            Some(Argument::Item(ContainerId::PlayerInventory { player }, id))
                if self.wire_player_is(actor, *player) =>
            {
                (None, self.clock_for_actor(actor, None, *id))
            }
            Some(Argument::Object(obj)) => (Some(*obj), self.clock_at_index(actor, *obj)),
            _ => return Err("invalid alarm reference"),
        };
        let item = clock.ok_or("no accessible alarm")?.item;
        Ok(StopAlarm {
            object,
            id: item.id(),
            registry: item.registry_id(),
        })
    }

    pub(in crate::game) fn finish_stop_alarm(
        &mut self,
        actor: i16,
        job: &StopAlarm,
    ) -> Result<(), Reject> {
        let clock = match job.object {
            Some(object) => self.clock_at_index(actor, object),
            None => self.clock_for_actor(actor, None, job.id),
        }
        .filter(|c| c.item.id() == job.id && c.item.registry_id() == job.registry)
        .ok_or(Reject::NotInSource)?;
        self.update_clock(clock, Change::Stop)
    }

    pub(super) fn on_alarm(&mut self, actor: i16, kind: PacketType, bytes: &[u8]) {
        let mut r = Reader::new(bytes);
        let site = if kind == PacketType::SyncPlayerAlarmClock {
            let Ok(slot) = r.i16() else { return };
            if self.slots.get(&actor) != Some(&slot) {
                return;
            }
            None
        } else {
            let (Ok(x), Ok(y), Ok(z)) = (r.i32(), r.i32(), r.u8()) else {
                return;
            };
            Some((x, y, i32::from(z as i8)))
        };
        let (Ok(id), Ok(stop)) = (r.i32(), r.bool()) else {
            return;
        };
        let change = if stop {
            Change::Stop
        } else {
            // The suppression minute belongs to the authoritative clock.
            let (Ok(h), Ok(m), Ok(_), Ok(set)) = (r.i32(), r.i32(), r.i32(), r.bool()) else {
                return;
            };
            if !(0..24).contains(&h) || !(0..60).contains(&m) {
                return;
            }
            Change::Set(h, m, set)
        };
        if r.finish().is_err() {
            return;
        }
        if let Some(clock) = self.clock_for_actor(actor, site, id) {
            let _ = self.update_clock(clock, change);
        }
    }

    fn update_clock(&mut self, clock: Clock, change: Change) -> Result<(), Reject> {
        let Clock {
            container,
            at,
            item,
            alarm: old,
            clothing,
            radius,
        } = clock;
        let local = self.clock().time_of_day;
        let mut alarm = old;
        advance(
            &mut alarm,
            local as i32,
            (local.fract() * 60.0) as i32 / 10 * 10,
            self.world_age as f32,
            change,
        );
        let id = item.id();
        if alarm != old {
            let next = item
                .with_alarm(alarm, clothing)
                .ok_or(Reject::NotInSource)?;
            self.inventory.apply_item_edits(
                &[ItemEdit {
                    container: container.clone(),
                    remove: Some(id),
                    insert: Some(next),
                }],
                Vec::new(),
            )?;
        }
        if matches!(change, Change::Tick | Change::Set(..)) {
            if alarm.set && alarm.ring_since >= 0.0 && radius > 0 {
                self.inject_world_noise(at, radius, 3, -1, 0, false, true);
            }
            if matches!(change, Change::Tick)
                && (alarm.ring_since >= 0.0) == (old.ring_since >= 0.0)
            {
                return Ok(());
            }
        }
        let mut payload = Vec::new();
        let kind = if let ContainerId::PlayerInventory { player } = container {
            put_i16(&mut payload, player);
            PacketType::SyncPlayerAlarmClock
        } else {
            put_i32(&mut payload, at.0);
            put_i32(&mut payload, at.1);
            payload.push(at.2 as i8 as u8);
            PacketType::SyncWorldAlarmClock
        };
        let stop = matches!(change, Change::Stop)
            || matches!(change, Change::Tick) && alarm.ring_since < 0.0;
        put_i32(&mut payload, id);
        payload.push(stop.into());
        if !stop {
            put_i32(&mut payload, alarm.hour);
            put_i32(&mut payload, alarm.minutes);
            put_i32(&mut payload, alarm.force_dont_ring);
            payload.push(alarm.set.into());
        }
        self.announce_m8_square(at, kind, payload);
        Ok(())
    }

    pub(super) fn tick_alarms(&mut self) {
        let minute = (self.world_age * 60.0).floor() as i64;
        if self.sounds.next_alarm == Some(minute) {
            return;
        }
        self.sounds.next_alarm = Some(minute);
        for player in self.positions.keys().copied().collect::<Vec<_>>() {
            let Some(at) = self.sound_actor_at(player) else {
                continue;
            };
            let root = ContainerId::PlayerInventory { player };
            for item in self.inventory.items_in(&root).unwrap_or_default() {
                if let Some(clock) = self.clock_item(root.clone(), at, item) {
                    let _ = self.update_clock(clock, Change::Tick);
                }
            }
        }
        for at in self.inventory.alarm_floor_sites().collect::<Vec<_>>() {
            for item in self.inventory.loaded_floor_items(at).to_vec() {
                if let Some(clock) = self.clock_item(ground(at, item.record.id()), at, item.record)
                {
                    let _ = self.update_clock(clock, Change::Tick);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::fixtures::store_with_failure_injection;
    use nec_proto::{services::put_utf, timed_action::NetTimedAction};

    fn request(arg: &[u8]) -> Vec<u8> {
        let mut bytes = vec![1, 1, 0, 0];
        put_utf(&mut bytes, "ISStopAlarmClockAction");
        put_utf(&mut bytes, "");
        bytes.extend([0, 0, 0, 2, 1]);
        put_utf(&mut bytes, "character");
        bytes.extend([8, 0, 0, 0, 1]);
        put_utf(&mut bytes, "alarm");
        bytes.extend(arg);
        bytes
    }

    #[test]
    fn ten_minute_suppression_resets_and_timeout_is_half_an_hour() {
        let mut alarm = AlarmTail::UNSET;
        advance(&mut alarm, 17, 20, 1.4, Change::Set(17, 20, true));
        advance(&mut alarm, 17, 20, 1.4, Change::Tick);
        assert_eq!(alarm.ring_since, 1.4);
        advance(&mut alarm, 17, 20, 1.41, Change::Stop);
        assert!(alarm.set);
        assert_eq!(alarm.force_dont_ring, 20);
        advance(&mut alarm, 17, 20, 1.45, Change::Tick);
        assert_eq!(alarm.ring_since, -1.0);
        advance(&mut alarm, 17, 30, 1.5, Change::Tick);
        assert_eq!(alarm.force_dont_ring, -1);
        advance(&mut alarm, 17, 20, 25.4, Change::Tick);
        advance(&mut alarm, 17, 50, 25.9, Change::Tick);
        assert_eq!(alarm.ring_since, 25.4);
        advance(&mut alarm, 17, 50, 25.91, Change::Tick);
        assert_eq!(alarm.ring_since, -1.0);
        assert_eq!(alarm.force_dont_ring, 50);
        advance(&mut alarm, 17, 50, 25.92, Change::Set(17, 50, true));
        assert_eq!(alarm.force_dont_ring, -1);
        advance(&mut alarm, 17, 50, 25.93, Change::Tick);
        assert_eq!(alarm.ring_since, 25.92);
        advance(&mut alarm, 17, 50, 25.94, Change::Set(17, 50, false));
        assert_eq!(alarm.ring_since, -1.0);
    }

    #[test]
    fn alarm_clock_and_clothing_require_owner_and_retry_before_reply() {
        let assets = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let (store, fail) = store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 42));
        game.prepare_character(1, "clock", 0, &[], &[], &[])
            .unwrap();
        game.player_ready(1, (10752.5, 9410.5, 0.0));
        game.slots.insert(1, 0);
        let peer = "127.0.0.1:23456".parse().unwrap();
        game.world_age = 1.4;
        for (id, name, radius) in [
            (23, "Base.AlarmClock2", 15),
            (24, "Base.WristWatch_Right_ClassicBlack", 7),
        ] {
            let reg = game.inventory.catalog().lookup(name).unwrap();
            let item = game.inventory.build_item(reg, id).unwrap();
            game.inventory
                .insert_item(&ContainerId::PlayerInventory { player: 1 }, item)
                .unwrap();
            let mut arm = vec![0, 0];
            put_i32(&mut arm, id);
            arm.push(0);
            for v in [8, 20, 20] {
                put_i32(&mut arm, v);
            }
            arm.push(1);
            game.on_alarm(1, PacketType::SyncPlayerAlarmClock, &arm);
            let current = |g: &mut Game| g.clock_for_actor(1, None, id).unwrap();
            assert!(current(&mut game).alarm.set);
            assert_eq!(current(&mut game).alarm.force_dont_ring, -1);
            assert_eq!(current(&mut game).radius, radius);
            assert_eq!(current(&mut game).alarm.ring_since, 1.4);
            game.outbox.clear();
            game.sounds.next_alarm = None;
            game.tick_alarms();
            assert!(
                !game
                    .outbox
                    .iter()
                    .any(|p| p.kind == PacketType::SyncPlayerAlarmClock)
            );
            assert_eq!(current(&mut game).alarm.ring_since, 1.4);
            let mut arg = vec![6, 7, 0, 9];
            put_i32(&mut arg, id);
            game.on_net_timed_action(peer, 1, &request(&arg));
            assert!(game.timed.is_empty());
            arg[3] = 0;
            game.outbox.clear();
            game.on_net_timed_action(peer, 1, &request(&arg));
            assert_eq!(
                game.outbox[0].payload,
                NetTimedAction::accept(1, 1, 400).encode()
            );
            let end = game.timed[0].due_ms;
            game.outbox.clear();
            fail();
            game.finish_after_animals(end);
            // A ringing clock may also deliver a pending world noise pulse.
            assert!(!game.outbox.iter().any(|p| matches!(
                p.kind,
                PacketType::SyncPlayerAlarmClock | PacketType::NetTimedAction
            )));
            assert_eq!(current(&mut game).alarm.ring_since, 1.4);
            game.outbox.clear();
            game.finish_after_animals(end + 100);
            let stopped = current(&mut game).alarm;
            assert_eq!(
                (stopped.ring_since, stopped.force_dont_ring, stopped.set),
                (-1.0, 20, true)
            );
            let replies = game
                .outbox
                .iter()
                .filter(|p| {
                    matches!(
                        p.kind,
                        PacketType::SyncPlayerAlarmClock | PacketType::NetTimedAction
                    )
                })
                .map(|p| p.payload.clone())
                .collect::<Vec<_>>();
            assert_eq!(
                replies,
                [
                    vec![0, 1, 0, 0, 0, id as u8, 1],
                    NetTimedAction::done(1, 1).encode()
                ]
            );
        }
    }

    #[test]
    fn floor_alarm_rechecks_range_and_index_after_pickup() {
        let data = nec_game::GameData::load(&nec_game::find_media_dir().unwrap(), "Muldraugh, KY")
            .unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 42));
        game.set_world(data.world.clone());
        game.prepare_character(1, "clock", 0, &[], &[], &[])
            .unwrap();
        let at = (10635, 9466, 0);
        let near = (10635.5, 9466.5, 0.0);
        game.player_ready(1, near);
        game.slots.insert(1, 0);
        let peer = "127.0.0.1:23456".parse().unwrap();
        let reg = game.inventory.catalog().lookup("Base.AlarmClock2").unwrap();
        let mut arg = vec![7, 1];
        put_i16(
            &mut arg,
            game.inventory.ground_objects(at.0, at.1, 0).unwrap() as i16,
        );
        put_i32(&mut arg, at.0);
        put_i32(&mut arg, at.1);
        arg.push(0);
        game.world_age = 1.4;
        for id in [21, 22] {
            let clock = game
                .inventory
                .build_item(reg, id)
                .unwrap()
                .with_alarm(
                    AlarmTail {
                        hour: 8,
                        minutes: 20,
                        set: true,
                        ..AlarmTail::UNSET
                    },
                    false,
                )
                .unwrap();
            game.inventory
                .drop_on_ground(at.0, at.1, 0, clock, (0.2, 0.6, 0.0))
                .unwrap();
        }
        assert!(game.inventory.alarm_floor_sites().any(|sq| sq == at));
        game.tick_alarms();
        let current = |g: &mut Game| g.clock_for_actor(1, Some(at), 22).unwrap().alarm;
        assert_eq!(current(&mut game).ring_since, 1.4);
        game.on_net_timed_action(peer, 1, &request(&arg));
        let end = game.timed[0].due_ms;
        game.inventory
            .apply_item_edits(
                &[ItemEdit {
                    container: ground(at, 21),
                    remove: Some(21),
                    insert: None,
                }],
                Vec::new(),
            )
            .unwrap();
        game.finish_after_animals(end);
        assert_eq!(current(&mut game).ring_since, 1.4);
        game.on_net_timed_action(peer, 1, &request(&arg));
        let end = game.timed[0].due_ms;
        game.positions.insert(1, (10655.5, 9466.5, 0.0));
        game.finish_after_animals(end);
        game.on_net_timed_action(peer, 1, &request(&arg));
        assert!(game.timed.is_empty());
        game.positions.insert(1, near);
        assert_eq!(current(&mut game).ring_since, 1.4);
        game.on_net_timed_action(peer, 1, &request(&arg));
        game.outbox.clear();
        game.finish_after_animals(game.timed[0].due_ms);
        assert_eq!(game.outbox[0].kind, PacketType::SyncWorldAlarmClock);
        assert_eq!(&game.outbox[0].payload[9..], &[0, 0, 0, 22, 1]);
        assert_eq!(current(&mut game).force_dont_ring, 20);
        assert_eq!(
            game.inventory.floor_items_at(at)[0]
                .record
                .alarm_clock()
                .unwrap(),
            current(&mut game)
        );
    }
}
