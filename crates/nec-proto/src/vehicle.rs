//! Build 42.22.2 vehicle full state, delta framing and owner physics.
use crate::writer::{put_f32, put_f64, put_i16, put_i32, put_i64, put_utf};
use crate::{DecodeError, Reader};

pub const FULL: i16 = 0x0001;
pub const POSITION: i16 = 0x0002;
pub const ENGINE: i16 = 0x0004;
pub const LIGHTS: i16 = 0x0008;
pub const PART_DATA: i16 = 0x0010;
pub const PART_USED_DELTA: i16 = 0x0020;
pub const PART_MODELS: i16 = 0x0040;
pub const PART_ITEM: i16 = 0x0080;
pub const PART_WINDOW: i16 = 0x0100;
pub const PART_DOOR: i16 = 0x0200;
pub const SOUNDS: i16 = 0x0400;
pub const PART_CONDITION: i16 = 0x0800;
pub const PROPERTIES: i16 = 0x1000;
pub const AUTHORIZATION: i16 = 0x2000;
pub const PASSENGERS: i16 = 0x4000;

pub fn request(bytes: &[u8]) -> Result<Vec<(i16, i16)>, DecodeError> {
    let mut reader = Reader::new(bytes);
    let count = reader.i16()?;
    if count < 0 || usize::try_from(count).unwrap() != reader.remaining() / 4 {
        return Err(DecodeError::BadItem("vehicle request count"));
    }
    let mut requests = Vec::with_capacity(count as usize);
    for _ in 0..count {
        requests.push((reader.i16()?, reader.i16()?));
    }
    reader.finish()?;
    Ok(requests)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Physics {
    pub id: i16,
    pub time: i64,
    pub force: f32,
    pub position: [f32; 3],
    pub quaternion: [f32; 4],
    pub velocity: [f32; 3],
    pub engine_speed: f32,
    pub throttle: f32,
    pub transmission: u8,
    pub wheels: Vec<[f32; 4]>,
    pub speed_kmh: f32,
}

fn floats<const N: usize>(reader: &mut Reader<'_>) -> Result<[f32; N], DecodeError> {
    let mut values = [0.0; N];
    for value in &mut values {
        *value = reader.f32()?;
        if !value.is_finite() {
            return Err(DecodeError::BadItem("nonfinite vehicle physics"));
        }
    }
    Ok(values)
}

fn put_floats(out: &mut Vec<u8>, values: &[f32]) {
    for value in values {
        put_f32(out, *value);
    }
}

impl Physics {
    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(bytes);
        let id = reader.i16()?;
        let time = reader.i64()?;
        let [force] = floats(&mut reader)?;
        let position = floats(&mut reader)?;
        let quaternion = floats(&mut reader)?;
        let velocity = floats(&mut reader)?;
        let [engine_speed, throttle] = floats(&mut reader)?;
        let transmission = reader.u8()?;
        let count = reader.i16()?;
        if !(0..=8).contains(&count) {
            return Err(DecodeError::BadItem("vehicle wheel count"));
        }
        let wheels = (0..count)
            .map(|_| floats(&mut reader))
            .collect::<Result<Vec<_>, _>>()?;
        let [speed_kmh] = floats(&mut reader)?;
        reader.finish()?;
        Ok(Self {
            id,
            time,
            force,
            position,
            quaternion,
            velocity,
            engine_speed,
            throttle,
            transmission,
            wheels,
            speed_kmh,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_i16(&mut out, self.id);
        put_i64(&mut out, self.time);
        put_f32(&mut out, self.force);
        put_floats(&mut out, &self.position);
        put_floats(&mut out, &self.quaternion);
        put_floats(&mut out, &self.velocity);
        put_floats(&mut out, &[self.engine_speed, self.throttle]);
        out.push(self.transmission);
        self.write_wheels(&mut out);
        put_f32(&mut out, self.speed_kmh);
        out
    }

    fn write_wheels(&self, out: &mut Vec<u8>) {
        put_i16(out, self.wheels.len() as i16);
        for wheel in &self.wheels {
            put_floats(out, wheel);
        }
    }

    pub fn interpolation(&self, out: &mut Vec<u8>) {
        put_i16(out, (58 + self.wheels.len() * 16) as i16);
        put_i64(out, self.time);
        put_floats(out, &self.position);
        put_floats(out, &self.quaternion);
        put_floats(out, &self.velocity);
        put_floats(out, &[self.engine_speed, self.throttle]);
        self.write_wheels(out);
        out.push(0xff);
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Door {
    pub open: bool,
    pub locked: bool,
    pub broken_lock: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Window {
    pub condition: u8,
    pub open: bool,
}

pub struct Part<'a> {
    pub name: &'a str,
    pub condition: i32,
    pub installer_skill: u8,
    pub door: Option<Door>,
    pub window: Option<Window>,
    /// ItemRecord body (without the saveWithSize length).
    pub item: Option<&'a [u8]>,
    /// Complete ItemContainer.save body.
    pub container: Option<&'a [u8]>,
    pub mod_data: Option<&'a [u8]>,
}

impl Part<'_> {
    fn save(&self, out: &mut Vec<u8>) {
        put_utf(out, self.name);
        out.push(1);
        put_f32(out, 0.0);
        sized_item(out, self.item);
        out.push(u8::from(self.container.is_some()));
        if let Some(container) = self.container {
            out.extend_from_slice(container);
        }
        out.push(self.mod_data.is_some().into());
        if let Some(data) = self.mod_data {
            out.extend_from_slice(data);
        }
        out.extend_from_slice(&[0, 0]); // device, light
        out.push(u8::from(self.door.is_some()));
        if let Some(door) = self.door {
            write_door(out, door);
        }
        out.push(u8::from(self.window.is_some()));
        if let Some(window) = self.window {
            write_window(out, window);
        }
        put_i32(out, self.condition);
        put_f32(out, 0.0);
        put_i32(out, i32::from(self.installer_skill));
        put_floats(out, &[0.0, 0.0]);
        out.push(0); // entity component save
    }
}

pub fn sized_item(out: &mut Vec<u8>, item: Option<&[u8]>) {
    out.push(u8::from(item.is_some()));
    if let Some(item) = item {
        put_i32(out, item.len() as i32);
        out.extend_from_slice(item);
    }
}

pub fn write_door(out: &mut Vec<u8>, door: Door) {
    out.extend_from_slice(&[
        door.open.into(),
        door.locked.into(),
        door.broken_lock.into(),
    ]);
}

pub fn write_window(out: &mut Vec<u8>, window: Window) {
    out.extend_from_slice(&[window.condition, window.open.into()]);
}

pub struct Tow<'a> {
    pub durable_id: i32,
    pub from_attachment: &'a str,
    pub to_attachment: &'a str,
    pub z_offset: f32,
}

pub struct Full<'a> {
    pub physics: &'a Physics,
    pub script: &'a str,
    pub room_position: [f32; 3],
    pub skin: i32,
    pub engine_running: bool,
    pub durability: [i32; 4],
    pub loudness: i32,
    pub quality: i32,
    pub key_id: i32,
    pub key_spawned: bool,
    pub headlights: bool,
    pub horn: bool,
    pub reversing: bool,
    pub lightbar: u8,
    pub siren: u8,
    pub siren_started: f64,
    pub color: [f32; 4],
    pub engine_power: i32,
    pub mechanical_id: i32,
    pub alarmed: bool,
    pub alarm_started: f64,
    pub alarm_sound: &'a str,
    pub blood: [u8; 4],
    pub ignition_key: Option<&'a [u8]>,
    pub door_key: Option<&'a [u8]>,
    pub hotwired: bool,
    pub hotwired_broken: bool,
    pub towing: Option<Tow<'a>>,
    pub towed_by: Option<i32>,
    pub parts: &'a [Part<'a>],
    pub auth: (i32, i16),
    pub passengers: &'a [i16],
    pub previously_entered: bool,
    pub previously_moved: bool,
}

fn position_header(out: &mut Vec<u8>, id: i16, position: [f32; 3]) {
    put_i16(out, id);
    put_floats(out, &position);
}

pub fn authorization(out: &mut Vec<u8>, auth: (i32, i16)) {
    put_i32(out, auth.0);
    put_i16(out, auth.1);
}

pub fn passengers(out: &mut Vec<u8>, seats: &[i16]) {
    for seat in seats {
        put_i16(out, *seat);
    }
}

pub const BLOOD_AREAS: [&str; 4] = ["Front", "Rear", "Left", "Right"];

impl Full<'_> {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        position_header(&mut out, self.physics.id, self.physics.position);
        out.extend_from_slice(&[1, 33]); // IsoMovingObject serialization flag and Vehicle class ID
        put_floats(&mut out, &[0.0, 0.0]);
        put_floats(&mut out, &self.room_position);
        put_i32(&mut out, 0); // IsoDirections.N
        out.push(0); // no IsoMovingObject mod data
        put_f32(&mut out, self.physics.position[2]);
        put_floats(&mut out, &self.physics.quaternion);
        put_utf(&mut out, self.script);
        put_i32(&mut out, self.skin);
        out.push(self.engine_running.into());
        for value in self.durability {
            put_i32(&mut out, value);
        }
        put_i32(&mut out, self.loudness);
        put_i32(&mut out, self.quality);
        put_i32(&mut out, self.key_id);
        out.extend_from_slice(&[
            self.key_spawned.into(),
            self.headlights.into(),
            1,
            self.horn.into(),
            self.reversing.into(),
            self.lightbar,
            self.siren,
        ]);
        put_i16(&mut out, self.parts.len() as i16);
        for part in self.parts {
            part.save(&mut out);
        }
        out.extend_from_slice(&[
            self.door_key.is_some().into(),
            self.hotwired.into(),
            self.hotwired_broken.into(),
            self.ignition_key.is_some().into(),
        ]);
        put_floats(&mut out, &self.color);
        put_i32(&mut out, self.engine_power);
        put_i16(&mut out, self.physics.id);
        put_i32(&mut out, self.mechanical_id);
        out.push(self.alarmed.into());
        put_f64(&mut out, self.alarm_started);
        put_utf(&mut out, self.alarm_sound);
        put_f64(&mut out, self.siren_started);
        sized_item(&mut out, self.ignition_key.or(self.door_key));
        out.push(self.blood.iter().filter(|&&amount| amount > 0).count() as u8);
        for (area, amount) in BLOOD_AREAS.into_iter().zip(self.blood) {
            if amount > 0 {
                put_utf(&mut out, area);
                out.push(amount);
            }
        }
        out.push(self.towing.is_some().into());
        if let Some(tow) = &self.towing {
            put_i32(&mut out, tow.durable_id);
            put_utf(&mut out, tow.from_attachment);
            put_utf(&mut out, tow.to_attachment);
            put_f32(&mut out, tow.z_offset);
        }
        put_i32(&mut out, self.towed_by.unwrap_or(-1));
        put_f32(&mut out, 0.0);
        out.extend_from_slice(&[
            self.previously_entered.into(),
            self.previously_moved.into(),
            1,
        ]);
        put_i32(&mut out, 1); // no trailer animals, only the presence flag
        out.push(0);
        authorization(&mut out, self.auth);
        self.physics.interpolation(&mut out);
        passengers(&mut out, self.passengers);
        out
    }
}

pub fn delta(id: i16, position: [f32; 3], mask: i16, sections: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    position_header(&mut out, id, position);
    put_i16(&mut out, mask);
    put_i16(&mut out, sections.len() as i16);
    out.extend_from_slice(sections);
    out.push(0xff);
    out
}

pub fn part_used_delta(id: i16, position: [f32; 3], part: u8, charge: f32) -> Vec<u8> {
    let mut section = vec![1, 0, 5, part];
    put_f32(&mut section, charge);
    section.push(0xff);
    delta(id, position, PART_USED_DELTA, &section)
}

pub fn seat_change(id: i16, player: i16, from: i32, to: Option<i32>) -> Vec<u8> {
    let mut out = Vec::new();
    put_i16(&mut out, id);
    put_i16(&mut out, player);
    put_i32(&mut out, from);
    if let Some(to) = to {
        put_i32(&mut out, to);
    }
    out
}

pub fn towing_attach(from: i16, to: i16, first: &str, second: &str) -> Vec<u8> {
    let mut out = Vec::new();
    put_i16(&mut out, from);
    put_i16(&mut out, to);
    put_utf(&mut out, first);
    put_utf(&mut out, second);
    out
}

pub fn towing_state(pairs: impl ExactSizeIterator<Item = (i16, i16)>) -> Vec<u8> {
    let mut out = Vec::new();
    put_i32(&mut out, pairs.len() as i32);
    for (from, to) in pairs {
        put_i16(&mut out, from);
        put_i16(&mut out, to);
    }
    out
}

#[derive(Clone, Copy)]
pub struct Impact {
    pub driver: i16,
    pub vehicle: i16,
    pub victim: i16,
    pose: ImpactPose,
}

#[derive(Clone, Copy)]
struct ImpactPose {
    impulse: [f32; 3],
    character_flags: i16,
    zombie_flags: i16,
    reaction: &'static str,
    damage_flags: [u8; 3],
    fall: (f32, f32, f32, f32),
}

pub fn impact(kind: crate::PacketType, bytes: &[u8]) -> Result<Impact, DecodeError> {
    use crate::PacketType;
    let mut r = Reader::new(bytes);
    let driver = crate::lifecycle::read_hit_player(&mut r)?.0;
    let vehicle = r.i16()?;
    let mut zombie_flags = 0;
    let (victim, character_flags, reaction) = match kind {
        PacketType::VehicleHitAnimal => (r.i16()?, 0, ""),
        PacketType::VehicleHitPlayer => {
            let (id, _, _, flags, reaction) = crate::lifecycle::read_hit_player_reaction(&mut r)?;
            let reaction = match reaction.as_str() {
                "HitReaction" => "HitReaction",
                "Floor" if flags & 0x20 != 0 => "Floor",
                _ => "",
            };
            (id, flags, reaction)
        }
        PacketType::VehicleHitZombie => {
            let (id, reaction, _, flags) = crate::lifecycle::read_hit_character(&mut r, 2)?;
            // Zombie.set: stagger back, become crawler, already crawling.
            zombie_flags = r.i16()? & 0x0d;
            r.utf()?;
            r.utf()?;
            let floor = reaction == "Floor" && flags & 0x20 != 0;
            (id, flags, if floor { "Floor" } else { "" })
        }
        _ => return Err(DecodeError::BadItem("unknown vehicle hit")),
    };
    let impulse = floats::<3>(&mut r)?;
    r.take(5)?; // Hit head, legs, ignoreDamage, miss, removeKnife.
    floats::<1>(&mut r)?;
    let damage_flags = [r.u8()?, r.u8()?, r.u8()?];
    let fall = if kind == PacketType::VehicleHitAnimal {
        (0.0, 0.0, 0.0, 0.0)
    } else {
        let [x, y, z, direction] = floats::<4>(&mut r)?;
        (x, y, z, direction)
    };
    let pose = ImpactPose {
        impulse,
        // Health and lethal state are controlled by the server.
        character_flags: character_flags & 0x3c,
        zombie_flags,
        reaction,
        damage_flags: damage_flags.map(|flag| u8::from(flag != 0)),
        fall,
    };
    r.finish()?;
    Ok(Impact {
        driver,
        vehicle,
        victim,
        pose,
    })
}

impl Impact {
    /// Only a server-confirmed death may restore Character.isDead
    /// after decoding stripped the driver's health flags.
    pub fn confirm_zombie_death(&mut self) {
        self.pose.character_flags |= 1;
    }

    /// BaseVehicle caps impact velocity at 15 m/s. Preserve the client
    /// direction (including magnitude) only for the cosmetic reaction.
    pub fn reaction_impulse(self, fallback: (f32, f32), force: f32) -> ((f32, f32), f32) {
        let [power, x, y] = self.pose.impulse;
        if (0.0..=2.251).contains(&power) && (0.001..=3.001).contains(&x.hypot(y)) {
            return ((x, y), power);
        }
        (fallback, force)
    }

    pub fn target_on_floor(self) -> bool {
        self.pose.character_flags & 0x20 != 0
    }

    pub fn visual(
        self,
        kind: crate::PacketType,
        at: [f32; 3],
        direction: (f32, f32),
        force: f32,
    ) -> Vec<u8> {
        use crate::PacketType;
        let pose = self.pose;
        let mut out = Vec::new();
        crate::lifecycle::write_vehicle_player(&mut out, self.driver, 0, "");
        put_i16(&mut out, self.vehicle);
        match kind {
            PacketType::VehicleHitAnimal => put_i16(&mut out, self.victim),
            PacketType::VehicleHitPlayer => {
                crate::lifecycle::write_vehicle_player(
                    &mut out,
                    self.victim,
                    pose.character_flags,
                    pose.reaction,
                );
            }
            PacketType::VehicleHitZombie => {
                put_i16(&mut out, self.victim);
                out.push(2);
                put_i16(&mut out, pose.character_flags);
                put_utf(&mut out, pose.reaction);
                put_utf(&mut out, "");
                put_utf(&mut out, "");
                put_i16(&mut out, pose.zombie_flags);
                put_utf(&mut out, "");
                put_utf(&mut out, "");
            }
            _ => return Vec::new(),
        }
        for value in [force, direction.0, direction.1] {
            put_f32(&mut out, value);
        }
        out.extend([0; 5]); // Hit.set(force, x, y) clears all five fields.
        put_f32(&mut out, 0.0);
        out.extend(pose.damage_flags);
        if kind == PacketType::VehicleHitAnimal {
            return out; // AnimalID has no trailing Fall.
        }
        let (x, y, z, angle) = pose.fall;
        if x != 0.0
            && y != 0.0
            && z == at[2].floor()
            && (x - at[0]).hypot(y - at[1]) <= 3.5
        {
            put_f32(&mut out, x);
            put_f32(&mut out, y);
            put_f32(&mut out, z);
            put_f32(&mut out, angle);
        } else {
            out.extend([0; 16]);
        }
        out
    }
}

/// SharedVehicleState uses the full layout for packet 84. Packet 86 has
/// the same field order after a BitHeader and may omit selected fields.
pub struct Sound<'a> {
    pub id: i16,
    pub script: &'a str,
    pub position: [f32; 3],
    pub engine_state: u8,
    pub flags: i16,
    pub siren: u8,
    pub speed: f32,
    pub engine_speed: f32,
    pub transmission: u8,
    pub condition: u8,
    pub quality: u8,
    pub alarm_sound: &'a str,
    pub wheel_skid: u8,
    pub steering: i8,
    pub road_material: u8,
}

impl Sound<'_> {
    pub fn encode_full(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_i16(&mut out, self.id);
        put_utf(&mut out, self.script);
        self.write_fields(&mut out);
        out
    }

    pub fn encode_update(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_i16(&mut out, self.id);
        put_i16(&mut out, 0x1ffe); // All mutable fields; the script belongs to the full state.
        self.write_fields(&mut out);
        out
    }

    fn write_fields(&self, out: &mut Vec<u8>) {
        put_floats(out, &self.position);
        out.push(self.engine_state);
        put_i16(out, self.flags);
        let engine_speed = (self.engine_speed.clamp(0.0, 15_000.0) / 100.0).floor() * 100.0;
        put_i16(out, engine_speed as i16);
        out.extend([
            self.speed.clamp(-127.0, 127.0) as i8 as u8,
            self.transmission,
            self.condition,
            self.quality,
        ]);
        put_utf(out, self.alarm_sound);
        out.extend([
            self.siren,
            self.wheel_skid,
            self.steering as u8,
            self.road_material,
        ]);
    }
}

pub fn lights(out: &mut Vec<u8>, headlights: bool, stoplights: bool, bulbs: &[bool]) {
    out.extend([headlights.into(), stoplights.into(), bulbs.len() as u8]);
    out.extend(bulbs.iter().copied().map(u8::from));
}

/// GameServer.sendBloodSplatter for an unarmed driver. The stock player
/// death path supplies BareHands, a half-tile height and one wall splat.
pub fn player_death_splatter([x, y, z]: [f32; 3], direction: (f32, f32), radial: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(34);
    put_utf(&mut out, "BareHands");
    put_floats(&mut out, &[x, y, z + 0.5, direction.0, direction.1]);
    out.extend([0, radial as u8, 1]);
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn stock_fatal_player_splatter() {
        let bytes = super::player_death_splatter(
            [10642.247, 9509.773, 0.0],
            (f32::from_bits(0x3e531600), f32::from_bits(0x403f8bd5)), false,
        );
        // Stock finalhit frame 691.
        assert_eq!(bytes, b"\x00\x09BareHands\x46\x26\x48\xfd\x46\x14\x97\x18\x3f\0\0\0\x3e\x53\x16\x00\x40\x3f\x8b\xd5\0\0\x01");
    }

    #[test]
    fn animal_impact_matches_stock_observer_without_a_fall_field() {
        // 42.22 sow-motion frames 355 and 356 with the 42.23 miss field.
        let hex = concat!(
            "0004010000000000000000000000000000000000003f80000009000000000000",
            "00000000000000000000ff6a6d3f4ba7c73e497f6a3f8569dd00000000000000",
            "0000010000",
        );
        let bytes: Vec<_> = (0..hex.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
            .collect();
        let kind = crate::PacketType::VehicleHitAnimal;
        let hit = super::impact(kind, &bytes).unwrap();
        let (direction, force) = hit.reaction_impulse((0.0, 1.0), 0.5);
        assert_eq!(hit.visual(kind, [0.0; 3], direction, force), bytes);
    }

    #[test]
    fn player_impact_reuses_native_reaction_without_forcing_a_stagger_or_fall() {
        let hex = concat!(
            "0000010000000000000000000000000000000000003f80000009000000000000",
            "00000000000000000000fe0004010000000b4869745265616374696f6e000000",
            "00000000000000000000003f800000090000000000000000000000000000003e",
            "bd61b23c6c56553efc669a000000000000000000000000000000000000000000",
            "00000000000000",
        );
        let bytes: Vec<_> = (0..hex.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
            .collect();
        let kind = crate::PacketType::VehicleHitPlayer;
        let hit = super::impact(kind, &bytes).unwrap();
        let fallback = ((0.0, 1.0), 0.5);
        let (direction, force) = hit.reaction_impulse(fallback.0, fallback.1);
        let visual = hit.visual(kind, [10784.15, 9449.16, 0.0], direction, force);
        let start = bytes.len() - 40;
        assert_eq!(visual, bytes);
        for offset in [0, 4, 8] {
            let mut invalid = bytes.clone();
            invalid[start + offset..start + offset + 4].copy_from_slice(&4.0_f32.to_be_bytes());
            let hit = super::impact(kind, &invalid).unwrap();
            assert_eq!(hit.reaction_impulse(fallback.0, fallback.1), fallback);
        }
        assert_eq!(&visual[48..61], b"\x00\x0bHitReaction");
        assert_eq!(&visual[visual.len() - 19..], &[0; 19]);
    }

    #[test]
    fn stock_vehicle_contacts_preserve_zombie_reactions_and_impulses() {
        let kind = crate::PacketType::VehicleHitZombie;
        // Standing, becoming a crawler, and an existing crawler.
        for hex in [
            concat!(
                "0000010000000000000000000000000000000000003f80000009000000000000",
                "00000000000000000000ff42560200040000000000000001000000003f4e7158",
                "3e37fbf73f87b180000000000000000000010100000000000000000000000000",
                "00000000",
            ),
            concat!(
                "0000010000000000000000000000000000000000003f80000009000000000000",
                "00000000000000000000ff425602003c0005466c6f6f72000000000005000000",
                "003ef6efa83de0c3123f22357f00000000000000000001010100000000000000",
                "000000000000000000",
            ),
            concat!(
                "0000010000000000000000000000000000000000003f80000009000000000000",
                "00000000000000000000ff425702002c0005466c6f6f72000000000008000000",
                "003f4e76173e910a3a3f84c76200000000000000000001000000000000000000",
                "000000000000000000",
            ),
        ] {
            let bytes: Vec<_> = (0..hex.len()).step_by(2)
                .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
                .collect();
            let hit = impact(kind, &bytes).unwrap();
            let (dir, force) = hit.reaction_impulse((0.0, 1.0), 0.5);
            assert_eq!(hit.visual(kind, [10642.45, 9476.5, 0.0], dir, force), bytes);
        }
    }

    #[test]
    fn zombie_impact_reuses_native_pose_without_inventing_a_fall_destination() {
        let hex = concat!(
            "0004010000000000000000000000000000000000003f80000009000000000000",
            "00000000000000000000ff157f0200040000000000000001000000003ecbf4d5",
            "3cf3c07d3f07c1e4000000000000000000010100000000000000000000000000",
            "00000000",
        );
        let mut bytes: Vec<_> = (0..hex.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
            .collect();
        let kind = crate::PacketType::VehicleHitZombie;
        let relay = |bytes: &[u8]| {
            super::impact(kind, bytes)
                .unwrap()
                .visual(kind, [10784.5, 9449.5, 0.0], (0.0, 1.0), 0.5)
        };
        let native = relay(&bytes);
        assert_eq!(&native[46..48], &[0, 4]);
        assert_eq!(&native[81..], &bytes[81..]);

        bytes[46..48].copy_from_slice(&0x0005_i16.to_be_bytes());
        bytes[82] = 0;
        bytes[84..88].copy_from_slice(&1.0_f32.to_be_bytes());
        bytes[88..92].copy_from_slice(&9449.5_f32.to_be_bytes());
        let remote_destination = relay(&bytes);
        assert_eq!(&remote_destination[46..48], &[0, 4]);
        assert_eq!(&remote_destination[81..84], &[1, 0, 0]);
        assert_eq!(&remote_destination[84..], &[0; 16]);

        bytes[84..88].copy_from_slice(&10784.5_f32.to_be_bytes());
        assert_eq!(&relay(&bytes)[84..], &bytes[84..]);

        // VehicleDamage.write followed by Fall.write in the dedicated 42.23 JAR.
        let tail = [
            0x3f, 0, 0, 0, 0x3f, 0x80, 0, 0, 0, 0, 0, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1,
            0x46, 0x28, 0x82, 0, 0x46, 0x13, 0xa6, 0, 0xbf, 0x80, 0, 0, 0x3f, 0, 0, 0,
        ];
        bytes[60..].copy_from_slice(&tail);
        let hit = super::impact(kind, &bytes).unwrap();
        let visual = hit.visual(kind, [10784.5, 9449.5, -1.0], (1.0, 0.0), 0.5);
        assert_eq!(&visual[60..], &tail);
        assert_eq!(&relay(&bytes)[84..], &[0; 16]);
        bytes[92..96].copy_from_slice(&f32::NAN.to_be_bytes());
        assert!(super::impact(kind, &bytes).is_err());
    }

    use super::*;

    #[test]
    fn stock_shared_vehicle_sound_uses_an_unmasked_full_and_masked_update() {
        let sound = Sound {
            id: 12,
            script: "Base.CarNormal",
            position: [10757.5, 9427.5, 0.0],
            engine_state: 5,
            flags: 0x0014,
            siren: 2,
            speed: 33.0,
            engine_speed: 749.0,
            transmission: 1,
            condition: 98,
            quality: 90,
            alarm_sound: "VehicleAlarm",
            wheel_skid: 100,
            steering: -6,
            road_material: 0,
        };
        let full = sound.encode_full();
        let mut stock = Reader::new(&full);
        assert_eq!(stock.i16().unwrap(), 12);
        assert_eq!(stock.utf().unwrap(), "Base.CarNormal");
        let fields = stock.rest();
        let mut values = Reader::new(fields);
        assert_eq!(floats::<3>(&mut values).unwrap(), sound.position);
        assert_eq!(values.u8().unwrap(), 5);
        assert_eq!(values.i16().unwrap(), 0x0014);
        assert_eq!(values.i16().unwrap(), 700);
        assert_eq!(values.take(4).unwrap(), &[33, 1, 98, 90]);
        assert_eq!(values.utf().unwrap(), "VehicleAlarm");
        assert_eq!(values.take(4).unwrap(), &[2, 100, 250, 0]);
        values.finish().unwrap();

        let delta = sound.encode_update();
        let mut stock = Reader::new(&delta);
        assert_eq!(stock.i16().unwrap(), 12);
        assert_eq!(stock.i16().unwrap(), 0x1ffe);
        assert_eq!(stock.rest(), fields);
    }
}
