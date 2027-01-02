//! ISShovelGround and CreateChumFromGroundSandAction share a terrain
//! lookup, but only digging consumes the right to shovel that square.
use super::*;
use floors::Floor;
use timed_action::DURATION_UNIT_MS;

const BARE: &str = "blends_natural_01_64";

fn bag_for(sheet: &str, index: i32) -> Option<&'static str> {
    Some(match (sheet, index) {
        ("floors_exterior_natural_01", 13) | ("blends_street_01", 48 | 53..=55) => "Base.Gravelbag",
        ("blends_natural_01", 0 | 5..=7) | ("floors_exterior_natural_01", 24) => "Base.Sandbag",
        ("blends_natural_01", 96 | 101..=103) => "Base.Claybag",
        ("blends_natural_01", _) => "Base.Dirtbag",
        _ if sheet.starts_with("floors_exterior_natural") => "Base.Dirtbag",
        _ => return None,
    })
}

#[derive(Clone, Debug, PartialEq)]
struct Dig {
    tool: i32,
    sack: ItemRecord,
    output: &'static str,
    uses: Option<i32>,
    dig_worms: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::game) struct Job {
    at: At,
    index: i16,
    sprite: i32,
    revision: i32,
    dig: Option<Dig>,
    pub(in crate::game) duration: i64,
}

impl Game {
    // ISFarmingMenu.canDigHereSquare uses isFree(false) and the same
    // first matching ground material as ISShovelGroundCursor.
    pub(in crate::game) fn plowable_ground(
        &self,
        at: At,
        site: &nec_world::ChunkSquare,
        allow_other_levels: bool,
    ) -> bool {
        if at.2 != 0 && !allow_other_levels {
            return false;
        }
        let Some(map) = self.map.as_ref() else { return false };
        let tiles = map.tiles();
        let objects = self.object_rows(at);
        if objects.iter().any(|o| matches!(o.form, Form::Grave(_))) {
            return false;
        }
        let shovelled = self.topology.floors.get(&at).is_some_and(Floor::shovelled);
        let mut ground = None;
        let (mut floor, mut blocked, mut stairs) = (false, false, false);
        for id in site.sprites.iter().copied().chain(objects.iter().map(Object::visible_sprite)) {
            let is_floor = tiles.is_floor(id);
            floor |= is_floor;
            blocked |= tiles.blocks_foot_traffic(id) || tiles.is_solid_trans(id);
            stairs |= tiles.is_stair(id);
            if ground.is_none() && !(shovelled && is_floor) {
                ground = tiles.sheet_of(id).and_then(|(sheet, n)| bag_for(sheet, n));
            }
        }
        (stairs || floor && !blocked) && ground == Some("Base.Dirtbag")
    }

    pub(in crate::game) fn prepare_soil(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args =
            timed_action::arguments(&request.arguments).map_err(|_| "invalid soil arguments")?;
        let arg = |k| Argument::named(&args, k);
        if !matches!(arg("character"),Some(Argument::Player(id,0)) if self.wire_player_is(actor,*id))
        {
            return Err("wrong collecting player");
        }
        if request.kind == "CreateChumFromGroundSandAction" {
            let Some(Argument::Square(x, y, z)) = arg("square") else {
                return Err("missing sand square");
            };
            return self.soil_job(actor, (*x, *y, i32::from(*z)), None);
        }
        let Some(Argument::Object(obj)) = arg("sandTile") else {
            return Err("missing ground object");
        };
        let Some(Argument::Item(ContainerId::PlayerInventory { player }, id)) = arg("emptyBag")
        else {
            return Err("missing sack");
        };
        if !self.wire_player_is(actor, *player)
            || !matches!(arg("newSprite"),Some(Argument::Text(s)) if s==BARE)
        {
            return Err("invalid sack owner or soil sprite");
        }
        let job = self.soil_job(actor, (obj.x, obj.y, i32::from(obj.z)), Some(*id))?;
        if obj.index != job.index
            || !matches!(arg("newBag"),Some(Argument::Text(s)) if Some(s.as_str())==job.dig.as_ref().map(|d| d.output))
        {
            return Err("wrong soil or object");
        }
        Ok(job)
    }

    fn soil_job(&mut self, actor: i16, at: At, bag: Option<i32>) -> Result<Job, &'static str> {
        let items = self.check_fixture_move_access(actor, at)?;
        let floor = self.topology.floors.get(&at);
        if self.seated_position(actor).is_some()
            || self.has_farm_plot(at)
            || floor.is_some_and(Floor::shovelled)
        {
            return Err("unavailable soil");
        }
        let revision = floor.map_or(0, Floor::revision);
        let tiles = self.map.as_ref().ok_or("missing soil map")?.tiles();
        let site = self.site(at).ok_or("missing soil square")?;
        let (index, &sprite) = site
            .sprites
            .iter()
            .enumerate()
            .find(|(_, id)| tiles.is_floor(**id))
            .ok_or("missing ground")?;
        if self.fires.burnt_sprite(at, index).is_some() {
            return Err("burnt ground");
        }
        let (sheet, n) = tiles.sheet_of(sprite).ok_or("unknown soil")?;
        let output = bag_for(sheet, n).ok_or("not natural ground")?;
        let dig = if let Some(id) = bag {
            let tool = self.hands.get(&actor).ok_or("no digging tool")?.0;
            let shovel = items
                .iter()
                .find(|it| it.id() == tool && it.condition() != Some(0))
                .ok_or("invalid digging tool")?;
            let catalog = self.inventory.catalog();
            let tags = &catalog
                .info(shovel.registry_id())
                .ok_or("unknown digging tool")?
                .script
                .tags;
            if !tags.iter().any(|t| t == "base:takedirt") {
                return Err("tool cannot take dirt");
            }
            let sack = items
                .iter()
                .find(|it| it.id() == id)
                .ok_or("missing held sack")?;
            let info = catalog.info(sack.registry_id()).ok_or("unknown sack")?;
            let uses = if info.script.tags.iter().any(|t| t == "base:holddirt") {
                if info.script.kind == "container"
                    && !sack.bag().is_some_and(|b| b.contents.items.is_empty())
                {
                    return Err("sack has contents");
                }
                None
            } else {
                let current = sack.base_fields().ok_or("invalid sack")?.uses.unwrap_or(1);
                if info.full_type != output
                    || current < 1
                    || current >= nec_game::item_build::full_uses(info.script.use_delta)
                {
                    return Err("wrong or full sack");
                }
                Some(current)
            };
            Some(Dig {
                tool,
                sack: sack.clone(),
                output,
                uses,
                dig_worms: tags.iter().any(|t| t == "base:digworms"),
            })
        } else {
            // The recipe check in the native action runs at completion.
            if output != "Base.Sandbag" {
                return Err("chum needs sand");
            }
            None
        };
        let duration = if dig.is_some() { 100 } else { 200 } * DURATION_UNIT_MS;
        Ok(Job {
            at,
            index: index as i16,
            sprite,
            revision,
            dig,
            duration,
        })
    }

    fn soil_reward(&mut self, name: &str) -> Result<ItemRecord, Reject> {
        let registry = self
            .inventory
            .catalog()
            .lookup(name)
            .ok_or(Reject::NotInSource)?;
        let id = self.inventory.allocate_container_id();
        self.inventory
            .build_item(registry, id)
            .ok_or(Reject::NotInSource)
    }

    fn soil_worm(
        &self,
        at @ (x, y, z): At,
        hand: bool,
        writes: &mut Vec<StoreWrite>,
        rng: &mut nec_game::loot::Rng,
    ) -> Result<bool, Reject> {
        if z > 0 {
            return Ok(false);
        }
        let e = self.thermal_enclosure([x, y, z]);
        if !e.known_square || e.roof || e.room || self.built_roof_above(at) {
            return Ok(false);
        }
        let key = format!("map:worm-time:{x}:{y}:{z}");
        let days = self.world_age / 24.;
        let last = self
            .inventory
            .store()
            .try_meta(&key)
            .map_err(|_| Reject::Unsupported("worm history"))?
            .and_then(|b| b.try_into().ok().map(f64::from_le_bytes));
        writes.push(StoreWrite::put(Key::Meta(key), days.to_le_bytes().to_vec()));
        if last.is_some_and(|d| days - 7. <= d) || self.plant_season() == 5 {
            return Ok(false);
        }
        let chance = 40
            >> (u32::from(self.after_dawn())
                + u32::from(self.farm_weather().0.is_some())
                + u32::from(hand));
        Ok(rng.below(chance) == 0)
    }

    pub(in crate::game) fn finish_soil(&mut self, actor: i16, job: Job) -> Result<(), Reject> {
        let at = job.at;
        let current = self
            .soil_job(actor, at, job.dig.as_ref().map(|d| d.sack.id()))
            .map_err(Reject::Unsupported)?;
        if current != job {
            return Err(Reject::Unsupported("soil or sack changed"));
        }
        if job.dig.is_none() && !self.knows_literal_recipe(actor, "MakeChum") {
            return Err(Reject::Unsupported("unknown chum recipe"));
        }
        let (site, grown) = self.plant_site(at).ok_or(Reject::NotOnTheFloor)?;
        let tiles = self.map.as_ref().ok_or(Reject::NotOnTheFloor)?.tiles();
        let bare = tiles.sprite_id(BARE).ok_or(Reject::NotOnTheFloor)?;
        let floor = Floor::excavated(bare, job.revision.wrapping_add(1), job.dig.is_some());
        let mut writes = vec![Self::floor_record(at, &floor).map_err(Reject::Unsupported)?];
        let mut removals = Vec::new();
        if job.dig.is_some() {
            for (i, &id) in site.sprites.iter().enumerate().rev() {
                if i == job.index as usize
                    || !(tiles.can_remove_grass(id)
                        || tiles.fire_properties(id).is_some_and(|p| p.vegetation)
                            && tiles.movement_tree(&[id]).is_none()
                        || tiles
                            .sheet_of(id)
                            .is_some_and(|(s, _)| s.starts_with("blends_grassoverlays")))
                {
                    continue;
                }
                let slot = if grown && i + 1 == site.sprites.len() {
                    nec_world::REMOVED_GROWTH
                } else {
                    site.legacy_object_index(i)
                };
                let r = self.stage_authored_removal(at, i as i16, slot, id, &site.sprites)?;
                writes.extend(r.writes);
                removals.push((i, r.object, r.laundry));
            }
        }
        let root = ContainerId::PlayerInventory { player: actor };
        let mut edits = Vec::new();
        let mut drops = Vec::new();
        let mut rng = self.craft_wear_rng.clone();
        let mut stats = None;
        let mut empty = None;
        if let Some(d) = &job.dig {
            let item = if let Some(n) = d.uses {
                self.inventory
                    .catalog()
                    .with_item_uses(&d.sack, n + 1)
                    .ok_or(Reject::NotInSource)?
            } else {
                empty = Some(d.sack.id());
                let new = self.soil_reward(d.output)?;
                if d.output == "Base.Claybag" {
                    new
                } else {
                    self.inventory
                        .catalog()
                        .with_item_uses(&new, 1)
                        .ok_or(Reject::NotInSource)?
                }
            };
            if d.output != "Base.Claybag" || d.uses.is_some() {
                let info = self
                    .inventory
                    .catalog()
                    .info(item.registry_id())
                    .ok_or(Reject::NotInSource)?;
                stats = Some(crate::game::medical::consumption::item_stats(
                    &root,
                    &item,
                    &info.script,
                ));
            }
            edits.push(ItemEdit {
                container: root.clone(),
                remove: Some(d.sack.id()),
                insert: Some(item),
            });
            if d.output == "Base.Dirtbag"
                && self.soil_worm(at, d.dig_worms, &mut writes, &mut rng)?
            {
                let worm = self.soil_reward("Base.Worm")?;
                if d.dig_worms {
                    edits.push(ItemEdit {
                        container: root.clone(),
                        remove: None,
                        insert: Some(worm),
                    });
                } else {
                    drops.push(worm)
                }
            }
        } else {
            edits.push(ItemEdit {
                container: root.clone(),
                remove: None,
                insert: Some(self.soil_reward("Base.Chum")?),
            });
        }
        let hands = self.hands_after_edits(actor, &edits);
        let carried = edits.len();
        let count = site.sprites.len() - removals.len() + self.object_rows(at).len();
        let first = self
            .append_topology_drops(at, count, &drops, &mut edits)
            .map_err(Reject::Unsupported)?;
        self.inventory.apply_item_edits(&edits, writes)?;
        self.craft_wear_rng = rng;
        self.install_floor(at, floor);
        self.tell_excavation(&job, bare);
        for (i, object, laundry) in removals {
            self.finish_authored_removal(object, laundry);
            self.tell_topology_removed(at, i);
            for (owner, reply) in self.transactions.object_removed(at, i) {
                self.push(
                    Target::Player(owner as i16),
                    PacketType::ItemTransaction,
                    reply.encode(),
                );
            }
        }
        // Never replace a partial bag on the wire. The local cursor holds
        // the original instance and expects ItemStats to mutate it.
        edits.truncate(carried);
        if let Some(id) = empty {
            self.publish_consumed_worn(actor, &[id]);
            edits[0].remove = None;
            self.push(
                Target::Player(actor),
                PacketType::RemoveInventoryItemFromContainer,
                nec_proto::inventory::encode_remove_items(&root, &[id]),
            );
        } else if job.dig.is_some() {
            edits.remove(0);
        }
        self.publish_item_edits(actor, edits);
        if let Some(data) = stats {
            self.push(Target::Player(actor), PacketType::ItemStats, data)
        }
        self.publish_edited_hands(actor, hands);
        self.tell_topology_drops(at, first, drops);
        self.sync_carry_change(actor);
        Ok(())
    }

    fn tell_excavation(&mut self, job: &Job, sprite: i32) {
        let at @ (x, y, z) = job.at;
        let mut body = Vec::new();
        put_i32(&mut body, sprite);
        put_utf(&mut body, "");
        for n in [x, y, z, i32::from(job.index)] {
            put_i32(&mut body, n)
        }
        body.push(0); // clear attached blends
        self.announce_m8_square(at, PacketType::UpdateItemSprite, body);
        if job.dig.is_some() {
            let mut data = vec![1];
            put_i16(&mut data, job.index);
            put_i32(&mut data, x);
            put_i32(&mut data, y);
            data.extend([z as u8, 1]);
            data.extend(Floor::shovel_data());
            self.announce_m8_square(at, PacketType::ObjectModData, data);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::fixtures::store_with_failure_injection;

    fn native(s: &str) -> TimedRequest {
        let bytes: Vec<_> = (0..s.len())
            .step_by(2)
            .map(|p| u8::from_str_radix(&s[p..p + 2], 16).unwrap())
            .collect();
        timed_action::NetTimedAction::decode(&bytes)
            .unwrap()
            .request
            .unwrap()
    }
    #[test]
    fn cursor_matches_special_tiles_before_dirt() {
        for n in [0, 5, 6, 7] {
            assert_eq!(bag_for("blends_natural_01", n), Some("Base.Sandbag"))
        }
        for n in [96, 101, 102, 103] {
            assert_eq!(bag_for("blends_natural_01", n), Some("Base.Claybag"))
        }
        for n in [48, 53, 54, 55] {
            assert_eq!(bag_for("blends_street_01", n), Some("Base.Gravelbag"))
        }
        assert_eq!(
            bag_for("floors_exterior_natural_01", 13),
            Some("Base.Gravelbag")
        );
        assert_eq!(
            bag_for("floors_exterior_natural_01", 24),
            Some("Base.Sandbag")
        );
        assert_eq!(bag_for("blends_natural_01", 64), Some("Base.Dirtbag"));
        assert_eq!(bag_for("blends_street_01", 50), None);
    }

    #[test]
    fn native_dig_rechecks_held_tool_and_commits_floor_and_sack_once() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let (store, fail) = store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 42));
        game.set_world(data.world.clone());
        game.prepare_character(4, "maker", 0, &[], &[], &[])
            .unwrap();
        game.slots.insert(4, 0);
        assert!(game.player_ready(4, (10645.5, 10266.5, 0.)));
        let root = ContainerId::PlayerInventory { player: 4 };
        let sack = 0x4bd880ab;
        for (name, id) in [
            ("Base.Shovel", 33),
            ("Base.EmptySandbag", sack),
            ("Base.Sandbag", 34),
        ] {
            let reg = game.inventory.catalog().lookup(name).unwrap();
            let it = game.inventory.build_item(reg, id).unwrap();
            game.inventory.insert_item(&root, it).unwrap();
        }
        // 42.23.0 stock47 sandStart frame 117 and chumKnown frame 85.
        let req=native("02010000000e495353686f76656c47726f756e6400000000000501000963686172616374657208000400010008656d707479426167060700004bd880ab01000873616e6454696c6507010000000029960000281a000100096e6577537072697465010014626c656e64735f6e61747572616c5f30315f36340100066e657742616701000c426173652e53616e64626167");
        let chum=native("05010000001e4372656174654368756d46726f6d47726f756e6453616e64416374696f6e000000000002010009636861726163746572080004000100067371756172650d000029940000281a00");
        let at = (10646, 10266, 0);
        assert!(game.prepare_soil(4, &req).is_err());
        game.hands.insert(4, (33, sack));
        assert!(game.prepare_soil(5, &req).is_err());
        assert!(game.soil_job(4, at, Some(34)).is_err());
        let job = game.prepare_soil(4, &req).unwrap();
        assert_eq!(job.duration, 2000);
        let before = game.inventory.items_in(&root).unwrap();
        let initial = game.site(at).unwrap();
        assert!(!game.plowable_ground(at, &initial, true)); // sand
        let mut dirt = initial.clone();
        let tiles = data.world.tiles();
        dirt.sprites = vec![tiles.sprite_id(BARE).unwrap()];
        dirt.room = Some("greenhouse".into());
        assert!(game.plowable_ground(at, &dirt, false));
        for z in [-1, 1] {
            let upper = (at.0, at.1, z);
            dirt.z = z;
            assert!(!game.plowable_ground(upper, &dirt, false));
            assert!(game.plowable_ground(upper, &dirt, true));
        }
        for name in ["blends_natural_01_96", "floors_exterior_natural_01_13"] {
            dirt.sprites.insert(0, tiles.sprite_id(name).unwrap());
            assert!(!game.plowable_ground(at, &dirt, true));
            dirt.sprites.remove(0);
        }
        let denied = game.prepare_soil(4, &chum).unwrap();
        assert_eq!(denied.duration, 4000);
        assert!(game.finish_soil(4, denied).is_err());
        game.hands.insert(4, (-1, sack));
        assert!(game.finish_soil(4, job.clone()).is_err());
        game.hands.insert(4, (33, sack));
        game.outbox.clear();
        fail();
        assert!(game.finish_soil(4, job.clone()).is_err());
        assert_eq!(game.inventory.items_in(&root).unwrap(), before);
        assert_eq!(game.site(at).unwrap(), initial);
        assert!(game.outbox.is_empty());
        game.finish_soil(4, job.clone()).unwrap();
        assert!(!game.plowable_ground(at, &game.site(at).unwrap(), true));
        assert!(game.finish_soil(4, job).is_err());
        let filled = game.hands[&4].1;
        assert_ne!(filled, sack);
        let uses = |game: &mut Game| {
            game.inventory
                .items_in(&root)
                .unwrap()
                .iter()
                .find(|it| it.id() == filled)
                .unwrap()
                .base_fields()
                .unwrap()
                .uses
                .unwrap_or(1)
        };
        assert_eq!(uses(&mut game), 1);
        assert!(game.soil_job(4, at, Some(filled)).is_err());
        assert!(game.soil_job(4, (10645, 10267, 0), Some(filled)).is_err());
        let refill = game.soil_job(4, (10646, 10265, 0), Some(filled)).unwrap();
        game.finish_soil(4, refill).unwrap();
        assert_eq!(uses(&mut game), 2);
        game.topology.floors.clear();
        game.load_built_floors().unwrap();
        assert!(game.topology.floors[&at].shovelled());
        assert!(game.soil_job(4, at, Some(filled)).is_err());
    }
}
