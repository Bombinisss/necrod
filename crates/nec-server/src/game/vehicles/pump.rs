use super::{Game, ObjectRef};
use crate::game::topology::{At, Form, Object};
use nec_game::loot::Rng;
use nec_persist::{Key, StoreWrite};
use nec_proto::map_object::ObjectBody;
use nec_proto::table::{self, Value};

const PUMP_PREFIX: &str = "m8:pump:";
const INFINITE_AMOUNT: f32 = 1000.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Supply {
    Unavailable,
    Finite(f32),
    Infinite,
}

impl Supply {
    pub(super) fn amount(self) -> f32 {
        match self {
            Self::Unavailable => 0.0,
            Self::Finite(amount) => amount,
            Self::Infinite => INFINITE_AMOUNT,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PumpStatus {
    pub sprite: i32,
    pub supply: Supply,
    pub powered: bool,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Change {
    pub object: ObjectRef,
    pub sprite: i32,
    pub supply: Supply,
    pub tank_changed: bool,
}

pub(super) fn pump_key(object: ObjectRef) -> Key {
    Key::Meta(format!(
        "{PUMP_PREFIX}{}:{}:{}:{}",
        object.x, object.y, object.z, object.index
    ))
}

pub(super) fn pump_fields(amount: f32) -> table::Table {
    vec![(
        Value::Text("fuelAmount".to_owned()),
        Value::Number(f64::from(amount.ceil())),
    )]
}

pub(super) fn write_supply(object: ObjectRef, sprite: i32, amount: f32) -> StoreWrite {
    let mut record = sprite.to_be_bytes().to_vec();
    record.extend(amount.to_be_bytes());
    StoreWrite::put(pump_key(object), record)
}

fn read_supply(bytes: &[u8], sprite: i32, capacity: f32) -> Supply {
    let amount = match bytes {
        &[a, b, c, d] => f32::from_be_bytes([a, b, c, d]),
        &[a, b, c, d, e, f, g, h] if sprite.to_be_bytes() == [a, b, c, d] => {
            f32::from_be_bytes([e, f, g, h])
        }
        _ => return Supply::Unavailable,
    };
    if amount.is_finite() && (0.0..=capacity).contains(&amount) {
        Supply::Finite(amount)
    } else {
        Supply::Unavailable
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::fixtures::store_with_failure_injection;
    use nec_persist::SqliteStore;
    use nec_proto::Reader;
    use std::path::Path;

    fn displayed(body: &ObjectBody) -> f64 {
        let ObjectBody::Custom {
            class: 0,
            special: false,
            header: 64,
            body,
        } = body
        else {
            panic!("pump must carry plain object mod data");
        };
        let mut read = Reader::new(body);
        assert_eq!(read.i16().unwrap(), 4);
        assert_eq!(read.i32().unwrap(), 1);
        assert_eq!(read.u8().unwrap(), 0);
        assert_eq!(read.utf().unwrap(), "fuelAmount");
        assert_eq!(read.u8().unwrap(), 1);
        let amount = read.f64().unwrap();
        read.finish().unwrap();
        amount
    }

    #[test]
    fn infinite_pumps_keep_their_raw_balance_and_never_pre_roll_a_new_station() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 9));
        game.set_world(data.world.clone());
        game.set_sandbox(data.population.sandbox.clone());
        game.set_vehicle_content(data.vehicles.clone(), Default::default())
            .unwrap();
        let first = ObjectRef {
            x: 10654,
            y: 10623,
            z: 0,
            index: 1,
        };
        let next = ObjectRef { y: 10622, ..first };
        let sprite = |g: &Game, o: ObjectRef| g.site((o.x, o.y, 0)).unwrap().sprites[1];
        let first_sprite = sprite(&game, first);
        game.inventory
            .store_mut()
            .commit(&[write_supply(first, first_sprite, 7999.)])
            .unwrap();
        let read = |g: &mut Game, o: ObjectRef| {
            let id = sprite(g, o);
            displayed(&g.pump_body((o.x, o.y, 0), 1, id).unwrap())
        };
        game.sandbox.pump.infinite = true;
        assert_eq!(read(&mut game, first), 7999.);
        assert_eq!(
            game.pump_source(first, true).unwrap().supply,
            Supply::Infinite
        );
        let next_sprite = sprite(&game, next);
        assert!(game
            .pump_body((next.x, next.y, 0), 1, next_sprite)
            .is_none());
        assert!(game.inventory.store().get(&pump_key(next)).is_none());
        game.positions.insert(1, (10654.5, 10623.5, 0.));
        game.positions.insert(2, (10653.5, 10623.5, 0.));
        game.publish_pump(first, INFINITE_AMOUNT);
        assert!(game.outbox.is_empty());
    }

    #[test]
    fn new_empty_pump_signs_obey_brand_clearance_and_survive_one_atomic_initialization() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let path = std::env::temp_dir().join(format!("necrod-signs-{}.db", std::process::id()));
        let open = || {
            let (store, fail) =
                store_with_failure_injection(Box::new(SqliteStore::open(&path).unwrap()));
            let mut game = Game::new(data.inventory(store, 4243));
            game.set_world(data.world.clone());
            game.set_sandbox(data.population.sandbox.clone());
            game.set_vehicle_content(data.vehicles.clone(), Default::default())
                .unwrap();
            game.load_animals(Some(&media), "Muldraugh, KY", Default::default())
                .unwrap();
            game.load_topology(Some(&media)).unwrap();
            game.sandbox.pump.empty_chance = 100;
            (game, fail)
        };
        let (mut game, fail) = open();
        let at_pump = |x, y, index| ObjectRef { x, y, z: 0, index };
        let sprite_at =
            |o: ObjectRef| data.world.square(o.x, o.y, 0).unwrap().sprites[o.index as usize];
        let first = at_pump(8067, 11161, 2);
        let sprite = sprite_at(first);
        assert_eq!(data.world.tiles().pump_facing(sprite), Some('S'));
        for (pump, expected) in [
            (first, "location_shop_fossoil_01_68"),
            (at_pump(11613, 8312, 1), "location_shop_gas2go_01_38"),
            (at_pump(11512, 8827, 1), "signs_one-off_07_85"),
            (at_pump(10654, 10623, 1), "location_shop_gas2go_01_39"),
        ] {
            let id = sprite_at(pump);
            let mut attempts = 0;
            let mut sides = std::collections::BTreeSet::new();
            for seed in 1..=64 {
                game.set_zombie_seed(seed);
                if let Some((at, row)) = game.empty_pump_sign(pump, id) {
                    assert_eq!(row.name, expected);
                    assert_eq!((at.0 - pump.x).abs() + (at.1 - pump.y).abs(), 1);
                    assert_eq!(game.site(at).unwrap().sprites.len(), 1);
                    assert_eq!(Some(row.sprite), data.world.tiles().sprite_id(expected));
                    sides.insert(at);
                    attempts += 1;
                }
            }
            assert!(attempts > 0 && attempts < 64, "{pump:?} {id} {attempts}");
            assert!(sides.len() <= 2);
        }
        // The pair by the railing is blocked on both sides. One has an
        // obstacle in front and the other fails the side clearance check.
        for x in [11507, 11508] {
            let blocked = at_pump(x, 8827, 1);
            let sprite = sprite_at(blocked);
            for seed in 1..=64 {
                game.set_zombie_seed(seed);
                assert!(game.empty_pump_sign(blocked, sprite).is_none());
            }
        }
        let target = (8067, 11160, 0);
        let seed = (1..=128)
            .find(|&seed| {
                game.set_zombie_seed(seed);
                game.empty_pump_sign(first, sprite)
                    .is_some_and(|(at, _)| at == target)
            })
            .unwrap();
        game.set_zombie_seed(seed);
        fail();
        assert_eq!(
            game.pump_source(first, true).unwrap().supply,
            Supply::Unavailable
        );
        assert!(game.inventory.store().get(&pump_key(first)).is_none());
        assert!(game.object_rows(target).is_empty());
        let (wx, wy) = (first.x / 8, first.y / 8);
        let terrain = data.world.chunk(wx, wy).unwrap();
        let signs = |game: &mut Game| {
            game.dynamic_chunk_objects(wx, wy, &terrain)
                .into_iter()
                .filter(|(pos, id, _)| {
                    (pos.x as i32, pos.y as i32, pos.z) == (target.0 % 8, target.1 % 8, 0)
                        && Some(*id) == data.world.tiles().sprite_id("location_shop_fossoil_01_68")
                })
                .count()
        };
        assert_eq!(signs(&mut game), 1);
        assert_eq!(signs(&mut game), 1);
        assert_eq!(game.object_rows(target).len(), 1);
        let sign_id = game.object_rows(target)[0].id;
        assert!(game.empty_pump_sign(first, sprite).is_none());
        drop(game);
        let (mut game, _) = open();
        assert_eq!(signs(&mut game), 1);
        assert_eq!(game.object_rows(target)[0].id, sign_id);
        game.commit_topology(target, Vec::new(), &[], Vec::new())
            .unwrap();
        assert_eq!(signs(&mut game), 0);
        assert_eq!(
            game.pump_source(first, true).unwrap().supply,
            Supply::Finite(0.)
        );
        drop(game);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn first_chunk_and_fuel_use_share_one_durable_pump_supply() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        assert_eq!(data.population.sandbox.pump.maximum, 0.8);
        assert!(data.vehicles.fuel_regions.no_gas(13_645, 4_071));
        assert!(!data.vehicles.fuel_regions.no_gas(13_647, 4_071));
        assert!(!data.vehicles.fuel_regions.no_power(13_621, 4_004)); // commented-out stock region
        let path =
            std::env::temp_dir().join(format!("necrod-pump-supply-{}.db", std::process::id()));
        let open = || {
            let (store, fail) =
                store_with_failure_injection(Box::new(SqliteStore::open(&path).unwrap()));
            let mut game = Game::new(data.inventory(store, 9));
            game.set_world(data.world.clone());
            game.set_sandbox(data.population.sandbox.clone());
            game.set_zombie_seed(9);
            game.set_vehicle_content(data.vehicles.clone(), Default::default())
                .unwrap();
            (game, fail)
        };
        let (mut game, fail) = open();
        let object = ObjectRef {
            x: 10_654,
            y: 10_623,
            z: 0,
            index: 1,
        };
        let at = (object.x, object.y, 0);
        let sprite = game.site(at).unwrap().sprites[object.index as usize];
        assert_eq!(sprite, 133_132);
        let capacity = data.world.tiles().fuel_source(sprite).unwrap() as f32;
        let (wx, wy) = (at.0.div_euclid(8), at.1.div_euclid(8));
        let terrain = data.world.chunk(wx, wy).unwrap();
        let chunk_supply = |game: &mut Game| {
            let dynamic = game.dynamic_chunk_objects(wx, wy, &terrain);
            let (_, found, body) = dynamic
                .iter()
                .find(|(pos, _, _)| {
                    (i32::from(pos.x), i32::from(pos.y), pos.z, pos.index)
                        == (
                            at.0.rem_euclid(8),
                            at.1.rem_euclid(8),
                            0,
                            object.index as usize,
                        )
                })
                .unwrap();
            assert_eq!(*found, sprite);
            displayed(body)
        };
        game.sandbox.pump.electricity_shut = -1;
        assert_eq!(chunk_supply(&mut game), 0.0);
        assert!(game.inventory.store().get(&pump_key(object)).is_none());
        assert!(!game.pump_source(object, true).unwrap().powered);
        game.sandbox.pump.electricity_shut = 14;
        game.sandbox.pump.minimum = 0.12;
        game.sandbox.pump.maximum = 0.61;
        game.sandbox.pump.empty_chance = 0;
        fail();
        let snapshot = game.pump_body(at, object.index as usize, sprite).unwrap();
        assert_eq!(displayed(&snapshot), 0.0);
        assert!(game.inventory.store().get(&pump_key(object)).is_none());
        assert_eq!(
            game.pump_source(object, false).unwrap().supply,
            Supply::Unavailable
        );
        let initial = chunk_supply(&mut game);
        let durable = game.inventory.store().get(&pump_key(object)).unwrap();
        assert!((f64::from(capacity * 0.12)..f64::from(capacity * 0.61)).contains(&initial));
        assert_eq!(initial.fract(), 0.0);
        assert_eq!(
            read_supply(&durable, sprite, capacity),
            Supply::Finite(initial as f32)
        );
        assert_eq!(
            game.pump_source(object, false).unwrap().supply.amount(),
            initial as f32
        );
        game.sandbox.pump.maximum = 0.05;
        game.sandbox.pump.empty_chance = 100;
        assert_eq!(chunk_supply(&mut game), initial);
        game.sandbox.pump.infinite = true;
        assert_eq!(chunk_supply(&mut game), initial);
        assert_eq!(
            game.pump_source(object, false).unwrap().supply.amount(),
            INFINITE_AMOUNT
        );
        assert_eq!(
            game.inventory.store().get(&pump_key(object)).unwrap(),
            durable
        );
        game.sandbox.pump.infinite = false;
        game.sandbox.pump.electricity_shut = -1;
        assert_eq!(chunk_supply(&mut game), initial);
        assert!(!game.pump_source(object, false).unwrap().powered);
        drop(game);
        let (mut reopened, _) = open();
        assert_eq!(chunk_supply(&mut reopened), initial);
        let restore = |game: &mut Game, bytes: Vec<u8>| {
            game.inventory
                .store_mut()
                .commit(&[StoreWrite::put(pump_key(object), bytes)])
                .unwrap();
        };
        restore(&mut reopened, 3419.2_f32.to_be_bytes().to_vec()); // legacy fractional balance
        assert_eq!(chunk_supply(&mut reopened), 3420.0);
        restore(&mut reopened, 0.0_f32.to_be_bytes().to_vec());
        assert_eq!(chunk_supply(&mut reopened), 0.0);
        assert_eq!(
            reopened.pump_source(object, true).unwrap().supply,
            Supply::Finite(0.0)
        );
        restore(&mut reopened, vec![1, 2, 3]);
        assert_eq!(chunk_supply(&mut reopened), 0.0);
        assert_eq!(
            reopened.pump_source(object, true).unwrap().supply,
            Supply::Unavailable
        );
        assert_eq!(
            reopened.inventory.store().get(&pump_key(object)).unwrap(),
            [1, 2, 3]
        );
        reopened
            .inventory
            .store_mut()
            .commit(&[write_supply(object, sprite + 1, 123.0)])
            .unwrap();
        assert_eq!(
            reopened.pump_source(object, true).unwrap().supply,
            Supply::Unavailable
        );
        reopened
            .inventory
            .store_mut()
            .commit(&[StoreWrite::delete(pump_key(object))])
            .unwrap();
        reopened.sandbox.pump.minimum = 0.12;
        reopened.sandbox.pump.maximum = 0.61;
        reopened.sandbox.pump.empty_chance = 0;
        assert_eq!(chunk_supply(&mut reopened), initial);
        reopened
            .inventory
            .store_mut()
            .commit(&[StoreWrite::delete(pump_key(object))])
            .unwrap();
        reopened.sandbox.pump.empty_chance = 100;
        assert_eq!(chunk_supply(&mut reopened), 0.0);
        assert_eq!(
            reopened.pump_source(object, false).unwrap().supply,
            Supply::Finite(0.0)
        );
        drop(reopened);
        std::fs::remove_file(path).unwrap();
    }
}

impl Game {
    pub(super) fn stored_pump_ref(&self, mut object: ObjectRef) -> ObjectRef {
        if let Some(index) = usize::try_from(object.index).ok().and_then(|index| {
            let site = self
                .map
                .as_ref()?
                .square(object.x, object.y, i32::from(object.z))?;
            i16::try_from(site.legacy_object_index(index)).ok()
        }) {
            object.index = index;
        }
        object
    }

    pub(in crate::game) fn rural_square(&self, x: i32, y: i32) -> bool {
        self.vehicles.content.fuel_regions.rural(x, y)
    }

    pub(in crate::game) fn pump_grid_excluded(&self, x: i32, y: i32) -> bool {
        self.vehicles.content.fuel_regions.no_power(x, y)
    }

    pub(in crate::game) fn mains_water_excluded(&self, x: i32, y: i32) -> bool {
        self.vehicles.content.fuel_regions.no_water(x, y)
    }

    fn raw_pump_power(&self, object: ObjectRef) -> bool {
        nec_game::electricity::grid_available(
            &self.sandbox,
            self.world_age,
            self.pump_grid_excluded(object.x, object.y),
        )
    }

    fn initial_pump_amount(&self, object: ObjectRef, sprite: i32, capacity: f32) -> f32 {
        self.draw_pump_amount(object, sprite, capacity, &self.sandbox.pump)
    }

    fn pump_seed(&self, object: ObjectRef, sprite: i32) -> u64 {
        [
            object.x,
            object.y,
            i32::from(object.z),
            i32::from(self.stored_pump_ref(object).index),
            sprite,
        ]
        .into_iter()
        .fold(self.zombie_seed, |seed, value| {
            (seed ^ u64::from(value as u32))
                .wrapping_mul(0x9e37_79b9_7f4a_7c15)
                .rotate_left(19)
        })
    }

    fn draw_pump_amount(
        &self,
        object: ObjectRef,
        sprite: i32,
        capacity: f32,
        rules: &nec_game::population::PumpSandbox,
    ) -> f32 {
        let minimum = capacity * rules.minimum.min(rules.maximum);
        let maximum = capacity * rules.maximum;
        let seed = self.pump_seed(object, sprite);
        let draw = (Rng::new(seed ^ 0x6761_735f_7261_6e67).next_u64() >> 40) as f32 / 16_777_216.0;
        let empty = self
            .vehicles
            .content
            .fuel_regions
            .no_gas(object.x, object.y)
            || Rng::new(seed ^ 0x6761_735f_766f_6964).below(100) < u32::from(rules.empty_chance);
        if empty {
            0.0
        } else {
            (minimum + (maximum - minimum) * draw).trunc()
        }
    }

    pub(in crate::game) fn pump_generator_load(
        &self,
        object: ObjectRef,
        sprite: i32,
        capacity: f32,
    ) -> bool {
        if self.raw_pump_power(object) {
            return false;
        }
        if self.sandbox.pump.infinite {
            return true;
        }
        if let Some(saved) = self
            .inventory
            .store()
            .get(&pump_key(self.stored_pump_ref(object)))
        {
            return read_supply(&saved, sprite, capacity).amount() > 0.0;
        }
        self.sandbox.generator.allow_exterior
            && self.initial_pump_amount(object, sprite, capacity) > 0.0
    }

    pub(in crate::game) fn stage_generator_pump(
        &self,
        object: ObjectRef,
        sprite: i32,
        capacity: f32,
    ) -> Option<(StoreWrite, f32)> {
        let stored = self.stored_pump_ref(object);
        if self.raw_pump_power(object)
            || self.sandbox.pump.infinite
            || !self.sandbox.generator.allow_exterior
            || self.inventory.store().get(&pump_key(stored)).is_some()
        {
            return None;
        }
        let amount = self.initial_pump_amount(object, sprite, capacity);
        Some((write_supply(stored, sprite, amount), amount))
    }

    pub(in crate::game) fn pump_body(
        &mut self,
        at: At,
        index: usize,
        sprite: i32,
    ) -> Option<ObjectBody> {
        let capacity = self.map.as_ref()?.tiles().fuel_source(sprite)? as f32;
        let object = ObjectRef {
            index: index as i16,
            x: at.0,
            y: at.1,
            z: at.2 as i8,
        };
        // IsoObject.getPipedFuelAmount checks the sandbox override first.
        // Object mod data only holds the finite amount, even on a reload.
        let supply = if self.sandbox.pump.infinite {
            let key = pump_key(self.stored_pump_ref(object));
            let Some(saved) = self.inventory.store().get(&key) else {
                self.vehicles.pending_pumps.insert(object, sprite);
                return None;
            };
            read_supply(&saved, sprite, capacity)
        } else {
            self.resolve_pump(object, sprite, capacity, true, true).supply
        };
        if supply == Supply::Unavailable {
            self.vehicles.pending_pumps.insert(object, sprite);
        } else {
            self.vehicles.pending_pumps.remove(&object);
        }
        let mut body = 4_i16.to_be_bytes().to_vec();
        table::write_save(&pump_fields(supply.amount()), &mut body);
        Some(ObjectBody::Custom {
            class: 0,
            special: false,
            header: 64,
            body,
        })
    }

    /// On a live switch to finite power, a stock client reads each newly
    /// eligible pump locally. Make that first roll authoritative and atomic
    /// with the option edit, without initializing distant or stale objects.
    pub(in crate::game) fn stage_sandbox_pumps(
        &self,
        next: &nec_game::population::Sandbox,
        writes: &mut Vec<StoreWrite>,
    ) -> Vec<crate::game::generators::PumpReserve> {
        if next.pump.infinite
            || (!self.sandbox.pump.infinite
                && self.sandbox.pump.electricity_shut == next.pump.electricity_shut
                && self.sandbox.time_since_apocalypse == next.time_since_apocalypse
                && self.sandbox.generator.allow_exterior == next.generator.allow_exterior)
        {
            return Vec::new();
        }
        let mut reserves = Vec::new();
        for (&object, &sprite) in &self.vehicles.pending_pumps {
            let at = (object.x, object.y, i32::from(object.z));
            if self.m8_recipients(at, 88.).is_empty()
                || !self
                    .site(at)
                    .is_some_and(|s| s.sprites.get(object.index as usize) == Some(&sprite))
            {
                continue;
            }
            let grid = nec_game::electricity::grid_available(
                next,
                self.world_age,
                self.pump_grid_excluded(at.0, at.1),
            );
            if !grid && !(next.generator.allow_exterior && self.generator_power_at(at, false)) {
                continue;
            }
            let stored = self.stored_pump_ref(object);
            if self.inventory.store().get(&pump_key(stored)).is_some() {
                continue;
            }
            let Some(capacity) = self
                .map
                .as_ref()
                .and_then(|m| m.tiles().fuel_source(sprite))
            else {
                continue;
            };
            let amount = self.draw_pump_amount(object, sprite, capacity as f32, &next.pump);
            writes.push(write_supply(stored, sprite, amount));
            reserves.push(crate::game::generators::PumpReserve { object, amount });
        }
        reserves
    }

    pub(in crate::game) fn publish_sandbox_pumps(
        &mut self,
        reserves: Vec<crate::game::generators::PumpReserve>,
    ) {
        for reserve in reserves {
            self.publish_new_pump(reserve);
        }
    }

    /// Signs are rolled only on initial supply, never when players drain
    /// a working pump. Use the same zone and facing gates as IsoObject.
    fn empty_pump_sign(&self, pump: ObjectRef, sprite: i32) -> Option<(At, Object)> {
        let mut rng = Rng::new(self.pump_seed(pump, sprite) ^ 0x6761_735f_7369_676e);
        if rng.below(2) != 0 {
            return None;
        }
        let tiles = self.map.as_ref()?.tiles();
        let flip = rng.below(2) == 0;
        let (dx, dy) = match tiles.pump_facing(sprite)? {
            'S' if !flip => (0, 1),
            'N' | 'S' => (0, -1),
            'E' if !flip => (1, 0),
            _ => (-1, 0),
        };
        let at = (pump.x + dx, pump.y + dy, i32::from(pump.z));
        let clear = |at: At| {
            self.site(at).is_some_and(|s| s.sprites.len() < 2)
                && self.object_rows(at).is_empty()
                && self.inventory.floor_items_at(at).is_empty()
                && self.inventory.gate_layout(at).is_empty()
        };
        if self.vehicles.content.fuel_regions.no_gas(at.0, at.1)
            || !clear(at)
            || !clear((at.0 + dy, at.1 + dx, at.2))
            || !clear((at.0 - dy, at.1 - dx, at.2))
        {
            return None;
        }
        let name = match (self.station_brand_at(pump.x, pump.y), dx != 0) {
            (Some("Fossoil"), false) => "location_shop_fossoil_01_68",
            (Some("Fossoil"), true) => "location_shop_fossoil_01_69",
            (Some("Gas2Go"), false) => "location_shop_gas2go_01_38",
            (Some("Gas2Go"), true) => "location_shop_gas2go_01_39",
            (_, false) => "signs_one-off_07_85",
            (_, true) => "signs_one-off_07_86",
        };
        let row = Object {
            id: self.next_object_id()?,
            name: name.into(),
            sprite: tiles.sprite_id(name)?,
            health: 100,
            max_health: 100,
            form: Form::Furniture { storage: None },
        };
        Some((at, row))
    }

    fn place_pump_sign(
        &mut self,
        object: ObjectRef,
        at: At,
        sign: Object,
        writes: Vec<StoreWrite>,
        streaming: bool,
    ) -> Result<(), &'static str> {
        self.commit_topology(at, vec![sign.clone()], &[], writes)?;
        if !streaming
            || (at.0.div_euclid(8), at.1.div_euclid(8))
                != (object.x.div_euclid(8), object.y.div_euclid(8))
        {
            if let Some(square) = self.site(at) {
                self.tell_topology_added(at, square.dynamic_index(0), &sign);
            }
        }
        Ok(())
    }

    pub(in crate::game) fn publish_new_pump(
        &mut self,
        reserve: crate::game::generators::PumpReserve,
    ) {
        let object = reserve.object;
        self.vehicles.pending_pumps.remove(&object);
        if reserve.amount == 0. {
            if let Some((at, sign)) = self
                .pump_source(object, false)
                .and_then(|p| self.empty_pump_sign(object, p.sprite))
            {
                if let Err(error) = self.place_pump_sign(object, at, sign, vec![], false) {
                    eprintln!("m8: cannot place empty pump sign at {at:?}: {error}");
                }
            }
        }
        self.publish_pump(object, reserve.amount);
    }

    pub(super) fn pump_source(
        &mut self,
        object: ObjectRef,
        initialize: bool,
    ) -> Option<PumpStatus> {
        let at = (object.x, object.y, i32::from(object.z));
        let site = self.site(at)?;
        let sprite = *site.sprites.get(usize::try_from(object.index).ok()?)?;
        let capacity = self.map.as_ref()?.tiles().fuel_source(sprite)? as f32;
        Some(self.resolve_pump(object, sprite, capacity, initialize, false))
    }

    fn resolve_pump(
        &mut self,
        object: ObjectRef,
        sprite: i32,
        capacity: f32,
        initialize: bool,
        streaming: bool,
    ) -> PumpStatus {
        let (x, y) = (object.x, object.y);
        let grid = self.raw_pump_power(object);
        let at = (x, y, i32::from(object.z));
        let allow_exterior = self.sandbox.generator.allow_exterior;
        let generator =
            self.generator_power_at(at, !allow_exterior && self.generator_consumer_exterior(at));
        let powered = grid || generator;
        let rules = &self.sandbox.pump;
        let stored = self.stored_pump_ref(object);
        let supply = if rules.infinite {
            Supply::Infinite
        } else if let Some(saved) = self.inventory.store().get(&pump_key(stored)) {
            read_supply(&saved, sprite, capacity)
        } else if initialize && (grid || allow_exterior && generator) {
            let amount = self.initial_pump_amount(object, sprite, capacity);
            let write = write_supply(stored, sprite, amount);
            let result = if let Some((at, sign)) = (amount == 0.)
                .then(|| self.empty_pump_sign(object, sprite))
                .flatten()
            {
                self.place_pump_sign(object, at, sign, vec![write], streaming)
                    .map_err(str::to_owned)
            } else {
                self.inventory
                    .store_mut()
                    .commit(&[write])
                    .map_err(|error| error.to_string())
            };
            if let Err(error) = result {
                eprintln!("m8: could not initialize the gas pump at ({x}, {y}): {error}");
                Supply::Unavailable
            } else {
                Supply::Finite(amount)
            }
        } else {
            Supply::Unavailable
        };
        PumpStatus {
            sprite,
            supply,
            powered,
        }
    }
}
