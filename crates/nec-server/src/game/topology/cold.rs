//! Refrigerator switches belong to the appliance, independent of supply.
use super::{timed_action, Argument, At, Game, PacketType, Reject, SyncIsoObject, TimedRequest};
#[derive(Clone, Debug, PartialEq)]
pub(in crate::game) struct Plug {
    at: At,
    index: i16,
    sprite: i32,
    legacy: i16,
    unplugged: bool,
}

fn offset(tile: &nec_world::MoveableTile) -> Option<(i32, i32)> {
    let mut pos = tile.get("SpriteGridPos")?.split(',');
    Some((pos.next()?.parse().ok()?, pos.next()?.parse().ok()?))
}

impl Game {
    fn appliance_part(&self, at: At, index: i16) -> Option<Plug> {
        let sq = self.site(at)?;
        let i = usize::try_from(index).ok()?;
        let sprite = *sq.sprites.get(i)?;
        let types = self.map.as_ref()?.tiles().containers_of(sprite)?;
        if !(types.freezer || matches!(types.primary.as_deref(), Some("fridge" | "freezer")))
            || self.fires.burnt_sprite(at, i).is_some()
        {
            return None;
        }
        let legacy = i16::try_from(sq.legacy_object_index(i)).ok()?;
        let unplugged = self
            .inventory
            .appliance_unplugged(at.into(), legacy, sprite);
        Some(Plug {
            at,
            index,
            sprite,
            legacy,
            unplugged,
        })
    }
    pub(in crate::game) fn prepare_plug(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Plug, &'static str> {
        let args =
            timed_action::arguments(&request.arguments).map_err(|_| "invalid switch arguments")?;
        if !matches!(Argument::named(&args,"character"),Some(Argument::Player(id,0)) if self.wire_player_is(actor,*id))
        {
            return Err("invalid appliance user");
        }
        let Some(Argument::Object(obj)) = Argument::named(&args, "object") else {
            return Err("missing appliance");
        };
        let at = (obj.x, obj.y, i32::from(obj.z));
        self.check_fixture_move_access(actor, at)?;
        self.appliance_part(at, obj.index)
            .ok_or("not a refrigerator")
    }
    fn cold_grid(&self, origin: &Plug) -> Vec<Plug> {
        let mut parts = vec![];
        let tiles = self.map.as_ref().unwrap().tiles();
        if let Some(base) = tiles.moveable_by_id(origin.sprite) {
            if let (Some((_, count)), Some((ox, oy))) = (base.grid, offset(base)) {
                // Resolve by grid origin, not merely by adjacent identical sprites.
                for dx in 0..count {
                    for dy in 0..count {
                        if (dx, dy) == (ox, oy) {
                            continue;
                        }
                        let at = (origin.at.0 - ox + dx, origin.at.1 - oy + dy, origin.at.2);
                        let Some(sq) = self.site(at) else { continue };
                        for (i, &id) in sq.sprites.iter().enumerate() {
                            let Some(tile) = tiles.moveable_by_id(id) else {
                                continue;
                            };
                            if offset(tile) != Some((dx, dy))
                                || tile.grid.map(|g| g.1) != Some(count)
                                || tiles.sheet_of(id).map(|p| p.0)
                                    != tiles.sheet_of(origin.sprite).map(|p| p.0)
                                || ["Facing", "GroupName", "CustomName"]
                                    .iter()
                                    .any(|key| tile.get(key) != base.get(key))
                            {
                                continue;
                            }
                            if let Some(part) = self.appliance_part(at, i as i16) {
                                parts.push(part);
                                break;
                            }
                        }
                    }
                }
            }
        }
        parts.push(origin.clone());
        parts
    }
    pub(in crate::game) fn finish_plug(&mut self, actor: i16, job: Plug) -> Result<(), Reject> {
        self.check_fixture_move_access(actor, job.at)
            .map_err(Reject::Unsupported)?;
        if self.appliance_part(job.at, job.index).as_ref() != Some(&job) {
            return Err(Reject::Unsupported("appliance changed"));
        }
        let parts = self.cold_grid(&job);
        let targets: Vec<_> = parts.iter().map(|p| (p.at.into(), p.index)).collect();
        self.sample_carried_food_clock();
        self.inventory
            .set_appliance_unplugged(&targets, !job.unplugged)?;
        for p in parts {
            self.generator_load_changes.insert(p.at);
            let (x, y, z) = p.at;
            // Generic IsoObject with zero reserve, no fluid and the conditional plug byte.
            let packet = SyncIsoObject {
                x,
                y,
                z,
                index: p.index as i8,
                exist: 1,
                state: 0,
                class_id: 0,
                body: vec![0, 0, 0, 0, 0, u8::from(!job.unplugged)],
            };
            self.announce_m8_square(p.at, PacketType::SyncIsoObject, packet.encode());
        }
        Ok(())
    }
}

#[test]
fn paired_freezer_toggles_atomically_from_either_half() {
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let (store, fail) =
        nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
    let mut game = Game::new(data.inventory(store, 417));
    game.set_world(data.world.clone());
    game.load_topology(None).unwrap();
    game.prepare_character(1, "operator", 0, &[], &[], &[])
        .unwrap();
    game.positions.insert(1, (10607.5, 9619.5, 0.));
    let left = (10607, 9620, 0);
    let right = (10608, 9620, 0);
    let a = game.appliance_part(left, 1).unwrap();
    let b = game.appliance_part(right, 1).unwrap();
    assert_eq!(game.cold_grid(&a), [b.clone(), a.clone()]);
    fail();
    assert!(game.finish_plug(1, a.clone()).is_err());
    assert_eq!(game.appliance_part(left, 1).unwrap(), a);
    assert_eq!(game.appliance_part(right, 1).unwrap(), b);
    game.finish_plug(1, a).unwrap();
    assert!(game.finish_plug(1, b).is_err());
    assert!(game.appliance_part(left, 1).unwrap().unplugged);
    let b = game.appliance_part(right, 1).unwrap();
    assert!(b.unplugged);
    game.finish_plug(1, b).unwrap();
    assert!(!game.appliance_part(left, 1).unwrap().unplugged);
    assert!(!game.appliance_part(right, 1).unwrap().unplugged);
}
