//! IsoCell.ProcessSpottedRooms. Initialize storage rooms when first streamed.
use super::*;
use std::io;

fn odds(room: &str, option: u8) -> Option<u32> {
    let base: i32 = match room {
        "shed" | "garagestorage" | "farmstorage" => 4,
        "garage" | "storageunit" => 7,
        _ => return None,
    };
    let adjustment = match option {
        1 => return None,
        2 => 20,
        3 => 3,
        4 => 2,
        6 => -2,
        7 => -3,
        _ => 0,
    };
    Some((base + adjustment) as u32)
}

impl Game {
    // MOGenerator.OnNewWithSprite replaces the map tile only once. The durable
    // removal and replacement must become visible in the very same chunk.
    pub(crate) fn prepare_authored_generators(
        &mut self,
        wx: i32,
        wy: i32,
        chunk: &nec_world::Chunk,
    ) -> io::Result<()> {
        let Some(base) = self
            .map
            .as_ref()
            .and_then(|world| world.tiles().sprite_id("appliances_misc_01_0"))
        else {
            return Ok(());
        };
        for sq in &chunk.squares {
            for (slot, &sprite) in sq.sprites.iter().enumerate() {
                let offset = sprite.wrapping_sub(base);
                let name = match offset {
                    0..=3 => "Base.Generator",
                    4..=7 => "Base.Generator_Old",
                    8..=11 => "Base.Generator_Yellow",
                    12..=15 => "Base.Generator_Blue",
                    _ => continue,
                };
                let at = (wx * 8 + i32::from(sq.x), wy * 8 + i32::from(sq.y), sq.z);
                let original = sq.legacy_object_index(slot);
                // A worker's copy may predate a pickup or a previous conversion.
                let Some(site) = self.site(at) else { continue };
                let Some(live) = site.live_object_index(original) else {
                    continue;
                };
                if site.sprites.get(live) != Some(&sprite) {
                    continue;
                }
                let live = i16::try_from(live).map_err(io::Error::other)?;
                let reg = self
                    .inventory
                    .catalog()
                    .lookup(name)
                    .ok_or_else(|| io::Error::other(name))?;
                let id = self.inventory.allocate_container_id();
                let mut item = self
                    .inventory
                    .build_item(reg, id)
                    .ok_or_else(|| io::Error::other(name))?;
                let condition = if name == "Base.Generator_Old" {
                    let seed = self.zombie_seed
                        ^ (at.0 as u64).rotate_left(21)
                        ^ (at.1 as u64).rotate_left(42)
                        ^ (at.2 as u64).rotate_left(11)
                        ^ original as u64;
                    1 + Rng::new(seed).below(100) as u8
                } else {
                    100
                };
                item.set_condition(condition)
                    .ok_or_else(|| io::Error::other(name))?;
                let durable = self
                    .next_object_id()
                    .ok_or_else(|| io::Error::other("world object IDs exhausted"))?;
                let row = self
                    .generator_from_record(&item, durable)
                    .map_err(io::Error::other)?;
                self.commit_authored_object_removal(at, live, original, &[], vec![], Some(row))
                    .map_err(|error| {
                        io::Error::other(format!("authored generator at {at:?}: {error:?}"))
                    })?;
            }
        }
        Ok(())
    }

    pub(crate) fn prepare_room_generators(
        &mut self,
        wx: i32,
        wy: i32,
        chunk: &nec_world::Chunk,
    ) -> io::Result<()> {
        let Some(world) = self.map.clone() else {
            return Ok(());
        };
        let mut seen = BTreeSet::new();
        for sq in &chunk.squares {
            let Some(name) = sq.room.as_deref() else {
                continue;
            };
            if odds(name, 5).is_none() {
                continue;
            }
            let (x, y, z) = (wx * 8 + i32::from(sq.x), wy * 8 + i32::from(sq.y), sq.z);
            let Some(id @ ((cx, cy), index)) = world.room_id_at(x, y, z) else {
                continue;
            };
            if !seen.insert(id) {
                continue;
            }
            let key = format!("story:generator:{cx}:{cy}:{index}");
            if self.inventory.store().try_meta(&key)?.is_some() {
                continue;
            }
            let mut rng = Rng::new(
                self.zombie_seed
                    ^ 0x67656e657261746f
                    ^ (cx as u64).rotate_left(21)
                    ^ (cy as u64).rotate_left(42)
                    ^ index as u64,
            );
            if odds(name, self.sandbox.generator_spawning).is_some_and(|n| rng.below(n) == 0)
                && self
                    .inventory
                    .store()
                    .try_meta(&super::super::building_keys::room_visit(id.0, index))?
                    .is_none()
            {
                if let Some(room) = world.building_id_at(x, y, z).and_then(|b| {
                    world
                        .building_rooms(b)
                        .into_iter()
                        .find(|r| r.0 == index)
                        .map(|r| r.1)
                }) {
                    if let Some(at) = self.generator_room_site(&world, &room, id, &mut rng) {
                        self.spawn_room_generator(at, &mut rng, key)?;
                        continue;
                    }
                }
            }
            self.inventory.store_mut().set_meta(&key, &[0])?;
        }
        Ok(())
    }

    fn generator_room_site(
        &self,
        world: &nec_world::WorldMap,
        room: &nec_world::Room,
        id: ((i32, i32), usize),
        rng: &mut Rng,
    ) -> Option<At> {
        let x0 = room.rectangles.iter().map(|r| r.0).min()?;
        let y0 = room.rectangles.iter().map(|r| r.1).min()?;
        let w = room.rectangles.iter().map(|r| r.0 + r.2).max()? - x0;
        let h = room.rectangles.iter().map(|r| r.1 + r.3).max()? - y0;
        if w <= 0 || h <= 0 {
            return None;
        }
        // building_rooms already translated the rectangles to world coordinates.
        let tiles = world.tiles();
        for _ in 0..100 {
            let x = x0 + rng.below(w as u32) as i32;
            let y = y0 + rng.below(h as u32) as i32;
            let z = room.level;
            let at = (x, y, z);
            if world.room_id_at(x, y, z) != Some(id) || !self.object_rows(at).is_empty() {
                continue;
            }
            let Some(s) = world.square(x, y, z) else {
                continue;
            };
            if !tiles.is_walkable_floor(&s.sprites)
                || s.sprites.iter().any(|&v| {
                    tiles.is_water_tile(v) || tiles.is_stair(v) || tiles.blocks_foot_traffic(v)
                })
            {
                continue;
            }
            match s.sprites.as_slice() {
                [_] => return Some(at),
                [_, wall]
                    if tiles.region_properties(*wall) & 3 != 0
                        && tiles.class_of(*wall).is_none() =>
                {
                    return Some(at)
                }
                _ => {}
            }
        }
        None
    }

    fn spawn_room_generator(&mut self, at: At, rng: &mut Rng, key: String) -> io::Result<()> {
        let types = [
            "Base.Generator",
            "Base.Generator_Blue",
            "Base.Generator_Yellow",
            "Base.Generator_Old",
        ];
        let limit = if self.rural_square(at.0, at.1) { 4 } else { 3 };
        let name = types[rng.below(limit) as usize];
        let reg = self
            .inventory
            .catalog()
            .lookup(name)
            .ok_or_else(|| io::Error::other(name))?;
        let id = self.inventory.allocate_container_id();
        let item = self
            .inventory
            .build_item(reg, id)
            .ok_or_else(|| io::Error::other(name))?;
        let info = self
            .inventory
            .catalog()
            .info(reg)
            .ok_or_else(|| io::Error::other(name))?;
        let sprite = info
            .script
            .world_object_sprite
            .as_deref()
            .and_then(|s| self.map.as_ref()?.tiles().sprite_id(s))
            .ok_or_else(|| io::Error::other(name))?;
        let row = Object {
            id: self
                .next_object_id()
                .ok_or_else(|| io::Error::other("world object IDs exhausted"))?,
            name: "Generator".into(),
            sprite,
            health: 100,
            max_health: 100,
            form: Form::Generator(fresh_generator(name, &item, info.script.condition_max)),
        };
        self.commit_topology(
            at,
            vec![row],
            &[],
            vec![StoreWrite::put(Key::Meta(key), vec![1])],
        )
        .map_err(io::Error::other)
    }
}

#[test]
fn generator_room_rates() {
    assert_eq!(
        (1..=7).map(|n| odds("shed", n)).collect::<Vec<_>>(),
        [None, Some(24), Some(7), Some(6), Some(4), Some(2), Some(1)]
    );
    assert_eq!(odds("storageunit", 4), Some(9));
    assert_eq!(odds("garage", 5), Some(7));
    assert_eq!(odds("farmstorage", 5), Some(4));
    assert_eq!(odds("livingroom", 7), None);
}
