use nec_game::condition::Activity;
use std::collections::HashSet;

use super::Game;
use crate::game::topology::{position_square, VisionSquares};

const PANIC_DISTANCE: f32 = 7.0;
const FAKE_DEAD: i16 = 1 << 0;
const GRAPPLE_ONLY: i16 = 1 << 9;
const SIGHT_BOX: i32 = 48;
const MEMORY_SCANS: u16 = 1_000;

#[derive(Default)]
pub(in crate::game) struct ZombieSight {
    count: u32,
    remembered: HashSet<u64>,
    scans_until_clear: u16,
}

impl Game {
    pub(super) fn sample_zombie_sight(
        &mut self,
        player: i16,
        activity: Activity,
        sight_distance: Option<f32>,
        vision: &mut VisionSquares,
    ) -> u32 {
        let mut sight = self.zombie_sight.remove(&player).unwrap_or_default();
        let (count, spotted) = sight_distance
            .filter(|_| !matches!(activity, Activity::Asleep))
            .map_or((0, false), |distance| {
                self.scan_visible_zombies(player, distance, &mut sight.remembered, vision)
            });
        if !spotted && sight.scans_until_clear == 0 {
            sight.remembered.clear();
            sight.scans_until_clear = MEMORY_SCANS;
        } else {
            sight.scans_until_clear = sight.scans_until_clear.saturating_sub(1);
        }
        let increase = count.saturating_sub(sight.count);
        sight.count = count;
        self.zombie_sight.insert(player, sight);
        increase
    }

    fn scan_visible_zombies(
        &self,
        player: i16,
        distance: f32,
        remembered: &mut HashSet<u64>,
        vision: &mut VisionSquares,
    ) -> (u32, bool) {
        let Some([x, y, z]) = self
            .seated_position(player)
            .or_else(|| self.positions.get(&player).map(|&(x, y, z)| [x, y, z]))
        else {
            return (0, false);
        };
        let (Some(map), Some(source)) = (&self.map, position_square([x, y, z])) else {
            return (0, false);
        };
        // A 96-square sight box can span at most 13 chunks per axis.
        vision.begin_viewer(((2 * SIGHT_BOX / 8 + 1) as usize).pow(2));
        let room = map.room_id_at(source.0, source.1, source.2);
        let radius = distance.min(SIGHT_BOX as f32 * std::f32::consts::SQRT_2);
        let mut candidates: Vec<_> = self
            .zombies
            .near(x, y, radius)
            .into_iter()
            .filter_map(|(id, zx, zy)| {
                let zombie = self.zombies.packet(id)?;
                let zz = f32::from(zombie.z.unwrap_or_default());
                let flags = zombie.boolean_variables.unwrap_or_default();
                let horizontal = (zx - x).hypot(zy - y);
                let target = position_square([zx, zy, zz])?;
                if zombie.health <= 0
                    || flags & GRAPPLE_ONLY != 0
                    || !(-SIGHT_BOX..SIGHT_BOX).contains(&(target.0 - source.0))
                    || !(-SIGHT_BOX..SIGHT_BOX).contains(&(target.1 - source.1))
                    || horizontal.hypot(zz - z) >= distance
                {
                    return None;
                }
                Some((self.zombies.incarnation(id)?, target, horizontal, zz, flags))
            })
            .collect();
        // Stock walks the cell's object list. Incarnations preserve our insertion order
        // even after the protocol reuses an online ID.
        candidates.sort_unstable_by_key(|candidate| candidate.0);
        let mut count = 0;
        let mut spotted = false;
        for (identity, target, horizontal, zz, flags) in candidates {
            if !vision.sight(self, source, target) {
                continue;
            }
            spotted = true;
            if horizontal < PANIC_DISTANCE
                && zz >= z - 1.0
                && flags & FAKE_DEAD == 0
                && map.room_id_at(target.0, target.1, target.2) == room
            {
                count += 1;
            }
            let surprise_distance = if count > 4 { PANIC_DISTANCE } else { 4.0 };
            if remembered.insert(identity) && target.2 == source.2 && horizontal < surprise_distance
            {
                count += 2;
            }
        }
        (count, spotted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_proto::zombie::ZombiePacket;

    #[test]
    fn panic_counts_new_living_zombies_in_view_once() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        game.positions.insert(1, (10746.5, 9406.5, 0.0));

        for (id, x, flags) in [
            (1, 10751.5, 0),
            (2, 10752.5, FAKE_DEAD),
            (3, 10752.5, GRAPPLE_ONLY),
            (4, 10753.5, 0),
        ] {
            let mut packet = ZombiePacket::new(id, x, 9406.5);
            packet.health = 1000;
            packet.boolean_variables = Some(flags);
            game.zombies.insert(packet);
        }

        game.positions.insert(2, game.positions[&1]);
        let mut vision = VisionSquares::default();
        assert_eq!(game.sample_zombie_sight(1, Activity::Rest, Some(4.0), &mut vision), 0);
        assert_eq!(game.sample_zombie_sight(1, Activity::Rest, Some(30.0), &mut vision), 1);
        assert_eq!(game.sample_zombie_sight(2, Activity::Rest, Some(30.0), &mut vision), 1);
        assert_eq!(game.sample_zombie_sight(2, Activity::Rest, Some(30.0), &mut vision), 0);
        let sample = |game: &mut Game, activity, distance| {
            game.sample_zombie_sight(1, activity, Some(distance), &mut VisionSquares::default())
        };
        assert_eq!(sample(&mut game, Activity::Rest, 30.0), 0);
        assert_eq!(sample(&mut game, Activity::Asleep, 30.0), 0);
        assert_eq!(sample(&mut game, Activity::Rest, 30.0), 1);
        game.zombies.remove(1, &[]);
        assert_eq!(sample(&mut game, Activity::Rest, 30.0), 0);
        assert_eq!(game.zombie_sight[&1].count, 0);

        let mut close = ZombiePacket::new(1, 10748.5, 9406.5);
        close.health = 1000;
        game.zombies.insert(close.clone());
        assert_eq!(sample(&mut game, Activity::Rest, 30.0), 3);
        assert_eq!(sample(&mut game, Activity::Rest, 30.0), 0);
        assert_eq!(sample(&mut game, Activity::Asleep, 30.0), 0);
        assert_eq!(sample(&mut game, Activity::Rest, 30.0), 1);
        game.zombies.insert(close);
        assert_eq!(sample(&mut game, Activity::Rest, 30.0), 2);

        game.zombie_sight.get_mut(&1).unwrap().scans_until_clear = 0;
        assert_eq!(sample(&mut game, Activity::Rest, 30.0), 0);
        assert!(!game.zombie_sight[&1].remembered.is_empty());
        assert_eq!(sample(&mut game, Activity::Rest, 1.0), 0);
        assert!(game.zombie_sight[&1].remembered.is_empty());
        assert_eq!(game.zombie_sight[&1].scans_until_clear, MEMORY_SCANS);
        assert_eq!(sample(&mut game, Activity::Rest, 30.0), 3);
    }
}
