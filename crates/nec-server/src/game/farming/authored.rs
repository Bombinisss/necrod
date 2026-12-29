//! Convert map plants into ordinary persisted farm plots (MOFarming.NewPlant).
use super::*;

#[derive(Clone)]
pub(super) struct Template {
    name: String,
    stage: i32,
    min: u32,
    max: u32,
}

impl Game {
    pub(super) fn index_map_crops(&mut self) {
        self.farming.authored.clear();
        let Some(map) = &self.map else { return };
        let mut names: Vec<_> = self.farming.definitions.keys().collect();
        names.sort();
        for name in names {
            let def = &self.farming.definitions[name];
            for (sprites, min, max) in [
                (&def.sprites, 50, 100),
                (&def.unhealthy_sprites, 25, 49),
                (&def.dying_sprites, 1, 24),
                (&def.dead_sprites, 0, 0),
            ] {
                for (stage, sprite) in sprites.iter().take(def.sprites.len()).enumerate() {
                    if let Some(id) = map.tiles().sprite_id(sprite) {
                        self.farming.authored.insert(
                            id,
                            Template {
                                name: name.clone(),
                                stage: stage as i32,
                                min,
                                max,
                            },
                        );
                    }
                }
            }
        }
    }

    pub(crate) fn prepare_map_crops(
        &mut self,
        wx: i32,
        wy: i32,
        terrain: &nec_world::Chunk,
    ) -> Result<(), &'static str> {
        if self.farming.authored.is_empty() {
            return Ok(());
        }
        for tile in &terrain.squares {
            let Some((&sprite, template)) = tile
                .sprites
                .iter()
                .find_map(|s| self.farming.authored.get(s).map(|t| (s, t)))
            else {
                continue;
            };
            let at = (
                wx * 8 + i32::from(tile.x),
                wy * 8 + i32::from(tile.y),
                tile.z,
            );
            if self.has_farm_plot(at) {
                continue;
            }
            // A queued snapshot can outlive a harvest or removal by another player.
            let Some(site) = self.site(at) else { continue };
            let Some(index) = site.sprites.iter().position(|&s| s == sprite) else {
                continue;
            };
            let removal = self
                .stage_authored_removal(
                    at,
                    index as i16,
                    site.legacy_object_index(index),
                    sprite,
                    &site.sprites,
                )
                .map_err(|_| "crop map removal failed")?;
            let def = &self.farming.definitions[&template.name];
            let stage = template.stage;
            let mut rng = Rng::new(
                self.zombie_seed
                    ^ (at.0 as u64).rotate_left(32)
                    ^ at.1 as u64
                    ^ (at.2 as u64).rotate_left(48),
            );
            let health = (template.min + rng.below((template.max - template.min).max(1))) as f32;
            let (lo, hi) = if stage > 0 {
                (
                    def.later_water.unwrap_or(def.water),
                    def.later_water_max.or(def.water_max),
                )
            } else {
                (def.water, def.water_max)
            };
            let moisture = (lo + rng.below((hi.unwrap_or(100) - lo).max(1) as u32) as i32) as f32;
            let month = self.clock().month + 1;
            let cursed = self.farming.rules.growing_seasons
                && (!def.growing_months.contains(&month)
                    || def.risk_months.contains(&month) && rng.below(20) < 11);
            let mut plot = Plot {
                id: self.next_object_id().ok_or("plot identity exhausted")?,
                crop: Some(template.name.clone()),
                stage,
                moisture,
                health,
                fertilizer: 0,
                compost: false,
                cursed,
                bonus_yield: !cursed
                    && self.farming.rules.growing_seasons
                    && def.best_months.contains(&month)
                    && rng.below(20) < 9,
                pests: [0.0; 4],
                last_water: self.world_age.floor(),
                next_grow: self.world_age.floor()
                    + (growth_interval(def, self.farming.rules) + f64::from(rng.below(25)) - 12.0)
                        .max(1.0),
                last_update: self.world_age,
                moisture_tick: Some(moisture_tick(self.world_age)),
                exterior: site.room.is_none(),
                weeds: false,
                owner: -1,
                owner_profile: None,
                harvest_cycle: 0,
                harvested: false,
                destroyed: false,
                bad_care: false,
                sprite: def.sprites[stage as usize].clone(),
                name: template.name.clone(),
            };
            plot.refresh_sprite(def);
            let state = self.farm_plot_state(&plot);
            let mut rows = self.objects_on_site(at);
            rows.push(Object {
                id: plot.id,
                name: plot.name.clone(),
                sprite: self
                    .map
                    .as_ref()
                    .and_then(|m| m.tiles().sprite_id(&plot.sprite))
                    .ok_or("missing map crop sprite")?,
                health: 1,
                max_health: 1,
                form: object_body(&plot.name, &state),
            });
            let mut writes = removal.writes;
            writes.push(StoreWrite::put(
                plot_key(at),
                serde_json::to_vec(&plot).map_err(|_| "invalid map crop")?,
            ));
            self.commit_topology(at, rows, &[], writes)?;
            self.finish_authored_removal(removal.object, removal.laundry);
            self.farming.plots.insert(at, plot);
            // The object in the chunk carries its fields. SFarmingSystem sets
            // no global sync keys, so only register the position separately.
            self.push(
                Target::Near,
                PacketType::GlobalObjects,
                table::object_message(3, FARM, at, &Vec::new()),
            );
        }
        Ok(())
    }

    pub(crate) fn map_object_cursor(&self) -> i32 {
        self.next_object_id().unwrap_or(i32::MAX)
    }

    // ConnectionDetails precedes the initial map stream. Cover newly
    // materialized plots while this connection could not receive broadcasts.
    pub(crate) fn send_new_map_crops(&mut self, actor: i16, cursor: i32) {
        let pending: Vec<_> = self
            .farming
            .plots
            .iter()
            .filter_map(|(&at, p)| (p.owner == -1 && p.id >= cursor).then_some(at))
            .collect();
        for at in pending {
            self.push(
                Target::Player(actor),
                PacketType::GlobalObjects,
                table::object_message(3, FARM, at, &Vec::new()),
            );
        }
    }
}

#[test]
fn map_crops_keep_stage_and_do_not_return_after_removal() {
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let path = std::env::temp_dir().join(format!("necrod-map-crops-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let load = || {
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut g =
            Game::new(data.inventory(Box::new(nec_persist::SqliteStore::open(&path).unwrap()), 81));
        g.set_world(data.world.clone());
        g.load_topology(Some(&media)).unwrap();
        g.load_farming(Some(&media), FarmRules::default()).unwrap();
        g
    };
    let mut game = load();
    let at = (10880, 10008, 0);
    let other = (10882, 10008, 0);
    let (wx, wy) = (at.0 / 8, at.1 / 8);
    let original = game.map.as_ref().unwrap().chunk(wx, wy).unwrap();
    game.prepare_map_crops(wx, wy, &original).unwrap();
    game.prepare_map_crops(wx, wy, &original).unwrap();
    for (pos, name, stage, ready) in [(at, "Soybeans", 5, true), (other, "Greenpeas", 4, false)] {
        let plot = &game.farming.plots[&pos];
        assert_eq!(plot.crop.as_deref(), Some(name));
        assert_eq!(plot.stage, stage);
        assert_eq!(plot.ready(&game.farming.definitions[name]), ready);
        assert_eq!(game.object_rows(pos).len(), 1);
        assert_eq!(game.site(pos).unwrap().sprites.len(), 1);
    }
    let preserved = serde_json::to_vec(&game.farming.plots[&other]).unwrap();
    game.apply_plot(at, None, &[], Vec::new()).unwrap();
    drop(game);
    let mut game = load();
    game.prepare_map_crops(wx, wy, &original).unwrap();
    assert!(!game.has_farm_plot(at));
    assert!(game.object_rows(at).is_empty());
    assert_eq!(game.site(at).unwrap().sprites.len(), 1);
    assert_eq!(
        serde_json::to_vec(&game.farming.plots[&other]).unwrap(),
        preserved
    );
    drop(game);
    std::fs::remove_file(path).unwrap();
}
