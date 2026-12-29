//! RBTrashed.trashSquare creates a plain tile object, not an inventory drop.
use super::*;

fn trash_index(roll: u32) -> u32 {
    if roll > 12 {
        roll + 12
    } else {
        roll
    }
}

// VirtualZombieManager.canSpawnAt excludes a straight one-tile-wide
// passage closed at both ends, regardless of its length. An unloaded
// neighbour is unknown, not a closed end.
#[derive(Clone, Copy)]
enum Passage {
    Missing,
    Blocked,
    Open([bool; 2]),
}

fn accessible(at: At, edges: impl Fn(At) -> Passage) -> bool {
    if !matches!(edges(at), Passage::Open(_)) {
        return false;
    }
    let step = |(x, y, z): At, axis: usize, delta: i32| {
        if axis == 0 {
            (x, y + delta, z)
        } else {
            (x + delta, y, z)
        }
    };
    let blocked = |p, axis, delta| {
        let q = step(p, axis, delta);
        match (edges(p), edges(q)) {
            (_, Passage::Missing) => false,
            (Passage::Open(here), Passage::Open(there)) => {
                if delta < 0 {
                    here[axis]
                } else {
                    there[axis]
                }
            }
            _ => true,
        }
    };
    let closed = |axis, delta| {
        let mut p = at;
        loop {
            if !blocked(p, 1 - axis, -1) || !blocked(p, 1 - axis, 1) {
                return false;
            }
            if blocked(p, axis, delta) {
                return true;
            }
            p = step(p, axis, delta);
            if matches!(edges(p), Passage::Missing) {
                return false;
            }
        }
    };
    !(0..2).any(|axis| closed(axis, -1) && closed(axis, 1))
}

impl Game {
    pub(in crate::game) fn story_child_rooms(
        &self,
        world: &nec_world::WorldMap,
        id: nec_world::BuildingId,
    ) -> HashSet<usize> {
        children::exclusions(self, world, id)
    }

    pub(in crate::game) fn safehouse_litter(
        &self,
        world: &nec_world::WorldMap,
        (a, b, c, d): (i32, i32, i32, i32),
        rng: &mut nec_game::loot::Rng,
        rows: &mut BTreeMap<At, Vec<Object>>,
        reserved: usize,
    ) -> Vec<(At, i32)> {
        let factor = (40 + self.sandbox.looted_chance(self.world_age, false)).min(90);
        let mut candidates = Vec::new();
        let mut excluded = HashMap::new();
        // A qualifying square has only its floor. The installed wall flags
        // cannot satisfy both translucent and ordinary graffiti predicates.
        for cx in (a - 1).div_euclid(8)..=(c + 1).div_euclid(8) {
            for cy in (b - 1).div_euclid(8)..=(d + 1).div_euclid(8) {
                let Some(chunk) = world.chunk(cx, cy) else {
                    continue;
                };
                for sq in chunk.squares {
                    let (x, y, z) = (cx * 8 + i32::from(sq.x), cy * 8 + i32::from(sq.y), sq.z);
                    if !(a - 1..=c + 1).contains(&x)
                        || !(b - 1..=d + 1).contains(&y)
                        || !(-32..31).contains(&z)
                        || sq.room.is_none()
                        || sq.sprites.len() != 1
                        || !world.tiles().has_floor(&sq.sprites)
                        || !self.object_rows((x, y, z)).is_empty()
                    {
                        continue;
                    }
                    let Some(owner) = world.building_id_at(x, y, z) else {
                        continue;
                    };
                    let children = excluded
                        .entry(owner)
                        .or_insert_with(|| self.story_child_rooms(world, owner));
                    if world
                        .room_id_at(x, y, z)
                        .is_some_and(|(_, r)| children.contains(&r))
                        || rng.below(1000) > factor
                    {
                        continue;
                    }
                    if let Some(sprite) = world
                        .tiles()
                        .sprite_id(&format!("trash_01_{}", trash_index(rng.below(51))))
                    {
                        candidates.push(((x, y, z), sprite));
                    }
                }
            }
        }
        world.with_square_reads(|| self.stage_litter_after(world, candidates, rows, reserved))
    }

    pub(super) fn stage_litter(
        &self,
        world: &nec_world::WorldMap,
        candidates: Vec<(At, i32)>,
        rows: &mut BTreeMap<At, Vec<Object>>,
    ) -> Vec<(At, i32)> {
        self.stage_litter_after(world, candidates, rows, rows.len())
    }

    pub(in crate::game) fn stage_litter_after(
        &self,
        world: &nec_world::WorldMap,
        candidates: Vec<(At, i32)>,
        rows: &mut BTreeMap<At, Vec<Object>>,
        reserved: usize,
    ) -> Vec<(At, i32)> {
        self.stage_scene_tiles(world, candidates, rows, reserved, &BTreeMap::new())
    }

    pub(in crate::game) fn stage_scene_tiles(
        &self,
        world: &nec_world::WorldMap,
        candidates: Vec<(At, i32)>,
        rows: &mut BTreeMap<At, Vec<Object>>,
        reserved: usize,
        cleared: &BTreeMap<At, Vec<i32>>,
    ) -> Vec<(At, i32)> {
        let Some(mut next) = self
            .next_object_id()
            .and_then(|n| n.checked_add(reserved as i32))
        else {
            return Vec::new();
        };
        let mut added = Vec::new();
        let tiles = world.tiles();
        for (at @ (x, y, z), sprite) in candidates {
            let clear = accessible((x, y, z), |pos @ (a, b, c)| {
                if !self.server_cell_loaded(a, b) {
                    return Passage::Missing;
                }
                let Some(sq) = world.square(a, b, c) else {
                    return Passage::Missing;
                };
                let sprites = cleared.get(&pos).unwrap_or(&sq.sprites);
                if tiles.movement_tree(sprites).is_some() {
                    return Passage::Blocked;
                }
                tiles
                    .corpse_square_edges(
                        sprites
                            .iter()
                            .copied()
                            .chain(self.object_rows(pos).iter().map(|o| o.sprite)),
                    )
                    .map_or(Passage::Blocked, Passage::Open)
            });
            // These stories install a device directly at the selected center.
            // Unlike random prop placement, they do not search for an open path.
            let fixed_center = matches!(tiles.sheet_of(sprite),
                Some(("appliances_cooking_01", 35) | ("crafted_02", 48..=51) | ("camping_01", 64..=67))
            );
            if !clear && !(fixed_center
                && self.server_cell_loaded(x, y)
                && world.square(x, y, z).is_some_and(|sq| tiles.has_floor(&sq.sprites)))
            {
                continue;
            }
            let objects = rows.entry(at).or_insert_with(|| self.objects_on_site(at));
            if objects.len() >= MAX_DYNAMIC_OBJECTS {
                continue;
            }
            objects.push(Object {
                id: next,
                name: "Trash".into(),
                sprite,
                health: 1,
                max_health: 1,
                form: Form::Furniture { storage: None },
            });
            added.push((at, next));
            let Some(n) = next.checked_add(1) else { break };
            next = n;
        }
        added
    }

    pub(super) fn litter_candidate(
        &self,
        world: &nec_world::WorldMap,
        at: At,
        inside: bool,
        building: nec_world::BuildingId,
        chance: u32,
    ) -> Option<i32> {
        if !inside && at.2 != 0 {
            return None;
        }
        // A basement and the building above it can independently select
        // the same square. The durable decision prevents a second pass.
        let salt = building.index as i16
            ^ (building.cell.0 as i16).rotate_left(5)
            ^ (building.cell.1 as i16).rotate_left(10);
        let mut rng = self.aperture_rng(at, 0x6b00 ^ salt);
        if rng.below(if inside { 500 } else { 2000 }) > factor(at.2, chance) {
            return None;
        }
        world
            .tiles()
            .sprite_id(&format!("trash_01_{}", trash_index(rng.below(51))))
    }

    pub(in crate::game) fn publish_litter(&mut self, added: Vec<(At, i32)>) {
        for (at, id) in added {
            self.announce_scene_campfire(at, id);
            if !self.has_streamed_recipient(at) {
                continue;
            }
            let Some((index, row)) = self
                .object_rows(at)
                .iter()
                .enumerate()
                .find(|(_, o)| o.id == id)
            else {
                continue;
            };
            let Some(sq) = self.site(at) else { continue };
            let row = row.clone();
            let inventory = row.container().and_then(|_| self.inventory.built_contents(row.id));
            let index = sq.dynamic_index(index);
            let body = self.scene_device_body(at, index, &row, inventory.as_ref())
                .unwrap_or_else(|| row.body(inventory.as_ref()));
            let payload = body.to_remote(row.sprite, at, index as i32);
            self.announce_streamed_floor_item(at, PacketType::AddItemToMap, payload);
        }
    }
}

#[test]
fn sealed_corridors_require_a_side_exit_or_open_end() {
    for vertical in [true, false] {
        let corridor = |(x, y, _): At, exit: bool| {
            let (along, across) = if vertical { (y, x) } else { (x, y) };
            if ((-5..=4).contains(&along) && across == 0) || (exit && (along, across) == (4, 1)) {
                Passage::Open([false, false])
            } else {
                Passage::Blocked
            }
        };
        assert!(!accessible((0, 0, 1), |p| corridor(p, false)));
        assert!(accessible((0, 0, 1), |p| corridor(p, true)));
    }
    assert!(!accessible((0, 0, 0), |_| Passage::Blocked));
    assert!(accessible((0, 0, 0), |at| if at == (0, 0, 0) {
        Passage::Open([false, false])
    } else {
        Passage::Missing
    }));
}

#[test]
fn trash_sprite_range_skips_the_middle_group() {
    assert_eq!(
        (0..51).map(trash_index).collect::<Vec<_>>(),
        (0..=12).chain(25..=62).collect::<Vec<_>>()
    );
}
