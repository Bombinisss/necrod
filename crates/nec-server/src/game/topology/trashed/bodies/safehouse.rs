//! RBSafehouse uses the first room's area for count, then redraws the room after each actor.
use super::*;
use crate::game::stashes::encounters::actor_sites;
use nec_game::loot::Rng;
use nec_proto::zombie::ZombiePacket;
use nec_world::{Room, WorldMap};

fn area(room: &Room) -> i32 {
    room.rectangles.iter().map(|&(_, _, w, h)| w * h).sum()
}

fn choose<'a>(rooms: &[&'a Room], rng: &mut Rng) -> &'a Room {
    let mut room = rooms[rng.below(rooms.len() as u32) as usize];
    for _ in 0..21 {
        if area(room) >= 6 {
            break;
        }
        room = rooms[rng.below(rooms.len() as u32) as usize];
    }
    room
}

fn count(size: i32, selection: u8, rng: &mut Rng) -> u32 {
    let max = (size / 2
        + match selection {
            1 => 4,
            2 => 3,
            3 => 2,
            5 => -4,
            _ => 0,
        })
    .clamp(2, 8);
    2 + rng.below((max - 2) as u32)
}

impl Game {
    pub(in crate::game) fn safehouse_occupants(
        &self,
        world: &WorldMap,
        all: &[(usize, Room)],
        mean: bool,
        rng: &mut Rng,
    ) -> io::Result<(Vec<ZombiePacket>, i16, Vec<u8>)> {
        let selection = self.sandbox.zombies.stock_options().0;
        let mut packets = Vec::new();
        let mut cursor = self.next_zombie_id;
        let mut ids = HashSet::new();
        let rooms: Vec<_> = all
            .iter()
            .map(|(_, room)| room)
            .filter(|r| !r.name.eq_ignore_ascii_case("emptyoutside"))
            .collect();
        if selection == 6 || rooms.is_empty() {
            return Ok((packets, cursor, vec![0]));
        }
        let bandits = mean && rng.below(2) != 0;
        for extra in [false, true] {
            if extra && rng.below(5) != 0 {
                break;
            }
            let outfit = if bandits {
                Some("Bandit")
            } else if extra {
                Some(
                    [
                        "Survivalist",
                        "Survivalist02",
                        "Survivalist03",
                        "Survivalist04",
                        "Survivalist05",
                    ][rng.below(5) as usize],
                )
            } else if rng.below(2) == 0 {
                Some("Evacuee")
            } else {
                None
            };
            let mut room = choose(&rooms, rng);
            let total = if extra {
                1
            } else {
                count(area(room), selection, rng)
            };
            for _ in 0..total {
                let sites = actor_sites(self, world, room).0;
                let Some(&(x, y, z)) = sites.get(rng.below(sites.len() as u32) as usize) else {
                    break;
                };
                let online = self
                    .allocate_population_id(&mut cursor, &mut ids)
                    .ok_or_else(|| io::Error::other("no safehouse actor slot"))?;
                let mut packet = self.live_population.zombie_at(
                    &self.sandbox,
                    online,
                    (x, y),
                    Some(&room.name),
                    rng,
                );
                packet.x = x as f32 + (2 + rng.below(6)) as f32 / 10.;
                packet.y = y as f32 + (2 + rng.below(6)) as f32 / 10.;
                packet.z = (z != 0).then_some(z as i8);
                packet.dir_angle_rads = rng.below(8) as f32 * std::f32::consts::FRAC_PI_4;
                if let Some(name) = outfit {
                    let female = nec_game::outfit_table::unpack(packet.outfit_id).0;
                    packet.outfit_id = self
                        .live_population
                        .table
                        .id(name, female, nec_game::outfit_table::pick_variant(rng))
                        .ok_or_else(|| {
                            io::Error::other(format!("unknown safehouse outfit {name}"))
                        })?;
                }
                packets.push(packet);
                room = choose(&rooms, rng);
            }
        }
        let mut pending = Vec::new();
        if let Some(room) = ["livingroom", "kitchen"]
            .into_iter()
            .find_map(|name| rooms.iter().find(|r| r.name == name))
        {
            for _ in 0..2 {
                if rng.below(100) > 60 {
                    continue;
                }
                if let Some(at) = self.leader_square(room, rng) {
                    let (offset, dir) = self.story_body_pose(at, rng);
                    pending.push(Placement::RandomBody {
                        room_body: false,
                        safehouse: true,
                        at,
                        offset,
                        angle: dir as f32 * std::f32::consts::FRAC_PI_4,
                    });
                }
            }
        }
        let mut bytes = decision(&pending)?;
        bytes[0] = 0;
        Ok((packets, cursor, bytes))
    }
}
