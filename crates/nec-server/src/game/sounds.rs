use super::topology::{position_square, At};
use super::{Game, Target};
use nec_game::inventory::ItemEdit;
use nec_persist::{Key, StoreWrite};
use nec_proto::inventory::ContainerId;
use nec_proto::services::{put_f32, put_i16, put_i32, put_utf};
use nec_proto::{PacketType, Reader};
use std::collections::{HashMap, HashSet};
use std::path::Path;

#[derive(Clone, Copy)]
struct Clip {
    radius: f32,
    looping: bool,
}

#[derive(Clone)]
struct Loop {
    payload: Vec<u8>,
    stop: Vec<u8>,
    recipients: HashSet<i16>,
    range: f32,
    expires_at: u64,
}

struct Noise {
    at: At,
    radius: i32,
    origin: Option<i16>,
    payload: Vec<u8>,
    sent: HashSet<i16>,
    expires_at: u64,
}

#[derive(Clone, Copy)]
struct BuildingAlarm {
    expires_at: u64,
    repeat_after: u64,
    radius: i32,
}

#[derive(Default)]
pub(super) struct Sounds {
    clips: HashMap<String, Clip>,
    event_paths: HashMap<String, String>,
    initial_alarms: HashMap<nec_world::BuildingId, i32>,
    building_alarms: HashMap<At, BuildingAlarm>,
    alarm_entry_squares: HashMap<i16, At>,
    loops: HashMap<(i16, String), Loop>,
    noise: Vec<Noise>,
    ambients: Vec<(At, u64)>,
    next_ambient: u64,
    restored_projectile_noise: HashSet<String>,
    next_projectile_noise_restore: u64,
    rates: HashMap<(i16, u16), (u64, u8)>,
    combat: HashMap<i16, u64>,
    tick: u64,
    next_alarm: i64,
    world_alarms: HashSet<(At, i32)>,
}

fn collect(
    path: &Path,
    clips: &mut HashMap<String, Clip>,
    event_paths: &mut HashMap<String, String>,
) {
    let Ok(entries) = std::fs::read_dir(path) else {
        return;
    };
    for file in entries.flatten().map(|entry| entry.path()) {
        if file.is_dir() {
            collect(&file, clips, event_paths);
            continue;
        }
        if !file.extension().is_some_and(|extension| extension == "txt") {
            continue;
        }
        let Ok(data) = std::fs::read_to_string(file) else {
            continue;
        };
        for definition in data.split("sound ").skip(1) {
            let Some((name, text)) = definition.split_once('{') else {
                continue;
            };
            let name = name.trim();
            if name.is_empty() || name.chars().any(char::is_whitespace) {
                continue;
            }
            let levels = text.lines().filter_map(|line| {
                let (key, value) = line.trim().split_once('=')?;
                (key.trim() == "distanceMax")
                    .then(|| value.trim().trim_end_matches(',').parse::<f32>().ok())
                    .flatten()
            });
            let range = levels
                .filter(|range| range.is_finite() && *range > 0.0)
                .fold(70.0_f32, f32::max);
            let looping = text
                .lines()
                .any(|line| line.trim().starts_with("loop = true"));
            if let Some(event) = text.lines().find_map(|line| {
                let (key, value) = line.trim().split_once('=')?;
                (key.trim() == "event").then(|| value.trim().trim_end_matches(','))
            }) {
                event_paths.insert(name.to_owned(), format!("event:/{event}"));
            }
            clips.insert(
                name.to_owned(),
                Clip {
                    radius: range.min(1_000.0),
                    looping,
                },
            );
        }
    }
}

fn parse_site(x: &str, y: &str, z: &str) -> Option<At> {
    position_square([x.parse().ok()?, y.parse().ok()?, z.parse().ok()?])
}

#[derive(Clone, Copy)]
struct Emitter {
    kind: u8,
    id: i16,
    at: Option<At>,
}

fn emitter(r: &mut Reader<'_>) -> Option<Emitter> {
    let kind = r.u8().ok()?;
    let id = r.i16().ok()?;
    let at = if matches!(kind, 1 | 6 | 7) {
        Some((r.i32().ok()?, r.i32().ok()?, i32::from(r.u8().ok()? as i8)))
    } else {
        None
    };
    Some(Emitter { kind, id, at })
}

fn world_noise_packet(
    at: At,
    radius: i32,
    volume: i32,
    source: i16,
    source_type: u8,
    humans: bool,
    repeating: bool,
) -> Vec<u8> {
    let mut payload = Vec::new();
    for value in [at.0, at.1, at.2, radius, volume] {
        put_i32(&mut payload, value);
    }
    payload.push(humans.into());
    put_f32(&mut payload, 0.0);
    put_f32(&mut payload, 1.0);
    payload.extend_from_slice(&[(source_type == 2).into(), repeating.into(), 1, 1]);
    put_i16(&mut payload, source);
    payload.push(source_type);
    payload
}

impl Game {
    // Engine pulses are already paced by the vehicle tick. Queuing them as
    // one-shot noises would coalesce successive pulses and replay stale ones.
    pub(super) fn engine_noise(&mut self, at: At, radius: i32, volume: i32, zombies: bool) {
        let mut payload = world_noise_packet(at, radius, volume, -1, 0, false, true);
        payload[32] = zombies.into();
        self.send_noise_pulse(at, radius, payload);
    }

    pub(super) fn horn_noise(&mut self, at: At) {
        // BaseVehicle.onHornStart emits a distinct pulse for each press.
        let payload = world_noise_packet(at, 150, 150, -1, 0, false, false);
        self.send_noise_pulse(at, 150, payload);
    }

    pub(super) fn event_noise(&mut self, at: At, radius: i32) {
        let mut payload = world_noise_packet(at, radius, radius, -1, 0, false, false);
        payload[31] = 0; // Ambient events use the overload without animal stress.
        self.send_noise_pulse(at, radius, payload);
    }

    fn send_noise_pulse(&mut self, at: At, radius: i32, payload: Vec<u8>) {
        // Stock RelevantTo uses an axis-aligned range with no floor check.
        let recipients: Vec<_> = self.positions.iter().filter_map(|(&id, &(x, y, _))| {
            ((x - at.0 as f32).abs() <= radius as f32
                && (y - at.1 as f32).abs() <= radius as f32).then_some(id)
        }).collect();
        for id in recipients {
            self.push(Target::Player(id), PacketType::WorldSoundPacket, payload.clone());
        }
    }

    pub fn load_sound_content(&mut self, media: Option<&Path>) {
        if let Some(media) = media {
            collect(
                &media.join("scripts/generated/sounds"),
                &mut self.sounds.clips,
                &mut self.sounds.event_paths,
            );
        }
    }

    pub(super) fn record_sound_context(&mut self, actor: i16) {
        self.sounds.combat.insert(actor, self.now_ms());
    }

    fn recent_combat(&self, actor: i16) -> bool {
        self.sounds
            .combat
            .get(&actor)
            .is_some_and(|&last| self.now_ms() < last + 1_000)
    }

    fn sound_actor_at(&self, actor: i16) -> Option<At> {
        let &(x, y, z) = self.positions.get(&actor)?;
        position_square([x, y, z])
    }

    fn sound_source(&self, actor: i16, source: Emitter) -> Option<At> {
        match source.kind {
            2 if source.id == actor => self.sound_actor_at(actor),
            3 if self.zombies.owner_of(source.id) == Some(actor) => {
                let z = self.zombies.packet(source.id)?;
                position_square([z.x, z.y, f32::from(z.z.unwrap_or(0))])
            }
            5 => position_square(self.vehicle_sound_source(actor, source.id)?),
            1 | 6 | 7 => source
                .at
                .filter(|at| self.near_site(actor, *at, 4.0) && self.site(*at).is_some()),
            _ => None,
        }
    }

    fn sound_budget(&mut self, actor: i16, kind: PacketType, limit: u8) -> bool {
        let now = self.now_ms();
        let (start, count) = self
            .sounds
            .rates
            .entry((actor, kind.id()))
            .or_insert((now, 0));
        if now >= *start + 1_000 {
            *start = now;
            *count = 0;
        }
        if *count >= limit {
            return false;
        }
        *count += 1;
        true
    }

    pub fn on_sound_packet(&mut self, actor: i16, kind: PacketType, bytes: &[u8]) {
        if !self.positions.contains_key(&actor) || self.dead.contains(&actor) || bytes.len() > 1024
        {
            return;
        }
        match kind {
            PacketType::WorldSoundPacket => self.on_world_noise(actor, bytes),
            PacketType::PlaySound | PacketType::PlayWorldSound | PacketType::StopSound => {
                self.on_audible(actor, kind, bytes)
            }
            PacketType::RangedWeaponSound | PacketType::LoopedRangedWeaponSound => {
                self.on_ranged_sound(actor, kind, bytes)
            }
            PacketType::SyncPlayerAlarmClock | PacketType::SyncWorldAlarmClock => {
                self.on_alarm(actor, kind, bytes)
            }
            _ => {}
        }
    }

    fn on_audible(&mut self, actor: i16, kind: PacketType, bytes: &[u8]) {
        let mut r = Reader::new(bytes);
        if kind == PacketType::StopSound {
            let (Ok(_trigger), Some(source), Ok(name), Ok(())) =
                (r.bool(), emitter(&mut r), r.utf(), r.finish())
            else {
                return;
            };
            if self.sound_source(actor, source).is_none()
                || !self.sounds.clips.contains_key(&name)
                || !self.sound_budget(actor, kind, 12)
            {
                return;
            }
            // FMOD character events can sustain even with PlaySound flags=0.
            // Stock sends the original cue (including its trigger bit) to
            // every other connection, even after the listener moves away.
            if source.kind == 2 {
                self.sounds.loops.remove(&(actor, name));
                self.push(Target::OthersOfPlayer(actor), kind, bytes.to_vec());
            } else {
                self.stop_loop(actor, &name);
            }
            return;
        }
        let (at, name, looping, stop, vocal) = if kind == PacketType::PlaySound {
            let (Some(source), Ok(name), Ok(flags)) = (emitter(&mut r), r.utf(), r.u8()) else {
                return;
            };
            let Some(at) = self.sound_source(actor, source) else {
                return;
            };
            if flags & !15 != 0 || (flags & 12 == 12) {
                return;
            }
            if flags & 12 != 0 && (r.u8().is_err() || !self.recent_combat(actor)) {
                return;
            }
            let mut stop = vec![0];
            let start = 1 + 2 + if source.at.is_some() { 9 } else { 0 };
            stop.extend_from_slice(&bytes[..start]);
            put_utf(&mut stop, &name);
            (at, name, flags & 1 != 0, stop, source.kind == 2 && flags == 2)
        } else {
            let (Ok(x), Ok(y), Ok(z), Ok(name), Ok(index)) =
                (r.i32(), r.i32(), r.u8(), r.utf(), r.i32())
            else {
                return;
            };
            let at = (x, y, i32::from(z as i8));
            if !self.near_site(actor, at, 5.0)
                || self.site(at).is_none()
                || index < -1
                || (index >= 0
                    && !self
                        .inventory
                        .ground_objects(x, y, at.2)
                        .is_some_and(|count| (index as usize) < count))
            {
                return;
            }
            (at, name, false, Vec::new(), false)
        };
        let clip = if vocal {
            // IsoPlayer sends just the suffix. The receiving client adds
            // the speaker's voice prefix. Stock looks up the bare suffix.
            if !["VoiceMale", "VoiceFemale"].iter().any(|prefix| {
                self.sounds.clips.contains_key(&format!("{prefix}{name}"))
            }) {
                return;
            }
            self.sounds.clips.get(&name).copied().unwrap_or(Clip {
                radius: 70.0,
                looping: false,
            })
        } else {
            let Some(clip) = self.sounds.clips.get(&name).copied() else {
                return;
            };
            clip
        };
        if r.finish().is_err() || !self.sound_budget(actor, kind, 12) || (looping && !clip.looping)
        {
            return;
        }
        let recipients: HashSet<_> = self
            .m8_recipients(at, clip.radius)
            .into_iter()
            .filter(|&observer| observer != actor)
            .collect();
        if looping {
            let entry = Loop {
                payload: bytes.to_vec(),
                stop,
                recipients: recipients.clone(),
                range: clip.radius,
                expires_at: self.now_ms() + 30_000,
            };
            self.sounds.loops.insert((actor, name), entry);
        }
        for observer in recipients {
            self.push(Target::Player(observer), kind, bytes.to_vec());
        }
    }

    fn on_ranged_sound(&mut self, actor: i16, kind: PacketType, bytes: &[u8]) {
        let mut r = Reader::new(bytes);
        let looped = kind == PacketType::LoopedRangedWeaponSound;
        if looped {
            let (Ok(stop), Ok(id)) = (r.bool(), r.i16()) else {
                return;
            };
            if id != actor {
                return;
            }
            if stop {
                if r.bool().is_err() || r.finish().is_err() {
                    return;
                }
                self.stop_loop(actor, "");
                return;
            }
        }
        let (Ok(name), Ok(x), Ok(y), Ok(z)) = (r.utf(), r.f32(), r.f32(), r.u8()) else {
            return;
        };
        if !looped && r.i16().ok() != Some(actor) {
            return;
        }
        let (Ok(inside), Ok(room), Ok(())) = (r.f32(), r.f32(), r.finish()) else {
            return;
        };
        let Some(at) = position_square([x, y, f32::from(z as i8)]) else {
            return;
        };
        let Some(clip) = self.sounds.clips.get(&name).copied() else {
            return;
        };
        let weapon_id = self.hands.get(&actor).map_or(-1, |hands| hands.0);
        if !self.near_site(actor, at, 3.0)
            || !inside.is_finite()
            || !room.is_finite()
            || !self
                .player_weapon(actor, weapon_id)
                .is_some_and(|weapon| weapon.ranged)
            || !self.sound_budget(actor, kind, 15)
        {
            return;
        }
        self.record_sound_context(actor);
        let listeners = if looped {
            self.m8_recipients(at, clip.radius)
        } else {
            // Stock checks the shot's horizontal position on each axis.
            self.positions
                .iter()
                .filter_map(|(&id, &(px, py, _))| {
                    ((px - x).abs() <= clip.radius && (py - y).abs() <= clip.radius)
                        .then_some(id)
                })
                .collect()
        };
        let recipients: HashSet<_> = listeners
            .into_iter()
            .filter(|&observer| observer != actor)
            .collect();
        if looped {
            let mut stop = vec![1];
            put_i16(&mut stop, actor);
            stop.push(1);
            self.sounds.loops.insert(
                (actor, String::new()),
                Loop {
                    payload: bytes.to_vec(),
                    stop,
                    recipients: recipients.clone(),
                    range: clip.radius,
                    expires_at: self.now_ms() + 4_000,
                },
            );
        }
        for observer in recipients {
            self.push(Target::Player(observer), kind, bytes.to_vec());
        }
    }

    fn stop_loop(&mut self, actor: i16, name: &str) {
        let Some(looped) = self.sounds.loops.remove(&(actor, name.to_owned())) else {
            return;
        };
        for listener in looped.recipients {
            self.push(
                Target::Player(listener),
                if name.is_empty() {
                    PacketType::LoopedRangedWeaponSound
                } else {
                    PacketType::StopSound
                },
                looped.stop.clone(),
            );
        }
    }

    fn on_world_noise(&mut self, actor: i16, bytes: &[u8]) {
        let mut r = Reader::new(bytes);
        let parsed = (|| {
            let at = (r.i32().ok()?, r.i32().ok()?, r.i32().ok()?);
            let radius = r.i32().ok()?;
            let volume = r.i32().ok()?;
            let human = r.bool().ok()?;
            let ignore = r.f32().ok()?;
            let stress = r.f32().ok()?;
            let zombie = r.bool().ok()?;
            let repeat = r.bool().ok()?;
            let animals = r.u8().ok()?;
            let stresses_zombies = r.u8().ok()?;
            let id = r.i16().ok()?;
            let id_type = r.u8().ok()?;
            r.finish().ok()?;
            Some((
                at,
                radius,
                volume,
                human,
                ignore,
                stress,
                zombie,
                repeat,
                animals,
                stresses_zombies,
                id,
                id_type,
            ))
        })();
        let Some((
            at,
            radius,
            volume,
            human,
            ignore,
            stress,
            zombie,
            repeat,
            animals,
            stresses_zombies,
            id,
            id_type,
        )) = parsed
        else {
            return;
        };
        if !(1..=800).contains(&radius)
            || !(1..=800).contains(&volume)
            || !ignore.is_finite()
            || !stress.is_finite()
            || !self.sound_budget(actor, PacketType::WorldSoundPacket, 6)
        {
            return;
        }
        if zombie {
            if id_type != 2
                || self.zombies.owner_of(id) != Some(actor)
                || !self
                    .zombies
                    .packet(id)
                    .is_some_and(|z| (z.x - at.0 as f32).hypot(z.y - at.1 as f32) <= 3.0)
            {
                return;
            }
        } else if !self.near_site(actor, at, 4.0)
            || self.sound_actor_at(actor).is_none_or(|(_, _, z)| z != at.2)
            || (id_type != 0 && (id_type != 1 || id != actor))
        {
            return;
        }
        let explicit_context =
            self.recent_combat(actor) || self.timed.iter().any(|action| action.online_id == actor);
        let ordinary_callout = !zombie
            && id_type == 1
            && id == actor
            && matches!(radius, 6 | 30)
            && volume == radius
            && !human
            && ignore == 0.0
            && stress == 1.0
            && !repeat
            && animals == 1
            && stresses_zombies == 1;
        if ordinary_callout {
            self.queue_world_noise(at, radius, bytes.to_vec(), Some(actor));
            return;
        }
        if !zombie && !explicit_context && (radius > 18 || volume > 18 || repeat) {
            return;
        }
        let span = if explicit_context { 150 } else { 18 };
        let payload = world_noise_packet(
            at,
            radius.min(span),
            volume.min(span),
            if zombie { id } else { actor },
            if zombie { 2 } else { 1 },
            human,
            repeat,
        );
        self.queue_world_noise(at, radius.min(span), payload, Some(actor));
    }

    pub(super) fn inject_world_noise(
        &mut self,
        at: At,
        radius: i32,
        volume: i32,
        source: i16,
        source_type: u8,
        humans: bool,
        repeating: bool,
    ) {
        let payload =
            world_noise_packet(at, radius, volume, source, source_type, humans, repeating);
        self.queue_world_noise(at, radius, payload, None);
    }

    pub(super) fn emit_symptom_noise(&mut self, actor: i16, cough: bool) {
        let Some(at) = self.sound_actor_at(actor) else {
            return;
        };
        let (radius, volume) = if cough { (35, 40) } else { (20, 25) };
        let mut payload = world_noise_packet(at, radius, volume, actor, 1, false, false);
        payload[31] = 0; // WorldSoundPacket.stressAnimals
        self.queue_world_noise(at, radius, payload, None);
    }

    pub(super) fn emit_ball_impact_noise(&mut self, at: At) {
        let mut payload = world_noise_packet(at, 600, 600, -1, 0, false, false);
        // IsoBall.Fall uses the six-argument WorldSoundManager.addSound.
        payload[31] = 0; // stressAnimals
        self.queue_world_noise(at, 600, payload, None);
    }

    pub(super) fn emit_stump_removal_noise(&mut self, actor: i16) {
        let Some(at) = self.sound_actor_at(actor) else { return };
        let mut payload = world_noise_packet(at, 10, 10, actor, 1, false, false);
        payload[31] = 0;
        self.send_noise_pulse(at, 10, payload);
    }

    pub(super) fn emit_zombie_door_noise(&mut self, zombie: i16, at: At) {
        let mut payload = world_noise_packet(at, 20, 20, zombie, 2, true, false);
        payload[21..25].copy_from_slice(&4.0_f32.to_be_bytes());
        payload[25..29].copy_from_slice(&15.0_f32.to_be_bytes());
        payload[31] = 0;
        self.push_world_noise(at, 20, payload, None, self.now_ms().saturating_add(1300));
    }

    pub(super) fn emit_structure_impact_noise(&mut self, actor: i16, at: At) {
        let mut payload = world_noise_packet(at, 20, 20, actor, 1, false, false);
        payload[25..29].copy_from_slice(&15.0_f32.to_be_bytes());
        payload[31] = 0;
        // Each structure event is a separate stock pulse, even at the
        // same coordinate in a single tick (impact followed by break).
        self.push_world_noise(at, 20, payload, None, self.now_ms().saturating_add(1300));
    }

    fn queue_world_noise(&mut self, at: At, radius: i32, payload: Vec<u8>, origin: Option<i16>) {
        self.queue_world_noise_for(at, radius, payload, origin, 1300);
    }

    fn queue_world_noise_for(&mut self, at: At, radius: i32, payload: Vec<u8>, origin: Option<i16>, remaining: u64) {
        let now = self.now_ms();
        if self.sounds.noise.iter().any(|event| {
            event.origin == origin && event.payload == payload && event.expires_at > now
        }) {
            return;
        }
        self.push_world_noise(at, radius, payload, origin, now.saturating_add(remaining));
    }

    fn push_world_noise(&mut self, at: At, radius: i32, payload: Vec<u8>, origin: Option<i16>, expires_at: u64) {
        if self.sounds.noise.len() >= 128 {
            self.sounds.noise.remove(0);
        }
        if self.map.is_some() {
            self.fish_noise(at, radius / 6);
        }
        self.sounds.noise.push(Noise {
            at,
            radius,
            origin,
            payload,
            sent: HashSet::new(),
            expires_at,
        });
    }

    pub(super) fn emit_zombie_vocal(&mut self, id: i16, at: At, fatal: bool, melee: bool) {
        if self.sounds.clips.is_empty() {
            return;
        }
        let ordinal = match (fatal, melee) {
            (true, true) => 1,
            (true, false) => 2,
            _ => 3,
        };
        let mut body = id.to_be_bytes().to_vec();
        // In 42.22.2 the receiver reads a legacy byte followed by getEnum.
        body.extend([ordinal, ordinal]);
        for actor in self.m8_recipients(at, 25.0) {
            self.push(Target::Player(actor), PacketType::ZombieSound, body.clone());
        }
    }

    pub(super) fn sound_console(&mut self, input: &str) -> Option<&'static str> {
        let args = nec_game::commands::split_words(input);
        let [mode, args @ ..] = args.as_slice() else {
            return None;
        };
        if mode != "sound" {
            return None;
        }
        let result =
            match args {
                [mode, name] if mode == "global" => self.emit_global_sound(name),
                [mode, name, x, y, z] if mode == "ambient" => parse_site(x, y, z)
                    .filter(|&at| self.site(at).is_some())
                    .is_some_and(|at| self.emit_ambient(at, name)),
                [mode, x, y] if mode == "buildingalarm" => {
                    parse_site(x, y, "0").is_some_and(|at| self.trigger_building_alarm(at))
                }
                _ => return Some(
                    "Usage: sound global name | sound ambient name x y z | sound buildingalarm x y",
                ),
            };
        Some(if result {
            "Sound sent."
        } else {
            "No eligible sound or source."
        })
    }

    // AmbientSoundManager.doGunEvent plays one distant clip and repeats
    // the world sound on dedicated ticks until the second boundary expires.
    pub(super) fn command_gunshot(&mut self) -> &'static str {
        const CLIPS: [&str; 6] = [
            "MetaAssaultRifle1", "MetaPistol1", "MetaShotgun1",
            "MetaPistol2", "MetaPistol3", "MetaShotgun1",
        ];
        let rng = &mut self.ambient_rng;
        let index = rng.below(self.positions.len() as u32);
        if let Some(&(x, y, _)) = self.positions.values().nth(index as usize) {
            let angle = (nec_game::condition::random_unit(rng) - 0.5) * std::f32::consts::TAU;
            let x = (x + 500.0 * angle.cos()).floor() as i32;
            let y = (y + 500.0 * angle.sin()).floor() as i32;
            let initial = (x + rng.below(20) as i32 - 10, y + rng.below(20) as i32 - 10, 0);
            let name = CLIPS[rng.below(6) as usize];
            self.event_noise(initial, 600);
            self.event_noise((x, y, 0), 600);
            let now = self.now_ms();
            self.sounds.ambients.push(((x, y, 0), now / 1000 + 2));
            let mut body = Vec::new();
            put_utf(&mut body, name);
            for value in [x, y, 700] {
                put_i32(&mut body, value);
            }
            put_f32(&mut body, 1.0);
            self.push(Target::Near, PacketType::AddAmbient, body);
        }
        "Gunshot fired"
    }

    pub(super) fn tick_ambients(&mut self, now: u64) {
        if self.sounds.ambients.is_empty() || now < self.sounds.next_ambient {
            return;
        }
        self.sounds.next_ambient = now + 100;
        self.sounds.ambients.retain(|&(_, end)| now / 1000 < end);
        for i in 0..self.sounds.ambients.len() {
            self.event_noise(self.sounds.ambients[i].0, 600);
        }
    }

    fn emit_ambient(&mut self, at: At, name: &str) -> bool {
        let Some(clip) = self.sounds.clips.get(name) else {
            return false;
        };
        let mut body = Vec::new();
        put_utf(&mut body, name);
        for value in [at.0, at.1, clip.radius as i32] {
            put_i32(&mut body, value);
        }
        put_f32(&mut body, 1.0);
        for actor in self.m8_recipients(at, clip.radius) {
            self.push(Target::Player(actor), PacketType::AddAmbient, body.clone());
        }
        true
    }

    fn emit_global_sound(&mut self, name: &str) -> bool {
        let Some(event) = self.sounds.event_paths.get(name).cloned() else {
            return false;
        };
        self.play_at_every_player(&event, None);
        true
    }

    pub(super) fn play_at_every_player(&mut self, event: &str, excluded: Option<i16>) {
        let recipients: Vec<_> = self
            .positions
            .iter()
            .filter_map(|(&actor, &position)| {
                let deaf = self.bodies.get(&actor).is_some_and(|body| {
                    body.condition.traits.iter().any(|name| name == "base:deaf")
                });
                (!deaf && Some(actor) != excluded).then_some((actor, position))
            })
            .collect();
        for (actor, (x, y, z)) in recipients {
            let mut body = Vec::new();
            put_utf(&mut body, event);
            for coord in [x, y, z] {
                put_i32(&mut body, coord.floor() as i32);
            }
            self.push(
                Target::Player(actor),
                PacketType::PlaySoundEveryPlayer,
                body,
            );
        }
    }

    fn trigger_building_alarm(&mut self, at: At) -> bool {
        if self
            .map
            .as_ref()
            .is_none_or(|map| map.building_id_at(at.0, at.1, at.2).is_none())
            || self.sounds.building_alarms.contains_key(&at)
        {
            return false;
        }
        let now = self.now_ms();
        self.sounds.building_alarms.insert(at, BuildingAlarm {
            expires_at: now + 35_000, repeat_after: now, radius: 200,
        });
        let mut body = at.0.to_be_bytes().to_vec();
        put_i32(&mut body, at.1);
        for actor in self.m8_recipients(at, 100.0) {
            self.push(Target::Player(actor), PacketType::AddAlarm, body.clone());
        }
        self.inject_world_noise(at, 200, 200, -1, 0, true, true);
        true
    }

    pub(super) fn stage_window_alarm(&self, at: At, north: bool, writes: &mut Vec<StoreWrite>) -> Option<At> {
        let map = self.map.as_ref()?;
        let (x, y, z) = at;
        let inside = if map.room_id_at(x, y, z).is_some() {
            at
        } else {
            (x - i32::from(!north), y - i32::from(north), z)
        };
        self.stage_building_alarm(inside, writes)
    }

    pub(super) fn building_alarm_key(building: nec_world::BuildingId) -> Key {
        Key::Meta(format!("building-alarm/{}/{}/{}", building.cell.0, building.cell.1, building.index))
    }

    pub(super) fn spawn_building_disarm(&self, player: i16) -> Option<StoreWrite> {
        let (x, y, z) = self.sound_actor_at(player)?;
        let building = self.map.as_ref()?.building_id_at(x, y, z)?;
        let key = Self::building_alarm_key(building);
        self.inventory.store().get(&key).is_none().then(|| StoreWrite::put(key, vec![1]))
    }

    fn roll_building_alarm(&self, building: nec_world::BuildingId) -> Option<i32> {
        if self.sandbox.house_alarm_frequency == 1 {
            return None;
        }
        let initial_grid = nec_game::electricity::grid_available(&self.sandbox, self.world_age, false);
        let baseline = if initial_grid { 9 } else { 11 };
        let chances = [0, 5, 3, 0, -3, -5];
        let denominator = (baseline + chances[usize::from(self.sandbox.house_alarm_frequency - 1)]) as u32;
        let seed = self.zombie_seed
            ^ (building.cell.0 as u64).rotate_left(17)
            ^ (building.cell.1 as u64).rotate_left(42)
            ^ (building.index as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut rng = nec_game::loot::Rng::new(seed);
        if rng.below(denominator) != 0 {
            return None;
        }
        let decay = [0, 30, 60, 180, 360, 1800][usize::from(self.sandbox.house_alarm_decay - 1)];
        let decay = if decay == 0 { 0 } else { rng.below(decay) as i32 };
        Some(decay)
    }

    pub(crate) fn load_building_alarms(&mut self) -> std::io::Result<()> {
        const KEY: &str = "building-alarms/v1";
        let Some(map) = self.map.as_ref() else { return Ok(()) };
        // Include negative rolls so changing the sandbox only affects newly added buildings.
        // The separate consumed markers remain transactional with individual world actions.
        let mut saved = std::collections::BTreeMap::new();
        if let Some(bytes) = self.inventory.store().try_meta(KEY)? {
            type Entry = (((i32, i32), usize), Option<i32>);
            for (id, decay) in serde_json::from_slice::<Vec<Entry>>(&bytes)? {
                if decay.is_some_and(|days| !(0..1800).contains(&days)) || saved.insert(id, decay).is_some() {
                    return Err(std::io::Error::other("invalid saved building alarm"));
                }
            }
        }
        let count = saved.len();
        let mut armed = HashMap::new();
        for &building in map.large_buildings() {
            let value = saved.entry((building.cell, building.index))
                .or_insert_with(|| self.roll_building_alarm(building));
            if let Some(days) = *value {
                armed.insert(building, days);
            }
        }
        if saved.len() != count {
            let bytes = serde_json::to_vec(&saved.into_iter().collect::<Vec<_>>())?;
            self.inventory.store_mut().set_meta(KEY, &bytes)?;
        }
        self.sounds.initial_alarms = armed;
        Ok(())
    }

    fn stage_building_alarm(&self, (x, y, z): At, writes: &mut Vec<StoreWrite>) -> Option<At> {
        let map = self.map.as_ref()?;
        let (_, room) = map.room_id_at(x, y, z)?;
        let building = map.building_id_at(x, y, z)?;
        let key = Self::building_alarm_key(building);
        if self.inventory.store().get(&key).is_some() {
            return None;
        }
        let &decay = self.sounds.initial_alarms.get(&building)?;
        writes.push(StoreWrite::put(key, vec![1]));
        self.alarm_center(building, room, decay)
    }

    pub(super) fn command_alarm(&mut self, actor: Option<i16>) -> &'static str {
        let Some(actor) = actor else { return "Not in a room" };
        let Some((x, y, z)) = self.sound_actor_at(actor) else { return "Not in a room" };
        let Some(map) = self.map.as_ref() else { return "Not in a room" };
        let Some((_, room)) = map.room_id_at(x, y, z) else { return "Not in a room" };
        let Some(building) = map.building_id_at(x, y, z) else { return "Not in a room" };
        // Stock arms even an already explored building, then consumes the alarm
        // and explores every room whether or not the grid still supplies power.
        let decay = self.sounds.initial_alarms.get(&building).copied().unwrap_or(0);
        let center = self.alarm_center(building, room, decay);
        let mut writes = vec![StoreWrite::put(Self::building_alarm_key(building), vec![1])];
        self.stage_spawn_building_exploration(actor, &mut writes);
        if self.inventory.store_mut().commit(&writes).is_err() {
            return "Could not save building alarm.";
        }
        if let Some(center) = center {
            self.start_armed_building_alarm(center);
        }
        "Alarm sounded"
    }

    fn alarm_center(&self, building: nec_world::BuildingId, room: usize, decay: i32) -> Option<At> {
        let map = self.map.as_ref()?;
        let rooms = map.building_rooms(building);
        let room = rooms.iter().find(|&(id, _)| *id == room)?.1.rectangles.as_slice();
        let left = room.iter().map(|rect| rect.0).min()?;
        let top = room.iter().map(|rect| rect.1).min()?;
        if !nec_game::electricity::grid_available_with_decay(
            &self.sandbox, self.world_age, self.pump_grid_excluded(left, top), decay,
        ) {
            return None;
        }
        let right = room.iter().map(|rect| rect.0 + rect.2).max()?;
        let bottom = room.iter().map(|rect| rect.1 + rect.3).max()?;
        Some((left + (right - left) / 2, top + (bottom - top) / 2, 0))
    }

    pub(super) fn start_armed_building_alarm(&mut self, at: At) {
        let now = self.now_ms();
        self.sounds.building_alarms.insert(at, BuildingAlarm {
            expires_at: now + 49_000, repeat_after: now + 3_000, radius: 600,
        });
        let mut body = at.0.to_be_bytes().to_vec();
        put_i32(&mut body, at.1);
        self.push(Target::Near, PacketType::AddAlarm, body);
        self.inject_world_noise(at, 600, 600, -1, 0, true, true);
    }

    fn tick_building_entries(&mut self) {
        if self.sounds.initial_alarms.is_empty() {
            return;
        }
        self.sounds.alarm_entry_squares.retain(|actor, _| self.positions.contains_key(actor));
        let players: Vec<_> = self.positions.keys().copied().collect();
        for actor in players {
            if !self.health_sync.contains_key(&actor) || self.dead.contains(&actor) || self.player_invisible(actor) {
                self.sounds.alarm_entry_squares.remove(&actor);
                continue;
            }
            let Some(at) = self.sound_actor_at(actor) else { continue };
            if self.sounds.alarm_entry_squares.get(&actor) == Some(&at) {
                continue;
            }
            let mut writes = Vec::new();
            let alarm = self.stage_building_alarm(at, &mut writes);
            if !writes.is_empty() && self.inventory.store_mut().commit(&writes).is_err() {
                continue;
            }
            self.sounds.alarm_entry_squares.insert(actor, at);
            if let Some(center) = alarm {
                self.start_armed_building_alarm(center);
            }
        }
    }

    pub(super) fn emit_character_audio(&mut self, source: i16, name: &str) {
        self.emit_character_audio_with_flags(source, name, &[0]);
    }

    pub(super) fn emit_character_voice(&mut self, source: i16, name: &str) {
        self.emit_character_audio_with_flags(source, name, &[2]);
    }

    pub(super) fn emit_character_melee_audio(&mut self, source: i16, name: &str, material: u8) {
        self.emit_character_audio_with_flags(source, name, &[8, material]);
    }

    fn emit_character_audio_with_flags(&mut self, source: i16, name: &str, flags: &[u8]) {
        let Some(&(x, y, _)) = self.positions.get(&source) else { return };
        let recipients: Vec<_> = self.positions.iter().filter_map(|(&id, &(px, py, _))| {
            let range = f32::from(self.player_relevant_range(id)) * 8.0;
            ((x - px).abs() <= range && (y - py).abs() <= range).then_some(id)
        }).collect();
        let mut payload = vec![2]; // MovingObject player emitter.
        payload.extend(source.to_be_bytes());
        put_utf(&mut payload, name);
        payload.extend_from_slice(flags);
        for id in recipients {
            self.push(Target::Player(id), PacketType::PlaySound, payload.clone());
        }
    }

    pub(super) fn emit_world_audio(&mut self, at: At, name: &str) {
        let Some(clip) = self.sounds.clips.get(name) else {
            return;
        };
        let recipients = self.m8_recipients(at, clip.radius);
        self.emit_world_audio_to(at, name, recipients);
    }

    pub(super) fn emit_structure_audio(&mut self, at: At, name: &str) {
        self.emit_square_audio(at, name, 20.0);
    }

    pub(super) fn emit_chat_audio(&mut self, actor: i16, name: &str) {
        if let Some(at) = self.sound_actor_at(actor) {
            self.emit_square_audio(at, name, 3.0);
        }
    }

    pub(super) fn emit_square_audio(&mut self, at: At, name: &str, radius: f32) {
        // GameServer.PlayWorldSound checks twice the radius along each axis.
        let reach = radius * 2.0;
        let recipients = self.positions.iter().filter_map(|(&actor, &(x, y, _))| {
            ((x - at.0 as f32).abs() <= reach && (y - at.1 as f32).abs() <= reach)
                .then_some(actor)
        }).collect();
        self.emit_world_audio_to(at, name, recipients);
    }

    fn emit_world_audio_to(&mut self, at: At, name: &str, recipients: Vec<i16>) {
        let mut body = Vec::new();
        put_i32(&mut body, at.0);
        put_i32(&mut body, at.1);
        body.push(at.2 as i8 as u8);
        put_utf(&mut body, name);
        put_i32(&mut body, -1);
        for actor in recipients {
            self.push(
                Target::Player(actor),
                PacketType::PlayWorldSound,
                body.clone(),
            );
        }
    }

    pub(super) fn tick_sounds(&mut self, now: u64) {
        if now < self.sounds.tick {
            return;
        }
        self.sounds.tick = now + 125;
        self.tick_building_entries();
        self.sounds.building_alarms.retain(|_, alarm| alarm.expires_at > now);
        let alarms: Vec<_> = self.sounds.building_alarms.iter()
            .filter_map(|(&at, alarm)| (alarm.repeat_after <= now).then_some((at, alarm.radius)))
            .collect();
        for (at, radius) in alarms {
            self.inject_world_noise(at, radius, radius, -1, 0, true, true);
        }
        self.tick_alarms();
        let loops: Vec<_> = self
            .sounds
            .loops
            .iter()
            .map(|((actor, name), previous)| (*actor, name.clone(), previous.clone()))
            .collect();
        for (actor, name, previous) in loops {
            let Some(at) = self
                .sound_actor_at(actor)
                .filter(|_| !self.dead.contains(&actor) && previous.expires_at > now)
            else {
                self.stop_loop(actor, &name);
                continue;
            };
            let recipients: HashSet<_> = self
                .m8_recipients(at, previous.range)
                .into_iter()
                .filter(|&player| player != actor)
                .collect();
            for &new in recipients.difference(&previous.recipients) {
                self.push(
                    Target::Player(new),
                    if name.is_empty() {
                        PacketType::LoopedRangedWeaponSound
                    } else {
                        PacketType::PlaySound
                    },
                    previous.payload.clone(),
                );
            }
            for &old in previous.recipients.difference(&recipients) {
                self.push(
                    Target::Player(old),
                    if name.is_empty() {
                        PacketType::LoopedRangedWeaponSound
                    } else {
                        PacketType::StopSound
                    },
                    previous.stop.clone(),
                );
            }
            if let Some(sound) = self.sounds.loops.get_mut(&(actor, name)) {
                sound.recipients = recipients;
            }
        }
        let mut pending = std::mem::take(&mut self.sounds.noise);
        pending.retain(|event| event.expires_at > now);
        for event in &mut pending {
            let mut recipients: HashSet<_> = self
                .m8_recipients(event.at, event.radius as f32)
                .into_iter()
                .collect();
            recipients.extend(
                self.zombies
                    .near(event.at.0 as f32, event.at.1 as f32, event.radius as f32)
                    .into_iter()
                    .filter_map(|(id, _, _)| self.zombies.owner_of(id)),
            );
            if let Some(origin) = event.origin {
                recipients.remove(&origin);
            }
            for actor in recipients {
                if event.sent.insert(actor) {
                    self.push(
                        Target::Player(actor),
                        PacketType::WorldSoundPacket,
                        event.payload.clone(),
                    );
                }
            }
        }
        self.sounds.noise = pending;
    }

    pub(super) fn leave_sounds(&mut self, actor: i16) {
        let names: Vec<_> = self
            .sounds
            .loops
            .keys()
            .filter_map(|(id, name)| (*id == actor).then_some(name.clone()))
            .collect();
        for name in names {
            self.stop_loop(actor, &name);
        }
        for sound in self.sounds.loops.values_mut() {
            sound.recipients.remove(&actor);
        }
        self.sounds.combat.remove(&actor);
        self.sounds.rates.retain(|(id, _), _| *id != actor);
    }

    fn on_alarm(&mut self, actor: i16, kind: PacketType, bytes: &[u8]) {
        let mut r = Reader::new(bytes);
        let (container, at) = if kind == PacketType::SyncPlayerAlarmClock {
            if r.i16()
                .ok()
                .is_none_or(|slot| self.slots.get(&actor).copied() != Some(slot))
            {
                return;
            }
            let Some(at) = self.sound_actor_at(actor) else {
                return;
            };
            (ContainerId::PlayerInventory { player: actor }, at)
        } else {
            let (Ok(x), Ok(y), Ok(z)) = (r.i32(), r.i32(), r.u8()) else {
                return;
            };
            let at = (x, y, i32::from(z as i8));
            if !self.near_site(actor, at, 3.0) || !self.house_interaction_allowed(actor, x, y) {
                return;
            }
            let Some(id) = r.i32().ok() else {
                return;
            };
            let _ = self.apply_alarm(
                actor,
                kind,
                ContainerId::WorldObject {
                    x,
                    y,
                    z: z as i8,
                    world_item_id: id,
                },
                at,
                id,
                &mut r,
            );
            return;
        };
        let Ok(id) = r.i32() else {
            return;
        };
        let _ = self.apply_alarm(actor, kind, container, at, id, &mut r);
    }

    fn apply_alarm(
        &mut self,
        actor: i16,
        kind: PacketType,
        container: ContainerId,
        at: At,
        id: i32,
        r: &mut Reader<'_>,
    ) -> Option<()> {
        let stop = r.bool().ok()?;
        let item = self
            .inventory
            .items_in(&container)
            .ok()?
            .into_iter()
            .find(|item| item.id() == id)?;
        let info = self.inventory.catalog().info(item.registry_id())?;
        let clothing = info.script.kind == "alarmclockclothing";
        if !clothing && info.script.kind != "alarmclock" {
            return None;
        }
        let mut alarm = if clothing {
            item.alarm_clothing()?.alarm
        } else {
            item.alarm_clock()?
        };
        if stop {
            alarm.ring_since = -1.0;
            alarm.force_dont_ring = self.clock().time_of_day as i32;
        } else {
            alarm.hour = r.i32().ok()?;
            alarm.minutes = r.i32().ok()?;
            let _untrusted_ring_suppression = r.i32().ok()?;
            alarm.set = r.bool().ok()?;
            if !(0..24).contains(&alarm.hour) || !(0..60).contains(&alarm.minutes) {
                return None;
            }
        }
        r.finish().ok()?;
        let next = item.with_alarm(alarm, clothing)?;
        let edits = [ItemEdit {
            container,
            remove: Some(id),
            insert: Some(next),
        }];
        self.inventory.apply_item_edits(&edits, Vec::new()).ok()?;
        let mut payload = Vec::new();
        if kind == PacketType::SyncPlayerAlarmClock {
            put_i16(&mut payload, actor);
        } else {
            put_i32(&mut payload, at.0);
            put_i32(&mut payload, at.1);
            payload.push(at.2 as i8 as u8);
            self.sounds.world_alarms.insert((at, id));
        }
        put_i32(&mut payload, id);
        payload.push(stop.into());
        if !stop {
            put_i32(&mut payload, alarm.hour);
            put_i32(&mut payload, alarm.minutes);
            put_i32(&mut payload, alarm.force_dont_ring);
            payload.push(alarm.set.into());
        }
        self.announce_m8_square(at, kind, payload);
        Some(())
    }

    fn tick_alarms(&mut self) {
        let minute = (self.world_age * 60.0).floor() as i64;
        if self.sounds.next_alarm == minute {
            return;
        }
        self.sounds.next_alarm = minute;
        let local = (self.clock().time_of_day * 60.0).floor() as i32;
        let world: Vec<_> = self.sounds.world_alarms.iter().copied().collect();
        let clock = |catalog: &nec_game::inventory::ItemCatalog, item: &nec_proto::item::ItemRecord| {
            let alarm = match catalog.info(item.registry_id()).map(|info| info.script.kind.as_str()) {
                Some("alarmclock") => item.alarm_clock(),
                Some("alarmclockclothing") => item.alarm_clothing().map(|clothing| clothing.alarm),
                _ => None,
            };
            alarm.is_some_and(|alarm| {
                alarm.set
                    && (0..24).contains(&alarm.hour)
                    && (0..60).contains(&alarm.minutes)
                    && alarm.hour * 60 + alarm.minutes == local
                    && alarm.force_dont_ring != alarm.hour
            })
        };
        let players: Vec<_> = self.positions.keys().copied().collect();
        for player in players {
            let Some(at) = self.sound_actor_at(player) else {
                continue;
            };
            let items = self
                .inventory
                .items_in(&ContainerId::PlayerInventory { player })
                .unwrap_or_default();
            if items.iter().any(|item| clock(self.inventory.catalog(), item)) {
                self.emit_world_audio(at, "AlarmClockLoop");
                self.inject_world_noise(at, 35, 35, player, 1, false, true);
            }
        }
        for (at, id) in world {
            let container = ContainerId::WorldObject {
                x: at.0,
                y: at.1,
                z: at.2 as i8,
                world_item_id: id,
            };
            let items = self.inventory.items_in(&container).unwrap_or_default();
            if items.iter().any(|item| clock(self.inventory.catalog(), item)) {
                self.emit_world_audio(at, "AlarmClockLoop");
                self.inject_world_noise(at, 35, 35, -1, 0, false, true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ambient_event_broadcasts_one_clip_with_local_pulses_until_expiry() {
        let mut game = crate::game::tests::game();
        game.positions.clear();
        game.outbox.clear();
        assert_eq!(game.console_command("gunshot"), "Gunshot fired");
        assert!(game.outbox.is_empty());
        game.positions.insert(1, (0.0, 0.0, 0.0));
        assert_eq!(game.console_command("gunshot"), "Gunshot fired");
        let clip = game.outbox.pop().unwrap();
        assert!(matches!(clip.target, Target::Near));
        assert_eq!(clip.kind, PacketType::AddAmbient);
        let mut r = Reader::new(&clip.payload);
        assert!(r.utf().unwrap().starts_with("Meta"));
        let x = r.i32().unwrap();
        let y = r.i32().unwrap();
        assert!(((x as f32).hypot(y as f32) - 500.0).abs() < 1.5);
        assert_eq!(r.i32().unwrap(), 700);
        assert_eq!(r.f32().unwrap(), 1.0);
        assert_eq!(game.outbox.len(), 2);
        for packet in &game.outbox {
            assert_eq!(packet.kind, PacketType::WorldSoundPacket);
            let mut r = Reader::new(&packet.payload);
            assert!((-10..10).contains(&(r.i32().unwrap() - x)));
            assert!((-10..10).contains(&(r.i32().unwrap() - y)));
            assert_eq!((r.i32().unwrap(), r.i32().unwrap(), r.i32().unwrap()), (0, 600, 600));
        }
        let end = game.sounds.ambients[0].1 * 1000;
        game.tick_ambients(end - 100);
        game.tick_ambients(end - 99);
        game.tick_ambients(end);
        assert!(game.sounds.ambients.is_empty());
        assert_eq!(game.outbox.len(), 3);
        assert_eq!(game.outbox[1].payload, game.outbox[2].payload);
    }

    #[test]
    fn saved_negative_alarm_rolls_survive_frequency_changes_and_bad_data_is_rejected() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        let mut options = Vec::new();
        nec_proto::connection::write_sandbox_options(&mut options, &[("Alarm", "1")], "Apocalypse");
        game.inventory.store_mut().set_meta("m7:sandbox:v1", &options).unwrap();
        game.load_services().unwrap();
        assert_eq!(game.sandbox.house_alarm_frequency, 1);
        game.load_building_alarms().unwrap();
        assert!(game.sounds.initial_alarms.is_empty());
        game.sandbox.house_alarm_frequency = 6;
        assert!(data.world.large_buildings().iter().any(|&id| game.roll_building_alarm(id).is_some()));
        game.load_building_alarms().unwrap();
        assert!(game.sounds.initial_alarms.is_empty());
        for bad in [b"[".as_slice(), b"[[[[41,40],40],1800]]", b"[[[[41,40],40],0],[[[41,40],40],null]]"] {
            game.inventory.store_mut().set_meta("building-alarms/v1", bad).unwrap();
            assert!(game.load_building_alarms().is_err());
            assert_eq!(game.inventory.store().meta("building-alarms/v1").unwrap(), bad);
        }
    }

    #[test]
    fn command_alarm_rearms_explored_rooms_but_requires_power_and_a_committed_save() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 19));
        game.set_world(data.world.clone());
        game.set_sandbox(nec_game::population::Sandbox::parse("Alarm = 1,\nElecShutModifier = 14,"));
        let id = data.world.building_id_at(10779, 9424, 0).unwrap();
        game.positions.insert(1, (10779.5, 9424.5, 0.0));
        assert_eq!(game.command_alarm(None), "Not in a room");
        fail();
        assert_eq!(game.command_alarm(Some(1)), "Could not save building alarm.");
        assert!(game.sounds.building_alarms.is_empty());
        assert!(game.inventory.store().get(&Game::building_alarm_key(id)).is_none());
        for _ in 0..2 {
            game.outbox.clear();
            assert_eq!(game.command_alarm(Some(1)), "Alarm sounded");
            let alarm = game.outbox.iter().find(|m| m.kind == PacketType::AddAlarm).unwrap();
            assert_eq!(alarm.payload, [10779_i32.to_be_bytes(), 9425_i32.to_be_bytes()].concat());
        }
        for (room, _) in data.world.building_rooms(id) {
            let key = crate::game::building_keys::room_visit(id.cell, room);
            assert!(game.inventory.store().meta(&key).is_some());
        }
        game.outbox.clear();
        game.world_age = 15.0 * 24.0;
        assert_eq!(game.command_alarm(Some(1)), "Alarm sounded");
        assert!(!game.outbox.iter().any(|m| m.kind == PacketType::AddAlarm));
        game.sounds.initial_alarms.insert(id, 2);
        assert_eq!(game.command_alarm(Some(1)), "Alarm sounded");
        assert!(game.outbox.iter().any(|m| m.kind == PacketType::AddAlarm));
    }

    #[test]
    fn window_alarm_consumes_one_building_state_and_honors_battery_decay() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        game.set_sandbox(nec_game::population::Sandbox::parse(
            "Alarm = 6,\nAlarmDecay = 6,\nElecShutModifier = 14,",
        ));
        let at = (10634, 10264, 0);
        game.world_age = 15.0 * 24.0;
        let id = data.world.building_id_at(at.0, at.1, at.2).or_else(|| data.world.building_id_at(at.0, at.1 - 1, 0)).unwrap();
        assert!(data.world.large_buildings().contains(&id));
        game.zombie_seed = (0..100).find(|&seed| {
            game.zombie_seed = seed;
            game.roll_building_alarm(id).is_some_and(|days| days > 1)
        }).expect("a seeded armed building with a charged backup battery");

        game.sandbox.house_alarm_decay = 1;
        assert_eq!(game.roll_building_alarm(id), Some(0));
        game.sounds.initial_alarms.insert(id, 0);
        let mut unpowered = Vec::new();
        assert!(game.stage_window_alarm(at, true, &mut unpowered).is_none());
        assert_eq!(unpowered.len(), 1);
        game.sandbox.house_alarm_decay = 6;
        game.load_building_alarms().unwrap();
        let original = game.sounds.initial_alarms.clone();
        assert!(original[&id] > 1);
        let mut restarted = Game::new(game.inventory);
        restarted.set_world(data.world.clone());
        restarted.set_sandbox(game.sandbox);
        restarted.world_age = game.world_age;
        let mut game = restarted;
        game.sandbox.house_alarm_frequency = 1;
        game.sandbox.house_alarm_decay = 1;
        game.load_building_alarms().unwrap();
        assert_eq!(game.sounds.initial_alarms, original);

        let mut writes = Vec::new();
        let center = game.stage_window_alarm(at, true, &mut writes).unwrap();
        assert!(game.outbox.is_empty());
        let inside = if data.world.room_id_at(at.0, at.1, at.2).is_some() {
            at
        } else {
            (at.0, at.1 - 1, at.2)
        };
        let standing = (inside.0 as f32 + 0.5, inside.1 as f32 + 0.5, 0.0);
        game.positions.insert(1, standing);
        game.tick_building_entries();
        assert!(game.outbox.is_empty());
        game.prepare_character(1, "alarm-entry-test", 0, &[], &[], &[]).unwrap();
        assert!(game.player_ready(1, (0.5, 0.5, 0.0)));
        game.positions.insert(1, standing);
        game.outbox.clear();
        game.tick_building_entries();
        assert_eq!(game.outbox.iter().filter(|message| message.kind == PacketType::AddAlarm).count(), 1);
        assert_eq!(game.sounds.building_alarms[&center].radius, 600);
        assert!(game.stage_window_alarm(at, true, &mut Vec::new()).is_none());
        game.outbox.clear();
        game.tick_building_entries();
        assert!(game.outbox.is_empty());

        let mut joining = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        joining.set_world(data.world.clone());
        joining.set_sandbox(game.sandbox.clone());
        joining.world_age = game.world_age;
        joining.zombie_seed = game.zombie_seed;
        let saved = game.inventory.store().try_meta("building-alarms/v1").unwrap().unwrap();
        joining.inventory.store_mut().set_meta("building-alarms/v1", &saved).unwrap();
        joining.load_building_alarms().unwrap();
        assert_eq!(joining.sounds.initial_alarms, original);
        assert!(joining.stage_window_alarm(at, true, &mut Vec::new()).is_some());
        joining.prepare_character(1, "spawn-alarm-test", 0, &[], &[], &[]).unwrap();
        joining.positions.insert(1, standing);
        let mut unexplored_rooms = Vec::new();
        joining.stage_spawn_building_exploration(1, &mut unexplored_rooms);
        assert!(unexplored_rooms.len() > 2);
        assert!(joining.player_ready(1, standing));
        let mut remaining_rooms = Vec::new();
        joining.stage_spawn_building_exploration(1, &mut remaining_rooms);
        assert!(remaining_rooms.is_empty());
        assert!(joining.stage_window_alarm(at, true, &mut Vec::new()).is_none());
        let mut restored = Game::new(game.inventory);
        restored.set_world(data.world.clone());
        restored.load_building_alarms().unwrap();
        assert_eq!(restored.sounds.initial_alarms, original);
        assert!(restored.stage_window_alarm(at, true, &mut Vec::new()).is_none());
        joining.outbox.clear();
        joining.tick_building_entries();
        assert!(joining.outbox.is_empty());
    }

    #[test]
    fn alarm_tick_ignores_non_clocks_and_invalid_clock_times() {
        let mut game = crate::game::tests::game();
        game.positions.insert(1, (10.5, 10.5, 0.0));
        let root = ContainerId::PlayerInventory { player: 1 };
        for (registry, id) in [(3, 100), (20, 101)] {
            let item = nec_proto::item::ItemRecord::fresh_alarm_clock(
                registry,
                id,
                nec_proto::tails::AlarmTail {
                    hour: i32::MAX,
                    minutes: 0,
                    set: true,
                    ..nec_proto::tails::AlarmTail::UNSET
                },
            );
            game.inventory.insert_item(&root, item).unwrap();
        }
        game.sounds.next_alarm = -1;
        game.tick_alarms();
        assert!(game.outbox.is_empty());
    }

    #[test]
    fn idle_stock_callout_reaches_the_owned_zombie_once_and_never_echoes() {
        use nec_game::{inventory::Inventory, loot::LootTables};
        let mut game = Game::new(Inventory::new(
            Box::new(nec_game::fixtures::FakeMap),
            Box::new(nec_persist::MemoryStore::new()),
            nec_game::fixtures::catalog(),
            LootTables::default(),
            1,
        ));
        game.positions.extend([
            (1, (10.5, 10.5, 0.0)),
            (2, (34.5, 10.5, 0.0)),
            (3, (100.5, 100.5, 0.0)),
        ]);
        game.zombies
            .insert(nec_proto::zombie::ZombiePacket::new(7, 34.5, 10.5));
        let connections = game.zombie_connections();
        game.zombies.tick(3_000, &connections);
        assert_eq!(game.zombies.owner_of(7), Some(2));
        // The same native callout carries a separate vocal event. Its
        // suffix has no standalone clip and uses stock's default range.
        game.sounds.clips.insert(
            "VoiceFemaleShoutHey".into(),
            Clip { radius: 150.0, looping: false },
        );
        let mut voice = vec![2, 0, 1];
        put_utf(&mut voice, "ShoutHey");
        voice.push(2);
        game.on_sound_packet(1, PacketType::PlaySound, &voice);
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox[0].target, Target::Player(2));
        assert_eq!(game.outbox[0].payload, voice);
        game.outbox.clear();
        *voice.last_mut().unwrap() = 0;
        game.on_sound_packet(1, PacketType::PlaySound, &voice);
        *voice.last_mut().unwrap() = 2;
        voice[5] = b'X';
        game.on_sound_packet(1, PacketType::PlaySound, &voice);
        assert!(game.outbox.is_empty());
        let callout = world_noise_packet((10, 10, 0), 30, 30, 1, 1, false, false);
        assert_eq!(
            callout,
            [
                0, 0, 0, 10, 0, 0, 0, 10, 0, 0, 0, 0, 0, 0, 0, 30, 0, 0, 0, 30, 0, 0, 0, 0, 0, 63,
                128, 0, 0, 0, 0, 1, 1, 0, 1, 1,
            ]
        );
        let send = |game: &mut Game, wire: &[u8]| {
            game.on_sound_packet(1, PacketType::WorldSoundPacket, wire)
        };
        send(&mut game, &callout);
        send(&mut game, &callout);
        game.tick_sounds(125);
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox[0].target, Target::Player(2));
        assert_eq!(game.outbox[0].payload, callout);
        assert_eq!(game.zombies.owner_of(7), Some(2));
        game.outbox.clear();
        game.tick_sounds(250);
        assert!(game.outbox.is_empty());
        // Ownership can make a peer relevant even when the owner's player is outside the radius.
        game.positions.insert(2, (50.5, 10.5, 0.0));
        game.skew_ms = 2_000;
        game.tick_sounds(2_000);
        send(&mut game, &callout);
        game.tick_sounds(2_125);
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox[0].target, Target::Player(2));
        game.outbox.clear();
        let sneak = world_noise_packet((10, 10, 0), 6, 6, 1, 1, false, false);
        game.positions.insert(2, (13.5, 10.5, 0.0));
        send(&mut game, &sneak);
        game.tick_sounds(2_250);
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox[0].payload, sneak);
        assert_eq!(game.outbox[0].target, Target::Player(2));
        let mut bad_stress = callout.clone();
        bad_stress[32] = 0;
        for invalid in [
            world_noise_packet((10, 10, 0), 31, 31, 1, 1, false, false),
            world_noise_packet((10, 10, 0), 30, 31, 1, 1, false, false),
            world_noise_packet((10, 10, 0), 30, 30, 2, 1, false, false),
            world_noise_packet((10, 10, 0), 30, 30, -1, 0, false, false),
            world_noise_packet((18, 10, 0), 30, 30, 1, 1, false, false),
            world_noise_packet((10, 10, 1), 30, 30, 1, 1, false, false),
            world_noise_packet((10, 10, 0), 30, 30, 1, 1, false, true),
            bad_stress,
        ] {
            game.sounds.rates.clear();
            let before = game.sounds.noise.len();
            send(&mut game, &invalid);
            assert_eq!(game.sounds.noise.len(), before);
        }
        game.outbox.clear();
        game.positions.insert(3, (13.0, 10.0, 0.0));
        game.tick_sounds(4_000);
        assert!(game.outbox.is_empty());
    }

    #[test]
    fn cap_gun_discharge_relays_across_the_stock_horizontal_sound_area() {
        use nec_game::{inventory::{Inventory, ItemCatalog}, loot::LootTables};
        use nec_persist::MemoryStore;
        use nec_proto::inventory::ContainerId;

        let media = nec_game::find_media_dir().unwrap();
        let scripts = nec_game::scripts::scan(&media.join("scripts")).unwrap();
        let catalog = ItemCatalog::from_scripts(&scripts);
        let mut game = Game::new(Inventory::new(
            Box::new(nec_game::fixtures::FakeMap),
            Box::new(MemoryStore::new()),
            catalog,
            LootTables::default(),
            1,
        ));
        let descriptor = nec_proto::default_survivor_desc("tester", "");
        game.prepare_character(1, "tester", 0, &[], &descriptor, &[])
            .unwrap();
        game.player_ready(1, (10.5, 10.5, 0.0));
        let registry = game
            .inventory
            .catalog()
            .lookup("Base.Revolver_CapGun")
            .unwrap();
        let gun = game.inventory.build_item(registry, 100).unwrap();
        game.inventory
            .insert_item(&ContainerId::PlayerInventory { player: 1 }, gun)
            .unwrap();
        game.hands.insert(1, (100, -1));
        game.positions.insert(2, (1010.5, 1010.5, 3.0));
        game.positions.insert(3, (1011.5, 10.5, 0.0));
        game.load_sound_content(Some(&media));
        game.outbox.clear();

        let mut payload = Vec::new();
        put_utf(&mut payload, "CapGunRevolverShoot");
        payload.extend(10.5f32.to_be_bytes());
        payload.extend(10.5f32.to_be_bytes());
        payload.push(0);
        put_i16(&mut payload, 1);
        payload.extend(0.0f32.to_be_bytes());
        payload.extend(0.0f32.to_be_bytes());
        game.on_sound_packet(1, PacketType::RangedWeaponSound, &payload);
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox[0].target, Target::Player(2));
        assert_eq!(game.outbox[0].kind, PacketType::RangedWeaponSound);
        assert_eq!(game.outbox[0].payload, payload);
    }

    #[test]
    fn structure_pulses_survive_same_tick_and_each_reaches_the_listener_once() {
        use nec_game::{inventory::Inventory, loot::LootTables};
        let mut game = Game::new(Inventory::new(
            Box::new(nec_game::fixtures::FakeMap),
            Box::new(nec_persist::MemoryStore::new()),
            nec_game::fixtures::catalog(),
            LootTables::default(),
            1,
        ));
        game.positions.insert(1, (10.0, 10.0, 0.0));
        let at = (12, 10, 0);
        let now = game.now_ms();
        let pulses = |g: &Game| g.outbox.iter()
            .filter(|m| m.kind == PacketType::WorldSoundPacket && m.target == Target::Player(1))
            .map(|m| m.payload.clone()).collect::<Vec<_>>();
        game.emit_structure_impact_noise(1, at);
        game.tick_sounds(now);
        let first = pulses(&game);
        assert_eq!(first.len(), 1);
        game.outbox.clear();
        game.emit_structure_impact_noise(1, at);
        game.emit_structure_impact_noise(1, at);
        game.tick_sounds(now + 150);
        assert_eq!(pulses(&game), vec![first[0].clone(), first[0].clone()]);
        game.outbox.clear();
        game.tick_sounds(now + 300);
        assert!(pulses(&game).is_empty());
    }

    #[test]
    fn character_sound_stop_preserves_cue_after_non_loop_start_and_range_exit() {
        use nec_game::{inventory::Inventory, loot::LootTables};
        let mut game = Game::new(Inventory::new(
            Box::new(nec_game::fixtures::FakeMap),
            Box::new(nec_persist::MemoryStore::new()),
            nec_game::fixtures::catalog(),
            LootTables::default(),
            1,
        ));
        game.positions.insert(4, (10.5, 10.5, 0.0));
        game.positions.insert(5, (11.5, 10.5, 0.0));
        game.sounds.clips.insert(
            "WashYourself".into(),
            Clip { radius: 10.0, looping: false },
        );
        let mut start = vec![2, 0, 4];
        put_utf(&mut start, "WashYourself");
        start.push(0);
        game.on_sound_packet(4, PacketType::PlaySound, &start);
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox[0].target, Target::Player(5));
        assert!(game.sounds.loops.is_empty());
        game.outbox.clear();
        game.positions.insert(5, (200.5, 10.5, 0.0));
        let mut stop = vec![1, 2, 0, 4];
        put_utf(&mut stop, "WashYourself");
        game.on_sound_packet(5, PacketType::StopSound, &stop);
        assert!(game.outbox.is_empty());
        for trigger in [1, 0] {
            stop[0] = trigger;
            game.on_sound_packet(4, PacketType::StopSound, &stop);
            assert_eq!(game.outbox.len(), 1);
            assert_eq!(game.outbox[0].target, Target::OthersOfPlayer(4));
            assert_eq!(game.outbox[0].kind, PacketType::StopSound);
            assert_eq!(game.outbox[0].payload, stop);
            game.outbox.clear();
        }
        game.positions.insert(5, (11.5, 10.5, 0.0));
        game.tick_sounds(3_000);
        assert!(game.outbox.is_empty());
    }

    #[test]
    fn audible_loops_stop_when_listener_leaves_and_noise_never_replays_after_expiry() {
        use nec_game::{inventory::Inventory, loot::LootTables};
        use nec_persist::MemoryStore;
        let mut game = Game::new(Inventory::new(
            Box::new(nec_game::fixtures::FakeMap),
            Box::new(MemoryStore::new()),
            nec_game::fixtures::catalog(),
            LootTables::default(),
            1,
        ));
        game.positions.insert(1, (10.0, 10.0, 0.0));
        game.positions.insert(2, (13.0, 13.0, 0.0));
        game.sounds.clips.insert(
            "loop".into(),
            Clip {
                radius: 10.0,
                looping: true,
            },
        );
        let mut payload = vec![2, 0, 1];
        put_utf(&mut payload, "loop");
        payload.push(1);
        game.on_sound_packet(1, PacketType::PlaySound, &payload);
        assert_eq!(game.outbox[0].target, Target::Player(2));
        game.outbox.clear();
        game.positions.insert(2, (400.0, 400.0, 0.0));
        game.tick_sounds(200);
        assert_eq!(game.outbox[0].kind, PacketType::StopSound);
        game.outbox.clear();
        game.inject_world_noise((10, 10, 0), 14, 14, 1, 1, true, false);
        game.tick_sounds(500);
        assert_eq!(
            game.outbox
                .iter()
                .filter(|packet| packet.kind == PacketType::WorldSoundPacket)
                .count(),
            1
        );
        game.outbox.clear();
        game.positions.insert(2, (13.0, 13.0, 0.0));
        game.tick_sounds(3_000);
        assert!(!game
            .outbox
            .iter()
            .any(|packet| packet.kind == PacketType::WorldSoundPacket));
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox[0].payload, payload);
        game.outbox.clear();
        game.leave_sounds(1);
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox[0].kind, PacketType::StopSound);
        assert_eq!(game.outbox[0].target, Target::Player(2));
        game.outbox.clear();
        game.tick_sounds(3_500);
        assert!(game.outbox.is_empty());
    }
}


#[derive(serde::Serialize, serde::Deserialize)]
struct SavedProjectileNoise {
    #[serde(default)]
    repeating: bool,
    at: At,
    radius: i32,
    created: u64,
    expires: u64,
}
fn projectile_noise_wall() -> Result<u64, &'static str> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| "noise clock unavailable")?
        .as_millis()
        .try_into()
        .map_err(|_| "noise clock overflow")
}
impl Game {
    pub(super) fn projectile_noise_write(
        &self,
        event: &str,
        at: At,
        radius: i32,
    ) -> Result<Option<nec_persist::StoreWrite>, &'static str> {
        self.projectile_noise_write_at(event, at, radius, projectile_noise_wall()?)
    }
    fn projectile_noise_write_at(
        &self,
        event: &str,
        at: At,
        radius: i32,
        now: u64,
    ) -> Result<Option<nec_persist::StoreWrite>, &'static str> {
        self.projectile_noise_write_record(
            format!("projectile-noise:{event}"),
            at,
            radius,
            now,
            false,
        )
    }
    pub(super) fn projectile_noise_pulse_write(
        &self,
        event: &str,
        pulse: u64,
        at: At,
        radius: i32,
    ) -> Result<Option<nec_persist::StoreWrite>, &'static str> {
        self.projectile_noise_write_record(
            format!("projectile-noise:{event}:pulse:{pulse:x}"),
            at,
            radius,
            projectile_noise_wall()?,
            true,
        )
    }
    fn projectile_noise_write_record(
        &self,
        identity: String,
        at: At,
        radius: i32,
        now: u64,
        repeating: bool,
    ) -> Result<Option<nec_persist::StoreWrite>, &'static str> {
        if radius <= 0 {
            return Ok(None);
        }
        let key = nec_persist::Key::Meta(identity);
        if self.inventory.store().get(&key).is_some() {
            return Ok(None);
        }
        let saved = SavedProjectileNoise {
            repeating,
            at,
            radius,
            created: now,
            expires: now.saturating_add(1300),
        };
        Ok(Some(nec_persist::StoreWrite::put(
            key,
            serde_json::to_vec(&saved).map_err(|_| "invalid projectile noise")?,
        )))
    }
    pub(super) fn tick_projectile_noises(&mut self, now: u64) {
        if now < self.sounds.next_projectile_noise_restore {
            return;
        }
        self.sounds.next_projectile_noise_restore = now.saturating_add(100);
        self.restore_projectile_noises();
    }
    pub(super) fn restore_projectile_noises(&mut self) {
        if let Err(error) =
            projectile_noise_wall().and_then(|wall| self.restore_projectile_noises_at(wall))
        {
            eprintln!("projectile noise recovery pending: {error}");
        }
    }
    fn restore_projectile_noises_at(&mut self, wall: u64) -> Result<(), &'static str> {
        let entries = self
            .inventory
            .store()
            .meta_entries("projectile-noise:")
            .map_err(|_| "cannot load projectile noises")?;
        let mut records = Vec::new();
        for (key, bytes) in entries {
            let saved: SavedProjectileNoise =
                serde_json::from_slice(&bytes).map_err(|_| "invalid projectile noise")?;
            if saved.radius <= 0
                || saved.expires < saved.created
                || saved.expires - saved.created > 1300
            {
                return Err("invalid projectile noise");
            }
            records.push((key, saved));
        }
        let expired: Vec<_> = records
            .iter()
            .filter(|(_, n)| wall >= n.expires || wall < n.created)
            .map(|(key, _)| nec_persist::StoreWrite::delete(nec_persist::Key::Meta(key.clone())))
            .collect();
        if !expired.is_empty() {
            self.inventory
                .store_mut()
                .commit(&expired)
                .map_err(|_| "projectile noise expiry save failed")?;
        }
        let live: HashSet<_> = records
            .iter()
            .filter(|(_, n)| wall < n.expires && wall >= n.created)
            .map(|(key, _)| key.clone())
            .collect();
        self.sounds
            .restored_projectile_noise
            .retain(|key| live.contains(key));
        for (key, saved) in records {
            if !live.contains(&key) || self.sounds.restored_projectile_noise.contains(&key) {
                continue;
            }
            // IsoTrap stresses humans only on repeating pulses. Both paths
            // attract zombies and leave stressAnimals clear.
            let mut payload = world_noise_packet(
                saved.at, saved.radius, 1, -1, 0, saved.repeating, saved.repeating,
            );
            payload[31] = 0;
            self.queue_world_noise_for(saved.at, saved.radius, payload, None, saved.expires - wall);
            self.sounds.restored_projectile_noise.insert(key);
        }
        Ok(())
    }
}

#[cfg(test)]
mod projectile_noise_tests {
    use super::*;
    #[test]
    fn saved_noise_recovers_only_remaining_lifetime_without_refreshing_retries() {
        let mut game = super::super::tests::game();
        let write = game
            .projectile_noise_write_at("42:0", (10, 10, 0), 50, 1000)
            .unwrap()
            .unwrap();
        game.inventory.store_mut().commit(&[write]).unwrap();
        // Simulate a stop after the commit but before the runtime insertion.
        assert!(game.sounds.noise.is_empty());
        let mut game = Game::new(game.inventory);
        let before = game.now_ms();
        game.restore_projectile_noises_at(1250).unwrap();
        assert_eq!(game.sounds.noise.len(), 1);
        let expires = game.sounds.noise[0].expires_at;
        assert!(expires >= before + 1050 && expires <= game.now_ms() + 1050);
        game.restore_projectile_noises_at(1300).unwrap();
        assert_eq!(game.sounds.noise.len(), 1);
        assert_eq!(game.sounds.noise[0].expires_at, expires);
        let mut game = Game::new(game.inventory);
        let before = game.now_ms();
        game.restore_projectile_noises_at(2000).unwrap();
        assert_eq!(game.sounds.noise.len(), 1);
        assert!(game.sounds.noise[0].expires_at >= before + 300);
        assert!(game.sounds.noise[0].expires_at <= game.now_ms() + 300);
        game.restore_projectile_noises_at(2300).unwrap();
        assert!(game
            .inventory
            .store()
            .meta_entries("projectile-noise:")
            .unwrap()
            .is_empty());
        assert!(game.sounds.restored_projectile_noise.is_empty());
    }
    #[test]
    fn saved_noise_preserves_repeating_and_reads_legacy_oneshot_records() {
        for repeating in [false, true] {
            let mut game = super::super::tests::game();
            let saved = SavedProjectileNoise {
                repeating,
                at: (10, 10, 0),
                radius: 50,
                created: 1000,
                expires: 2300,
            };
            let mut value = serde_json::to_value(saved).unwrap();
            if !repeating {
                value.as_object_mut().unwrap().remove("repeating");
            }
            game.inventory
                .store_mut()
                .commit(&[nec_persist::StoreWrite::put(
                    nec_persist::Key::Meta("projectile-noise:42:0:pulse:1".into()),
                    serde_json::to_vec(&value).unwrap(),
                )])
                .unwrap();
            let mut game = Game::new(game.inventory);
            game.restore_projectile_noises_at(1250).unwrap();
            assert_eq!(game.sounds.noise.len(), 1);
            let payload = &game.sounds.noise[0].payload;
            assert_eq!(&payload[12..16], &50_i32.to_be_bytes());
            assert_eq!(&payload[16..20], &1_i32.to_be_bytes());
            assert_eq!(payload[20], u8::from(repeating));
            assert_eq!(&payload[29..], &[0, u8::from(repeating), 0, 1, 255, 255, 0]);
        }
    }

    #[test]
    fn expired_or_clock_rewound_noise_does_not_replay_on_reopen() {
        for wall in [999, 2300] {
            let mut game = super::super::tests::game();
            let write = game
                .projectile_noise_write_at("42:0", (10, 10, 0), 50, 1000)
                .unwrap()
                .unwrap();
            game.inventory.store_mut().commit(&[write]).unwrap();
            let mut game = Game::new(game.inventory);
            game.restore_projectile_noises_at(wall).unwrap();
            assert!(game.sounds.noise.is_empty());
            assert!(game
                .inventory
                .store()
                .meta_entries("projectile-noise:")
                .unwrap()
                .is_empty());
        }
    }
}
