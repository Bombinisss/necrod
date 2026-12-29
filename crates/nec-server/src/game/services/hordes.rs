use super::Game;
mod corpses;
mod removal;
use nec_game::{loot::Rng, outfit_table::pick_variant};
use nec_proto::zombie::HEALTH_SCALE;

const SUCCESS: &str = "Horde spawned.";
const HELP: &str = "Use /createhorde count [username] or /createhorde2 -count n -x x -y y -z z";

#[derive(Default)]
struct Horde {
    center: (i32, i32, i32),
    count: i32,
    radius: i32,
    outfit: Option<String>,
    health: Option<f32>,
    flags: i16,
    knocked_down: bool,
    ragdoll: bool,
    height: f32,
}

impl Horde {
    fn options(args: &[String]) -> Result<Self, String> {
        let mut h = Self {
            center: (-1, -1, -1),
            count: 1,
            health: Some(1.0),
            flags: 1 << 1,
            ..Self::default()
        };
        for pair in args.chunks_exact(2) {
            let key = pair[0].as_str();
            let value = pair[1].as_str();
            let int = || value.parse::<i32>().unwrap_or(-1);
            let enabled = value != "false";
            match key {
                "-count" => h.count = int().clamp(1, 500),
                "-radius" => h.radius = int().max(0),
                "-x" => h.center.0 = int(),
                "-y" => h.center.1 = int(),
                "-z" => h.center.2 = int(),
                "-outfit" => h.outfit = (!value.trim().is_empty()).then(|| value.to_owned()),
                "-health" => {
                    let health = value.parse::<f32>().map_err(|_| HELP)?;
                    if !health.is_finite()
                        || (health > 0.0
                            && !(1.0..=i16::MAX as f32).contains(&(health * HEALTH_SCALE)))
                    {
                        return Err("Unsupported zombie health".into());
                    }
                    h.health = Some(health)
                }
                // Stock calls setGodMod, but a dedicated-server zombie has
                // no player role granting ToggleGodModHimself.
                "-isInvulnerable" => {}
                "-knockedDown" => h.knocked_down = enabled,
                "-isRagdolling" => h.ragdoll = enabled,
                "-heightOffset" => h.height = value.parse::<f32>().map_err(|_| HELP)?,
                _ => {
                    // NetworkZombieVariables.Flag ordinals, not packet update bits.
                    let mask = match key {
                        "-crawler" => (1 << 3) | (1 << 8),
                        "-isFallOnFront" => 1 << 12,
                        "-isFakeDead" => 1,
                        "-isSitting" => 1 << 4,
                        "-isRecordingAnims" => 1 << 13,
                        "-isUseless" => 1 << 7,
                        "-onFire" => 1 << 6,
                        _ => return Err(HELP.into()),
                    };
                    if enabled {
                        h.flags |= mask
                    } else {
                        h.flags &= !mask
                    }
                }
            }
        }
        if h.flags & (1 << 3) == 0 {
            h.flags |= 1 << 10
        }
        h.level()?;
        Ok(h)
    }

    fn level(&self) -> Result<i8, String> {
        let level = (self.center.2 as f32 + self.height).floor();
        if !(-32.0..32.0).contains(&level) {
            return Err("invalid location".into());
        }
        Ok(level as i8)
    }
}

impl Game {
    pub(in crate::game) fn horde_command(
        &mut self,
        caller: Option<i16>,
        line: &str,
    ) -> Option<String> {
        let line = line.trim().trim_start_matches('/');
        let verb = line.split_whitespace().next()?;
        let explicit = verb.eq_ignore_ascii_case("createhorde2");
        let removal = verb.eq_ignore_ascii_case("removezombies");
        let subsystem = verb.eq_ignore_ascii_case("remove");
        if !subsystem && !removal && !explicit && !verb.eq_ignore_ascii_case("createhorde") {
            return None;
        }
        if let Some(id) = caller {
            let capability = if subsystem {
                "AnimalCheats"
            } else if removal {
                "ManipulateZombie"
            } else {
                "CreateHorde"
            };
            if !self.has_capability(id, capability) {
                let name = &self.services.online.get(&id)?.username;
                let command = if line.len() > 4096 { verb } else { line };
                return Some(format!(
                    "Player \"{name}\" has not right to execute \"{command}\" command"
                ));
            }
        }
        let words = nec_game::commands::split_words(line);
        if subsystem {
            return Some(self.remove_subsystem(caller, &words[1..]));
        }
        if removal {
            return Some(self.remove_zombies_command(caller, &words[1..]));
        }
        let h = if explicit {
            match Horde::options(&words[1..]) {
                Ok(h) => h,
                Err(msg) => return Some(msg),
            }
        } else {
            let Some(count) = words.get(1).and_then(|s| s.parse::<u32>().ok()) else {
                return Some(HELP.into());
            };
            if words.len() > 3 {
                return Some(HELP.into());
            }
            let target = match words.get(2) {
                Some(name) => match self.service_player(name) {
                    Some(id) => id,
                    None => return Some(format!("User \"{name}\" not found")),
                },
                None => match caller {
                    Some(id) => id,
                    None => return Some("Specify a player to create the horde near to.".into()),
                },
            };
            let Some(&(x, y, z)) = self.positions.get(&target) else {
                return Some("invalid location".into());
            };
            Horde {
                center: (x.floor() as i32, y.floor() as i32, z as i32),
                count: count.min(500) as i32,
                radius: 10,
                flags: 1 << 10, // IsoZombie starts with IsCanWalk set.
                ..Default::default()
            }
        };
        let rng = Rng::new(u64::from(self.spawn_roll()));
        Some(self.spawn_horde(h, rng).unwrap_or_else(|msg| msg))
    }

    fn spawn_horde(&mut self, h: Horde, mut rng: Rng) -> Result<String, String> {
        let (x, y, z) = h.center;
        let level = h.level()?;
        let connections = self.zombie_connections();
        let loaded = |x: i32, y: i32| {
            connections
                .iter()
                .any(|c| c.in_range_of(x as f32, y as f32))
        };
        if i8::try_from(z).is_err() || !loaded(x, y) || self.site(h.center).is_none() {
            return Err("invalid location".into());
        }
        let table = &self.live_population.table;
        let outfit = if let Some(name) = h.outfit {
            let male = table.male.binary_search(&name).is_ok();
            let female = table.female.binary_search(&name).is_ok();
            if !male && !female {
                return Err(format!("invalid outfit {name}"));
            }
            Some((name, male, female))
        } else {
            None
        };
        if self.sandbox.zombies.stock_options().0 == 6 {
            return Ok(SUCCESS.into());
        }
        let mut cursor = self.next_zombie_id;
        let mut reserved = Default::default();
        let mut packets = Vec::new();
        for _ in 0..h.count {
            let mut offset =
                || (i64::from(rng.below(h.radius as u32 * 2 + 1)) - i64::from(h.radius)) as i32;
            let (x, y) = (x.saturating_add(offset()), y.saturating_add(offset()));
            if !loaded(x, y) {
                continue;
            }
            let Some(square) = self.site((x, y, z)) else {
                continue;
            };
            if h.health.is_some_and(|health| health <= 0.0) {
                let Some((bx, by, count)) = self.horde_corpse(x, y, &mut rng)? else {
                    continue;
                };
                // VirtualZombieManager.createEatingZombies tries west, east,
                // then north. All three are inside the checked 2x2 footprint.
                // The server's meal target is absent from ZombiePacket. The
                // owning client starts idle and takes over movement normally.
                use std::f32::consts::{FRAC_PI_2, PI};
                for (dx, dy, angle) in [(-0.5, 0., 0.), (0.5, 0., -PI), (0., -0.5, FRAC_PI_2)]
                    .into_iter().take(count as usize)
                {
                    let (px, py) = (bx as f32 + dx, by as f32 + dy);
                    let at = (px.floor() as i32, py.floor() as i32, 0);
                    if self.vehicle_blocks_feeding_path([bx as f32, by as f32], [px, py]) {
                        continue;
                    }
                    let Some(site) = self.site(at) else { continue };
                    let Some(id) = self.allocate_population_id(&mut cursor, &mut reserved) else {
                        break;
                    };
                    let mut packet = self.live_population.zombie_at(
                        &self.sandbox, id, (at.0, at.1), site.room.as_deref(), &mut rng,
                    );
                    packet.x = px;
                    packet.y = py;
                    packet.dir_angle_rads = angle;
                    let lunger = self.sandbox.speed != 3 && rng.below(3) == 0;
                    packet.boolean_variables = Some((1 << 10) | (i16::from(lunger) << 1));
                    packets.push(packet);
                }
                continue;
            }
            let id = self
                .allocate_population_id(&mut cursor, &mut reserved)
                .ok_or("Zombie limit reached")?;
            let mut packet = self.live_population.zombie_at(
                &self.sandbox,
                id,
                (x, y),
                square.room.as_deref(),
                &mut rng,
            );
            // VirtualZombieManager distributes spawns across the chosen square.
            packet.x = x as f32 + rng.below(1000) as f32 / 1000.0;
            packet.y = y as f32 + rng.below(1000) as f32 / 1000.0;
            packet.z = (level != 0).then_some(level);
            packet.boolean_variables = Some(h.flags);
            if let Some((name, male, female)) = &outfit {
                let female = *female && (!*male || rng.below(2) == 1);
                packet.outfit_id = self
                    .live_population
                    .table
                    .id(name, female, pick_variant(&mut rng))
                    .ok_or("invalid outfit")?;
            }
            if let Some(health) = h.health {
                packet.health = (health * HEALTH_SCALE) as i16;
            }
            packets.push(packet);
        }
        if !packets.is_empty() {
            for packet in &packets {
                self.assign_zombie_key(packet);
            }
            self.commit_population_batch(packets, vec![])?;
            // These are instance flags only. The dedicated server stays
            // idle and sends neither a floor transition nor a ragdoll pose.
            if h.health.is_none_or(|health| health > 0.0) {
                for id in reserved {
                    if let Some(state) = self.zombies.zombie_mut(id) {
                        state.knocked_down = h.knocked_down || h.ragdoll || h.flags & (1 << 3) != 0;
                        state.use_physics_hit_reaction = h.ragdoll;
                    }
                }
            }
            self.next_zombie_id = cursor;
        }
        Ok(SUCCESS.into())
    }
}

#[test]
fn horde_zero_health_selects_chunk_corpses_with_only_ordinary_feeding_neighbors() {
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let mut game = Game::new(nec_game::fixtures::World::new().inventory);
    game.set_world(std::sync::Arc::new(
        nec_game::WorldMap::open(&media, "Muldraugh, KY").unwrap(),
    ));
    game.sandbox.population_timing.uniform_distribution = true;
    game.positions.insert(1, (10640.5, 9463.5, 0.0));
    let args = nec_game::commands::split_words(
        "-x 10636 -y 9468 -z 0 -count 150 -health 0 -isInvulnerable true -crawler true",
    );
    for selection in [0, 1] {
        game.sandbox.zombies = nec_game::population::ZombiePopulation::Legacy(selection);
        let command = Horde::options(&args).unwrap();
        assert_eq!(game.spawn_horde(command, Rng::new(2026)).unwrap(), SUCCESS);
        let bodies = game.inventory.corpses_in_chunk(10636 / 8, 9468 / 8);
        assert_eq!(bodies.is_empty(), selection == 0);
        assert_eq!(game.zombies.is_empty(), selection == 0);
        for id in game.zombies.ordinary_ids() {
            let packet = game.zombies.packet(id).unwrap();
            assert!(packet.health > 0 && !game.zombies.zombie(id).unwrap().knocked_down);
            assert!(matches!(packet.boolean_variables, Some(1024 | 1026)));
            assert_eq!(packet.real_state, None);
            let x = packet.x + 0.5 * packet.dir_angle_rads.cos();
            let y = packet.y + 0.5 * packet.dir_angle_rads.sin();
            assert_eq!((x.fract(), y.fract()), (0., 0.));
            assert!(game.inventory.corpses_on(x as i32, y as i32, 0) > 0);
        }
    }
    let count = game.zombies.len();
    let mut restored = Game::new(game.inventory);
    assert_eq!(restored.restore_ordinary_zombies(), Ok(count));
}

#[test]
fn explicit_horde_clamps_counts_and_preserves_walking_and_crawler_flags() {
    let parse = |args: &str| Horde::options(&nec_game::commands::split_words(args));
    let idle = parse("-count 501 -isUseless true").unwrap();
    assert_eq!(idle.count, 500);
    assert_eq!(idle.flags, 2 | 128 | 1024);
    let crawler = parse("-count -3 -crawler true -health 0.5").unwrap();
    assert_eq!(crawler.count, 1);
    assert_eq!(crawler.flags, 2 | 8 | 256);
    assert_eq!(crawler.health, Some(0.5));
    assert!(parse("-health NaN").is_err());
    assert!(parse("-unknown true").is_err());
    let h = parse("-z 0 -heightOffset 1.25 -isInvulnerable true -knockedDown true").unwrap();
    assert_eq!(h.level().unwrap(), 1);
    assert!(h.knocked_down && !h.ragdoll);
    assert_eq!(h.flags, 1026);
    assert!(parse("-heightOffset NaN").is_err());
    assert_eq!(
        parse("-z 0 -heightOffset -0.5").unwrap().level().unwrap(),
        -1
    );
}
