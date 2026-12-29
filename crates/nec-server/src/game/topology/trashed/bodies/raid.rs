use super::*;
use crate::game::stashes::encounters::actor_sites;
use nec_game::loot::Rng;
use nec_world::{BuildingId, Room, WorldMap};

impl Game {
    pub(in crate::game) fn raid_plan(
        &mut self,
        world: &WorldMap,
        id: BuildingId,
        rooms: &[(usize, Room)],
        rng: &mut Rng,
    ) -> io::Result<Vec<u8>> {
        let site = if rng.below(2) == 0 {
            self.fire_vehicle_site(world, id)?
        } else {
            None
        };
        let kids = self.child_rooms(world, id);
        let all: Vec<_> = rooms
            .iter()
            .filter(|(_, r)| r.name != "emptyoutside")
            .collect();
        let fallback = |no_kids: bool, rng: &mut Rng| {
            let mut row = all[rng.below(all.len() as u32) as usize];
            for _ in 0..21 {
                if (!no_kids || !kids.contains(&row.0))
                    && row
                        .1
                        .rectangles
                        .iter()
                        .map(|&(_, _, w, h)| w * h)
                        .sum::<i32>()
                        >= 6
                {
                    break;
                }
                row = all[rng.below(all.len() as u32) as usize];
            }
            &row.1
        };
        let find = |name: &str| all.iter().find(|(_, r)| r.name == name).map(|row| &row.1);
        let first = find("livingroom").or_else(|| find("kitchen"));
        let mut pending = vec![];
        let mut actors = vec![];
        if !all.is_empty() && self.sandbox.zombies.stock_options().0 != 6 {
            let groups = if all.len() > 5 {
                2 + (all.len() / 10).min(10)
            } else {
                1
            };
            world.with_square_reads(|| {
                for group in 0..groups {
                    let room = if group == 0 {
                        first.unwrap_or_else(|| fallback(false, rng))
                    } else {
                        fallback(true, rng)
                    };
                    let sites = actor_sites(self, world, room).0;
                    for _ in 0..2 + rng.below(2) {
                        if let Some(at) = sites.get(rng.below(sites.len() as u32) as usize) {
                            actors.push(*at);
                        }
                    }
                    // Stock reads zombies.get(0) here. addZombies never
                    // inserts nulls. An empty first group cannot transfer
                    // the van key to another group or spawn more bodies.
                    if group == 0 && actors.is_empty() {
                        break;
                    }
                    let room = if group == 0 {
                        first
                    } else {
                        Some(fallback(group > 1, rng))
                    };
                    if let Some(room) = room {
                        for _ in 0..2 + rng.below(2) {
                            if let Some(at) = self.leader_square(room, rng) {
                                let (offset, dir) = self.story_body_pose(at, rng);
                                pending.push(Placement::RandomBody {
                                    at,
                                    offset,
                                    angle: dir as f32 * std::f32::consts::FRAC_PI_4,
                                    safehouse: false,
                                    room_body: false,
                                });
                            }
                        }
                    }
                }
            });
        }
        pending.push(Placement::Raiders {
            raid_seed: rng.next_u64(),
            site,
            actors,
            militia: rng.below(3) == 0,
        });
        pending.push(Placement::RaidLoot {
            raid_loot: rng.next_u64(),
        });
        let mut bytes = decision(&pending)?;
        bytes[0] = 0;
        Ok(bytes)
    }
}
