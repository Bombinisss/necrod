use super::{At, Game, Plot};

const SAMPLES_PER_DAY: usize = 24 * 6;

#[derive(Clone, Copy)]
pub(super) struct MoistureStep {
    tick: i64,
    liquid_rain: Option<f32>,
    sunny: bool,
    decay_periods: i32,
    winter: bool,
}

pub(super) fn moisture_tick(age: f64) -> i64 {
    (age * 6.0).floor() as i64
}

pub(super) fn decay_hours(resilience: u8) -> i32 {
    [12, 8, 5, 3, 2][usize::from(resilience.clamp(1, 5) - 1)]
}

impl Game {
    pub(super) fn remember_moisture_boundary(&mut self, tick: i64, hour: i32) {
        let (liquid_rain, sunny) = self.farm_weather();
        let period = decay_hours(self.farming.rules.resilience);
        // A shorter live interval takes effect on the next hourly check.
        // Old elapsed hours can trigger one decay, never a backlog of decays.
        let hours = hour.saturating_sub(self.farming.hour).max(0);
        let mut elapsed = self.farming.water_elapsed;
        let mut decay_periods = 0;
        if hours > 0 {
            elapsed = elapsed.min(period - 1).saturating_add(hours);
            decay_periods = elapsed / period;
            self.farming.water_elapsed = elapsed % period;
        }
        if self.farming.weather_steps.len() == SAMPLES_PER_DAY {
            self.farming.weather_steps.remove(0);
        }
        self.farming.weather_steps.push(MoistureStep {
            tick,
            liquid_rain,
            sunny,
            decay_periods,
            winter: self.plant_season() == 5,
        });
    }

    pub(super) fn farm_square_conditions(&self, at: At) -> Option<(bool, bool)> {
        let chunk = self.map.as_ref()?.chunk(at.0.div_euclid(8), at.1.div_euclid(8))?;
        self.conditions_in_chunk(at, &chunk).map(|(conditions, _, _)| conditions)
    }

    pub(super) fn conditions_in_chunk(&self, at: At, chunk: &nec_world::Chunk) -> Option<((bool, bool), usize, bool)> {
        let site = self.site_in_chunk(chunk, at)?;
        let tiles = self.map.as_ref()?.tiles();
        let objects = self.object_rows(at);
        let weeds = site
            .sprites
            .iter()
            .copied()
            .chain(objects.iter().map(|row| row.sprite))
            .any(|sprite| tiles.is_farm_weed(sprite));
        // IsoChunk marks every level below a rain blocker as covered,
        // including empty space between a canopy and the plot.
        let roof = chunk.squares.iter().any(|sq| {
            sq.x == site.x && sq.y == site.y && sq.z > at.2 && sq.z > 0
                && sq.sprites.iter().any(|&sprite| tiles.blocks_rain(sprite))
        }) || self.built_roof_above((at.0, at.1, at.2.max(0)));
        let greenhouse = site.room.as_deref().is_some_and(|room| room.to_ascii_lowercase().contains("greenhouse"));
        Some(((site.room.is_none() && !roof, weeds), site.sprites.len(), greenhouse))
    }

    /// Replay only boundaries sampled by this server and not yet committed for this plot.
    pub(super) fn advance_farm_moisture(&self, site: Option<(bool, bool)>, next: &mut Plot, crop: Option<&super::Crop>) -> bool {
        let cursor = next
            .moisture_tick
            .unwrap_or_else(|| moisture_tick(next.last_update));
        let steps = self
            .farming
            .weather_steps
            .iter()
            .filter(|step| step.tick > cursor);
        let before = (next.exterior, next.weeds);
        let mut applied = false;
        for &step in steps {
            if let Some(crop) = crop {
                let needed = next.water_needed(crop);
                step.apply(next, site, needed);
                next.moisture_tick = Some(step.tick);
                applied = true;
            } else if let Some((exterior, weeds)) = site {
                next.exterior = exterior;
                next.weeds = weeds;
            }
        }
        applied || before != (next.exterior, next.weeds)
    }
}

impl MoistureStep {
    fn apply(self, plot: &mut Plot, site: Option<(bool, bool)>, needed: i32) {
        let factor = |weeds| if weeds { 2.0 } else { 1.0 };
        // lowerWaterLvlAndUpDisease shares one counter. Use the water
        // after each loss and before this tick's rain. Bound clock jumps.
        for _ in 0..self.decay_periods.min(120) {
            let water = factor(plot.weeds) + (plot.pests[2] / 10.0).floor();
            plot.moisture = (plot.moisture - water).clamp(0.0, 100.0);
            let dry = super::water_delay(needed as f32, plot.moisture) < 0.0;
            let winter = self.winter && plot.exterior;
            let normal = if dry { 1.0 } else { 0.5 };
            for (pest, level) in plot.pests.iter_mut().enumerate() {
                if *level > 0.0 {
                    let change = match pest {
                        0 => normal,
                        1 if dry || winter => -2.0,
                        1 => 1.0,
                        _ if winter => -2.0,
                        _ => normal,
                    };
                    *level = (*level + change).clamp(0.0, 100.0);
                }
            }
        }
        if self.decay_periods > 120 {
            plot.moisture = 0.0;
        }
        if let Some((exterior, weeds)) = site {
            plot.exterior = exterior;
            plot.weeds = weeds;
        }
        if let Some(rain) = self.liquid_rain.filter(|_| plot.exterior) {
            plot.moisture += 30.0 * rain / factor(plot.weeds);
            plot.last_water = self.tick.div_euclid(6) as f64;
        } else if self.sunny {
            plot.moisture -= 0.1 * factor(plot.weeds);
        }
        plot.moisture = plot.moisture.clamp(0.0, 100.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::farming::{FarmRules, FURROW};
    use nec_game::fixtures::store_with_failure_injection;
    use nec_persist::SqliteStore;
    use nec_proto::{
        table::{self, Value},
        PacketType,
    };
    use std::path::Path;

    #[test]
    fn shorter_water_setting_waits_for_the_next_hour_without_catching_up() {
        let mut game = Game::new(nec_game::inventory::Inventory::new(
            Box::new(nec_game::fixtures::FakeMap), Box::new(nec_persist::MemoryStore::new()),
            nec_game::fixtures::catalog(), nec_game::loot::LootTables::default(), 1,
        ));
        game.farming.hour = 11;
        game.farming.water_elapsed = 11;
        game.farming.rules.resilience = 5;
        for (tick, hour, count, pending) in [(67, 11, 0, 11), (72, 12, 1, 0), (78, 13, 0, 1), (84, 14, 1, 0)] {
            game.remember_moisture_boundary(tick, hour);
            assert_eq!(game.farming.weather_steps.last().unwrap().decay_periods, count);
            assert_eq!(game.farming.water_elapsed, pending);
            game.farming.hour = hour;
        }
    }

    #[test]
    fn sampled_weather_and_decay_commit_once_with_plot_conditions_and_survive_restart() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let path =
            std::env::temp_dir().join(format!("necrod-farm-weather-{}.db", std::process::id()));
        let open = || {
            let (store, fail) =
                store_with_failure_injection(Box::new(SqliteStore::open(&path).unwrap()));
            let mut game = Game::new(data.inventory(store, 41));
            game.set_world(data.world.clone());
            game.load_topology(Some(&assets)).unwrap();
            game.load_farming(Some(&assets), FarmRules::default())
                .unwrap();
            (game, fail)
        };
        let (mut game, fail) = open();
        let mut coordinates = [Vec::new(), Vec::new(), Vec::new()];
        for at in (10_737..10_775).flat_map(|x| (9_400..9_430).map(move |y| (x, y, 0))) {
            let Some((exterior, weeds)) = game.farm_square_conditions(at) else {
                continue;
            };
            let group = if !exterior { 2 } else { usize::from(weeds) };
            if coordinates[group].len() < 4 {
                coordinates[group].push(at);
            }
            if coordinates.iter().all(|group| group.len() == 4) {
                break;
            }
        }
        let [clean, weed, indoor] = coordinates.each_ref().map(|group| group[0]);
        let mut covered = game.map.as_ref().unwrap().chunk(clean.0 / 8, clean.1 / 8).unwrap();
        let mut canopy = game.site(clean).unwrap();
        canopy.z = 3;
        canopy.sprites = vec![game.map.as_ref().unwrap().tiles().sprite_id("blends_natural_01_64").unwrap()];
        covered.squares.push(canopy);
        assert!(!game.conditions_in_chunk(clean, &covered).unwrap().0.0);
        assert!(game.farm_square_conditions(clean).unwrap().0);
        let dead = coordinates[0][1];
        let harvested = coordinates[0][2];
        let plow = coordinates[0][3];
        let crop = "Cabbages";
        let at_list = [clean, weed, indoor, dead, harvested, plow];
        for (id, at) in at_list.into_iter().enumerate() {
            let living_plot = at != plow;
            let plot = Plot {
                id: id as i32 + 1,
                crop: living_plot.then_some(crop.into()),
                stage: if living_plot { 0 } else { -1 },
                moisture: 20.0,
                health: if at == dead { 0.0 } else { 100.0 },
                fertilizer: 0,
                compost: false,
                cursed: false,
                bonus_yield: false,
                pests: [0.0, 0.0, 20.0, 0.0],
                last_water: 0.0,
                next_grow: 100.0,
                last_update: game.world_age,
                moisture_tick: Some(moisture_tick(game.world_age)),
                exterior: at == indoor,
                weeds: false,
                owner: -1,
                owner_profile: None,
                seed_slot: None,
                harvest_cycle: 0,
                harvested: at == harvested,
                destroyed: false,
                bad_care: false,
                sprite: if living_plot {
                    game.farming.definitions[crop].sprites[0].clone()
                } else {
                    FURROW.to_owned()
                },
                name: crop.into(),
            };
            game.apply_plot(at, Some(plot), &[], Vec::new()).unwrap();
        }
        game.positions
            .insert(1, (clean.0 as f32, clean.1 as f32, 0.0));
        let before = game.world_age;
        game.world_age = before + 0.17;
        game.farm_weather_fixture(0.5, false, false);
        assert_eq!(game.farm_weather(), (Some(0.5), false));
        assert!(game
            .initial_weather()
            .iter()
            .any(|(packet, _)| *packet == PacketType::StartRain));
        fail();
        let snapshots = |game: &Game| at_list.map(|at| {
            let plot = &game.farming.plots[&at];
            (plot.moisture, plot.moisture_tick, game.inventory.store().get(&super::super::plot_key(at)))
        });
        let old = snapshots(&game);
        game.outbox.clear();
        game.tick_farming(game.now_ms());
        assert_eq!(snapshots(&game), old, "failed weather batch must change no plot");
        assert!(game.outbox.is_empty(), "a failed boundary must not reach observers");
        game.tick_farming(game.now_ms());
        let expected = |game: &Game| at_list.map(|at| game.farming.plots[&at].moisture);
        assert_eq!(expected(&game), [35.0, 27.5, 20.0, 20.0, 20.0, 20.0]);
        assert_eq!(
            game.farming.plots[&clean].last_water,
            game.world_age.floor()
        );
        assert_eq!(game.farming.plots[&indoor].last_water, 0.0);
        assert_eq!(
            (
                game.farming.plots[&weed].exterior,
                game.farming.plots[&weed].weeds
            ),
            (true, true)
        );
        assert!(game
            .outbox
            .iter()
            .any(|packet| packet.kind == PacketType::GlobalObjects));
        assert!(game
            .outbox
            .iter()
            .any(|packet| packet.kind == PacketType::ObjectModData));
        let model = game.farm_plot_state(&game.farming.plots[&weed]);
        assert_eq!(Value::get(&model, "hasWeeds"), Some(&Value::Bool(true)));
        assert_eq!(Value::get(&model, "waterLvl"), Some(&Value::Number(27.5)));
        game.tick_farming(game.now_ms());
        assert_eq!(expected(&game), [35.0, 27.5, 20.0, 20.0, 20.0, 20.0]);
        game.save_world_age();
        drop(game);

        let (mut restored, _) = open();
        restored.farm_weather_fixture(0.5, false, false);
        restored.tick_farming(restored.now_ms());
        assert_eq!(expected(&restored), [35.0, 27.5, 20.0, 20.0, 20.0, 20.0]);
        assert_eq!(restored.farming.water_elapsed, 0);
        restored.world_age = before + 0.34;
        restored.farm_weather_fixture(0.5, true, false);
        assert_eq!(restored.farm_weather(), (None, false));
        assert!(!restored
            .initial_weather()
            .iter()
            .any(|(packet, _)| *packet == PacketType::StartRain));
        restored.tick_farming(restored.now_ms());
        assert_eq!(expected(&restored), [35.0, 27.5, 20.0, 20.0, 20.0, 20.0]);
        restored.world_age = before + 0.51;
        restored.farm_weather_fixture(0.0, false, true);
        restored.tick_farming(restored.now_ms());
        assert_eq!(expected(&restored), [34.9, 27.3, 19.9, 20.0, 20.0, 20.0]);
        let recent_water = restored.farming.plots[&clean].last_water;
        restored.world_age = before + 1.0;
        restored.farm_weather_fixture(0.0, false, false);
        restored.tick_farming(restored.now_ms());
        assert_eq!(expected(&restored)[0], 34.9);
        restored.world_age = before + 5.0;
        restored.tick_farming(restored.now_ms());
        let after_decay = [34.9_f32 - 3.0, 27.3_f32 - 4.0];
        assert_eq!(expected(&restored)[..2], after_decay);
        assert_eq!(restored.farming.plots[&clean].last_water, recent_water);
        restored.world_age += 0.17;
        restored.tick_farming(restored.now_ms());
        assert_eq!(expected(&restored)[..2], after_decay);
        restored.farming.rules.resilience = 5;
        restored.world_age = before + 7.0;
        restored.tick_farming(restored.now_ms());
        assert_eq!(expected(&restored)[0], after_decay[0] - 3.0);
        let mut dry = restored.farming.plots[&clean].clone();
        dry.moisture = 0.05;
        let step = MoistureStep {
            tick: moisture_tick(restored.world_age),
            liquid_rain: None,
            sunny: true,
            decay_periods: 0,
            winter: false,
        };
        step.apply(&mut dry, Some((true, false)), 70);
        assert_eq!(dry.moisture, 0.0);
        dry.moisture = 99.0;
        MoistureStep {
            liquid_rain: Some(0.5),
            ..step
        }
        .apply(&mut dry, Some((true, true)), 70);
        assert_eq!(dry.moisture, 100.0);
        dry.weeds = false;
        dry.pests = [5., 5., 5., 5.];
        dry.moisture = 63.;
        let timed = MoistureStep { decay_periods: 1, liquid_rain: Some(1.), ..step };
        timed.apply(&mut dry, Some((true, false)), 70);
        assert_eq!(dry.pests, [6., 3., 6., 6.]);
        assert_eq!(dry.moisture, 92.);
        MoistureStep { winter: true, ..timed }.apply(&mut dry, Some((true, false)), 70);
        assert_eq!(dry.pests, [6.5, 1., 4., 4.]);
        let fields = restored.farm_plot_state(&restored.farming.plots[&clean]);
        let mut encoded = Vec::new();
        table::write_save(&fields, &mut encoded);
        assert!(!encoded.is_empty());
        drop(restored);
        std::fs::remove_file(path).unwrap();
    }
}
