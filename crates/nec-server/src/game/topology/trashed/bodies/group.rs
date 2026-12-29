//! Rare RBTrashed group. Save the chosen outfit, pose and leader flag
//! before publishing either living members or static bodies.
use super::*;
use nec_game::loot::Rng;
use nec_world::{BuildingId, Room};

#[derive(Serialize, Deserialize, Debug, Clone)]
pub(super) struct Member {
    at: At,
    outfit: i32,
    leader: bool,
    #[serde(default)]
    pub(super) eating: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) meal: Option<i16>,
    #[serde(default)]
    pub(super) blood: usize,
    #[serde(default)]
    pub(super) hockey: bool,
    corpse: bool,
    offset: [f32; 2],
    angle: f32,
}

impl Member {
    pub(super) fn ordinary(at: At, rng: &mut Rng) -> Self {
        Self {
            at,
            outfit: 0,
            leader: false,
            eating: false,
            meal: None,
            blood: 0,
            hockey: false,
            corpse: false,
            offset: [
                rng.below(1000) as f32 / 1000.,
                rng.below(1000) as f32 / 1000.,
            ],
            angle: rng.below(8) as f32 * std::f32::consts::FRAC_PI_4,
        }
    }
}

fn area(r: &Room) -> i32 {
    r.rectangles.iter().map(|&(_, _, w, h)| w * h).sum()
}

fn pick_outfit(rng: &mut Rng, graffiti: bool) -> &'static str {
    if !graffiti && rng.below(3) == 0 {
        "PrivateMilitia"
    } else if !graffiti && rng.below(3) == 0 {
        [
            "Survivalist",
            "Survivalist02",
            "Survivalist03",
            "Survivalist04",
            "Survivalist05",
        ][rng.below(5) as usize]
    } else {
        "Bandit"
    }
}

impl Game {
    fn group_axes(&self, at: At) -> [bool; 2] {
        let map = self.map.as_ref().unwrap();
        let edges = |pos: At| {
            let square = self.site(pos)?;
            map.tiles().corpse_square_edges(
                square
                    .sprites
                    .into_iter()
                    .chain(self.object_rows(pos).iter().map(|o| o.sprite)),
            )
        };
        let (x, y, z) = at;
        let Some(blocked) = edges(at) else {
            return [false; 2];
        };
        let room = map.room_id_at(x, y, z);
        [(x, y - 1, z), (x - 1, y, z)].map(|other| {
            !blocked[usize::from(other.0 != x)]
                && map.room_id_at(other.0, other.1, z) == room
                && edges(other).is_some()
        })
    }

    pub(super) fn leader_square(&self, room: &Room, rng: &mut Rng) -> Option<At> {
        let mut wide = Vec::new();
        let mut narrow = Vec::new();
        for &(a, b, w, h) in &room.rectangles {
            for x in a..a + w {
                for y in b..b + h {
                    let at = (x, y, room.level);
                    if self.services.has_safehouse_at(x, y) {
                        continue;
                    }
                    if self.group_axes(at).contains(&true) {
                        narrow.push(at);
                        if self.corpse_area_clear(at) {
                            wide.push(at);
                        }
                    }
                }
            }
        }
        let choices = if wide.is_empty() || (!narrow.is_empty() && rng.below(4) == 0) {
            narrow
        } else {
            wide
        };
        choices
            .get(rng.below(choices.len() as u32) as usize)
            .copied()
    }

    pub(super) fn story_body_pose(&self, at: At, rng: &mut Rng) -> ([f32; 2], u32) {
        if self.corpse_area_clear(at) {
            ([0., 0.], rng.below(8))
        } else {
            let [north, west] = self.group_axes(at);
            if north && (!west || rng.below(2) == 0) {
                ([0.5, 0.], 2 + 4 * rng.below(2))
            } else {
                ([0., 0.5], 4 * rng.below(2))
            }
        }
    }

    pub(super) fn member(
        &self,
        at: At,
        leader: bool,
        corpse: bool,
        name: &str,
        rng: &mut Rng,
    ) -> Option<Member> {
        let table = &self.live_population.table;
        let female = table.female.iter().any(|n| n == name)
            && (!table.male.iter().any(|n| n == name) || rng.below(2) == 0);
        let outfit = table.id(name, female, nec_game::outfit_table::pick_variant(rng))?;
        let (offset, dir) = if !corpse {
            (
                [
                    rng.below(1000) as f32 / 1000.,
                    rng.below(1000) as f32 / 1000.,
                ],
                rng.below(8),
            )
        } else {
            self.story_body_pose(at, rng)
        };
        Some(Member {
            eating: false,
            meal: None,
            blood: 0,
            hockey: false,
            at,
            outfit,
            leader,
            corpse,
            offset,
            angle: dir as f32 * std::f32::consts::FRAC_PI_4,
        })
    }

    pub(in crate::game) fn survivor_members(
        &self,
        actors: &[(At, &str, Option<u32>)],
        rng: &mut Rng,
    ) -> io::Result<Vec<u8>> {
        let pending: Vec<_> = actors
            .iter()
            .filter_map(|&(at, name, female_chance)| {
                let mut member = self.member(at, false, false, name, rng)?;
                if let Some(chance) = female_chance {
                    let (_, idx, variant) = nec_game::outfit_table::unpack(member.outfit);
                    member.outfit =
                        nec_game::outfit_table::pack(idx, rng.below(100) < chance, variant);
                }
                Some(Placement::Member(member))
            })
            .collect();
        let mut bytes = decision(&pending)?;
        bytes[0] = 0;
        Ok(bytes)
    }

    pub(in crate::game) fn eating_household(
        &self,
        world: &nec_world::WorldMap,
        living: Option<&Room>,
        kitchen: Option<&Room>,
        rng: &mut Rng,
    ) -> io::Result<Option<Vec<u8>>> {
        let Some(first) = living.or(kitchen) else {
            return Ok(None);
        };
        let mut pending = Vec::new();
        world.with_square_reads(|| {
            for room in std::iter::once(first).chain(kitchen.filter(|_| living.is_some())) {
                if !pending.is_empty() && rng.below(3) != 0 {
                    break;
                }
                let Some(at) = self.leader_square(room, rng) else {
                    break;
                };
                let (offset, dir) = self.story_body_pose(at, rng);
                // VirtualZombieManager tries west and then east, with no
                // replacement when the adjacent square or edge is blocked.
                for side in 0..1 + rng.below(2) {
                    let x = at.0 as f32 + offset[0] + if side == 0 { -0.5 } else { 0.5 };
                    let pos = (x.floor() as i32, at.1, at.2);
                    if !crate::game::stashes::encounters::eating_site(self, world, at, pos) {
                        continue;
                    }
                    pending.push(Placement::Member(Member {
                        at: pos,
                        outfit: 0,
                        leader: false,
                        corpse: false,
                        eating: true,
                        meal: None,
                        blood: 0,
                        hockey: false,
                        offset: [x.fract(), offset[1]],
                        angle: if side == 0 { 0. } else { std::f32::consts::PI },
                    }));
                }
                // The recovery queue pops the body before its observers.
                pending.push(Placement::RandomBody {
                    safehouse: false,
                    room_body: true,
                    at,
                    offset,
                    angle: dir as f32 * std::f32::consts::FRAC_PI_4,
                });
            }
        });
        if pending.is_empty() {
            return Ok(None);
        }
        let mut bytes = decision(&pending)?;
        bytes[0] = 0;
        Ok(Some(bytes))
    }

    pub(super) fn plan_group(
        &self,
        id: BuildingId,
        rooms: &[(usize, Room)],
        objects: &BTreeMap<At, Vec<Object>>,
        drops: &HashSet<At>,
        pending: &mut Vec<Placement>,
    ) {
        if self.sandbox.zombies.stock_options().0 == 6 {
            return;
        }
        let rooms: Vec<_> = rooms
            .iter()
            .filter(|(_, r)| !r.name.eq_ignore_ascii_case("emptyoutside"))
            .collect();
        if rooms.len() <= 2 || rooms.iter().map(|(_, r)| area(r)).sum::<i32>() < 100 {
            return;
        }
        let mut rng = self.aperture_rng((id.cell.0, id.cell.1, id.index as i32), 0x6f01);
        if rng.below(100) != 0 {
            return;
        }
        let kids = children::exclusions(self, self.map.as_ref().unwrap(), id);
        let mut room = rooms[rng.below(rooms.len() as u32) as usize];
        for _ in 0..21 {
            if area(&room.1) >= 4 && !kids.contains(&room.0) {
                break;
            }
            room = rooms[rng.below(rooms.len() as u32) as usize];
        }
        let Some(at) = self.leader_square(&room.1, &mut rng) else {
            return;
        };
        let graffiti = rng.below(2) == 0;
        let name = pick_outfit(&mut rng, graffiti);
        let mut corpse = rng.below(2) == 0;
        let Some(leader) = self.member(at, true, corpse, name, &mut rng) else {
            return;
        };
        let mut members = vec![Placement::Member(leader)];
        for (_, room) in rooms {
            if rng.below(100) != 0 {
                continue;
            }
            let free = self.extra_free_tiles(room, objects, drops);
            let Some(&pos) = free.get(rng.below(free.len() as u32) as usize) else {
                continue;
            };
            if !self.corpse_area_clear(pos) {
                continue;
            }
            if rng.below(10) == 0 {
                corpse = rng.below(2) == 0;
            }
            if let Some(other) = self.member(pos, false, corpse, name, &mut rng) {
                members.push(Placement::Member(other));
            }
        }
        // The saved list is consumed from the end. Incidental bodies go first.
        pending.splice(0..0, members.into_iter().rev());
    }

    pub(in crate::game) fn story_group_key(
        &mut self,
        id: BuildingId,
    ) -> Result<ItemRecord, String> {
        let lock =
            nec_game::building_keys::lock_id(self.inventory.store_mut(), id, self.zombie_seed)
                .map_err(|e| e.to_string())?;
        self.inventory
            .mint_building_key(lock, false, None)
            .ok_or_else(|| "missing Base.Key1".into())
    }

    pub(super) fn place_group_member(
        &mut self,
        id: BuildingId,
        member: Member,
        progress: StoreWrite,
    ) -> Result<(), String> {
        let Member {
            eating,
            meal,
            blood,
            hockey,
            at,
            outfit,
            leader,
            corpse,
            offset,
            angle,
        } = member;
        let mut rng = self.aperture_rng(at, 0x6f02);
        if corpse {
            return self
                .place_scene_body(
                    at,
                    false,
                    &mut rng,
                    Some((id, progress)),
                    Some((outfit, offset, angle)),
                )
                .map(drop);
        }
        let mut cursor = self.next_zombie_id;
        let online = self
            .allocate_population_id(&mut cursor, &mut HashSet::new())
            .ok_or("no available story zombie ID")?;
        let mut packet =
            self.live_population
                .zombie_at(&self.sandbox, online, (at.0, at.1), None, &mut rng);
        packet.x = at.0 as f32 + offset[0];
        packet.y = at.1 as f32 + offset[1];
        packet.z = (at.2 != 0).then_some(at.2 as i8);
        // createRealZombieAlways rolls an ordinary key before the group
        // changes its outfit. The leader's separate key is unconditional.
        self.assign_key_before_exploration(&packet, Some(id));
        if eating {
            // NetworkVariables.ZombieState.EatBody. Keep the ordinary outfit.
            // The client owns subsequent AI. No corpse ID goes in the
            // player-target field. Resolve the persisted body before handing
            // off the initial state, including on interrupted placement.
            let x = packet.x + angle.cos() * 0.5;
            let y = packet.y;
            let (cx, cy) = ((x.floor() as i32).div_euclid(8), (y.floor() as i32).div_euclid(8));
            let linked = self.inventory.store().corpses_in_chunk(cx, cy).iter().any(|row| {
                use nec_proto::lifecycle::DeadBody;
                DeadBody::saved_position(&row.appearance) == Ok([x, y, at.2 as f32])
                    && DeadBody::saved_id(&row.appearance).is_ok_and(|(id, kind)| {
                        kind == nec_proto::lifecycle::DEAD_BODY_TYPE && meal.is_none_or(|m| m == id)
                    })
            });
            packet.real_state = linked.then_some(16);
        } else if outfit != 0 {
            packet.outfit_id = outfit;
        }
        packet.dir_angle_rads = angle;
        if blood != 0 || hockey {
            self.ensure_zombie_appearance(online, packet.outfit_id);
            if let Some((_, look)) = self.zombie_appearances.get_mut(&online) {
                if hockey {
                    look.hockey_story_wear(
                        self.sandbox.clothing_degradation,
                        self.inventory.catalog(),
                        &mut rng,
                    );
                } else {
                    look.story_corpse_blood(
                        blood,
                        self.sandbox.clothing_degradation,
                        self.inventory.catalog(),
                        &mut rng,
                    );
                }
            }
        }
        if leader {
            let key = self.story_group_key(id)?;
            self.story_keys.entry(online).or_default().push(key);
        }
        if let Err(e) = self.commit_population_batch(vec![packet], vec![progress]) {
            self.story_keys.remove(&online);
            self.zombie_keys.remove(&online);
            return Err(e.into());
        }
        self.next_zombie_id = cursor;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn setup() -> Game {
        let data = nec_game::GameData::load(&nec_game::find_media_dir().unwrap(), "Muldraugh, KY")
            .unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 17));
        game.set_world(data.world.clone());
        game.set_outfits(data.outfit_items.clone(), data.population.table.clone());
        game.live_population = std::sync::Arc::new(data.population.clone());
        game.sandbox.zombies = nec_game::population::ZombiePopulation::Stock {
            selection: nec_game::population::ZombieCount::Low,
            multiplier: 1.0,
        };
        game.positions.insert(1, (8246., 11568., 0.));
        game
    }
    #[test]
    fn stock_house_group_leader_and_followers() {
        let mut game = setup();
        let world = game.map.clone().unwrap();
        let id = world.building_id_at(8238, 11555, 0).unwrap();
        let rooms = world.building_rooms(id);
        let mut seen = [false; 3];
        world.with_square_reads(|| {
            for seed in 1..=20000 {
                game.set_zombie_seed(seed);
                let mut pending = Vec::new();
                game.plan_group(id, &rooms, &BTreeMap::new(), &HashSet::new(), &mut pending);
                let Some(Placement::Member(m)) = pending.last() else {
                    continue;
                };
                assert!(m.leader);
                let i = if pending.len() > 1 {
                    2
                } else {
                    usize::from(m.corpse)
                };
                if !seen[i] {
                    println!("seed {seed}: {} members, {m:?}", pending.len());
                }
                seen[i] = true;
                let name = |member: &Member| {
                    game.live_population
                        .table
                        .name_at(nec_game::outfit_table::unpack(member.outfit).1 as usize)
                        .unwrap()
                };
                for p in pending.iter().rev().skip(1) {
                    let Placement::Member(other) = p else {
                        panic!()
                    };
                    assert!(!other.leader);
                    assert_eq!(name(other), name(m));
                }
                if seen == [true; 3] {
                    break;
                }
            }
        });
        assert_eq!(seen, [true; 3]);
    }

    #[test]
    fn eating_scene_faces_each_body_and_saves_progress() {
        let mut game = setup();
        let world = game.map.clone().unwrap();
        let id = world.building_id_at(6714, 5491, 0).unwrap();
        let rooms = world.building_rooms(id);
        let room = |name: &str| rooms.iter().find(|(_, r)| r.name == name).map(|p| &p.1);
        let mut seen = [false; 2];
        for seed in 1..50 {
            let bytes = game
                .eating_household(
                    &world,
                    room("livingroom"),
                    room("kitchen"),
                    &mut Rng::new(seed),
                )
                .unwrap()
                .unwrap();
            let pending: Vec<Placement> = serde_json::from_slice(&bytes[1..]).unwrap();
            let mut bodies = vec![];
            for row in pending.iter().rev() {
                match row {
                    Placement::RandomBody {
                        at,
                        offset,
                        room_body,
                        ..
                    } => {
                        assert!(*room_body);
                        bodies.push([at.0 as f32 + offset[0], at.1 as f32 + offset[1]]);
                    }
                    Placement::Member(m) => {
                        let [x, y] = *bodies.last().unwrap();
                        assert!(m.eating);
                        assert_eq!(m.at.0 as f32 + m.offset[0] + m.angle.cos() * 0.5, x);
                        assert_eq!(m.at.1 as f32 + m.offset[1], y);
                    }
                    _ => panic!(),
                }
            }
            if !seen[bodies.len() - 1] && pending.len() > bodies.len() {
                let start = game.next_zombie_id;
                game.finish_story_bodies(id, "eat-test", &bytes).unwrap();
                assert_eq!(game.inventory.store().meta("eat-test"), Some(vec![0]));
                assert_eq!(
                    (game.next_zombie_id - start) as usize,
                    pending.len() - bodies.len()
                );
                for actor in start + 1..=game.next_zombie_id {
                    assert_eq!(game.zombies.packet(actor).unwrap().real_state, Some(16));
                }
                seen[bodies.len() - 1] = true;
                if seen == [true; 2] {
                    break;
                }
            }
        }
        assert_eq!(seen, [true; 2]);
    }

    #[test]
    fn eating_scene_retry_requires_the_original_body() {
        let mut game = setup();
        let world = game.map.clone().unwrap();
        let id = world.building_id_at(6714, 5491, 0).unwrap();
        let at = (6714, 5491, 0);
        let mut rng = Rng::new(192);
        let mut eater = Member::ordinary(at, &mut rng);
        eater.eating = true;
        eater.offset = [0.5, 0.];
        eater.angle = std::f32::consts::PI;
        let original = game.inventory.next_corpse_id().unwrap();
        let body = Placement::RandomBody {
            at, offset: [0., 0.], angle: 0., safehouse: false, room_body: true,
        };
        game.finish_story_bodies(id, "meal", &decision(&[body]).unwrap()).unwrap();
        for (target, linked) in [(original + 1, false), (original, true)] {
            eater.meal = Some(target);
            let retry = decision(&[Placement::Member(eater.clone())]).unwrap();
            game.finish_story_bodies(id, "meal", &retry).unwrap();
            let packet = game.zombies.packet(game.next_zombie_id).unwrap();
            assert_eq!(packet.real_state == Some(16), linked);
        }
    }

    #[test]
    fn living_leader_keeps_extra_key_through_restore_and_death() {
        let mut game = setup();
        game.set_zombie_seed(352);
        let world = game.map.clone().unwrap();
        let id = world.building_id_at(8238, 11555, 0).unwrap();
        let rooms = world.building_rooms(id);
        let mut pending = Vec::new();
        game.plan_group(id, &rooms, &BTreeMap::new(), &HashSet::new(), &mut pending);
        assert!(pending.len() >= 2);
        let marker = "story:trashed:32:45:5";
        let bytes = decision(&pending).unwrap();
        game.finish_story_bodies(id, marker, &bytes).unwrap();
        game.prepare_trashed_building(id, (8238, 11555, 0)).unwrap();
        assert_eq!(game.story_keys.len(), 1);
        let (&leader, key) = game.story_keys.iter().next().unwrap();
        let key = key[0].clone();
        let lock = nec_game::building_keys::lock_id(game.inventory.store_mut(), id, 352).unwrap();
        assert_eq!(key.key().unwrap().key_id, lock);
        let ordinary = game.inventory.mint_building_key(lock, false, None).unwrap();
        game.zombie_keys.insert(leader, ordinary.clone());
        game.save_ordinary_zombie(leader).unwrap();
        let mut restored = Game::new(game.inventory);
        restored.set_world(world);
        restored.load_ordinary_zombies().unwrap();
        let (&actor, restored_key) = restored.story_keys.iter().next().unwrap();
        assert_eq!(restored_key, &[key.clone()]);
        assert_eq!(restored.zombie_keys[&actor], ordinary);
        let pkt = restored.zombies.packet(actor).unwrap();
        let pos = (pkt.x, pkt.y, pkt.z.unwrap_or(0));
        let corpse = restored.inventory.next_corpse_id().unwrap();
        restored.zombie_died(actor, pos, 1, 0.);
        let (_, contents, _) = restored
            .inventory
            .corpse_at(
                pos.0 as i32,
                pos.1 as i32,
                i32::from(pos.2),
                (corpse, nec_proto::lifecycle::DEAD_BODY_TYPE),
            )
            .unwrap();
        for item in [ordinary, key] {
            assert_eq!(contents.items.iter().filter(|v| **v == item).count(), 1);
        }
        assert!(restored.story_keys.is_empty());
    }

    #[test]
    fn directly_created_body_does_not_run_on_killed_loot() {
        let mut game = setup();
        game.set_zombie_seed(248);
        let world = game.map.clone().unwrap();
        let id = world.building_id_at(8238, 11555, 0).unwrap();
        let rooms = world.building_rooms(id);
        let mut pending = Vec::new();
        game.plan_group(id, &rooms, &BTreeMap::new(), &HashSet::new(), &mut pending);
        let Placement::Member(leader) = &pending[0] else {
            panic!()
        };
        assert!(leader.corpse && leader.leader);
        let (x, y, z) = leader.at;
        let corpse = game.inventory.next_corpse_id().unwrap();
        game.finish_story_bodies(id, "story:trashed:32:45:5", &decision(&pending).unwrap())
            .unwrap();
        let (_, contents, _) = game
            .inventory
            .corpse_at(x, y, z, (corpse, nec_proto::lifecycle::DEAD_BODY_TYPE))
            .unwrap();
        assert!(contents.items.is_empty());
        assert!(game.story_keys.is_empty());
        game.sandbox.zombies = nec_game::population::ZombiePopulation::Stock {
            selection: nec_game::population::ZombieCount::None,
            multiplier: 1.0,
        };
        pending.clear();
        game.plan_group(id, &rooms, &BTreeMap::new(), &HashSet::new(), &mut pending);
        assert!(pending.is_empty());
    }
}
