//! Stock world-object pickups and their shared single-tile removal path.
use super::{
    editor, timed_action, Argument, At, ContainerId, Game, ItemEdit, PacketType, Reject, Target,
    TimedRequest,
};
use nec_proto::{inventory, timed_action::DURATION_UNIT_MS};

#[derive(Clone, Debug, PartialEq)]
pub(in crate::game) struct Tile {
    pub(super) at: At,
    pub(super) index: i16,
    pub(super) sprite: i32,
    source: Source,
}

#[derive(Clone, Debug, PartialEq)]
enum Source {
    Built(i32),
    Map { slot: usize, original: i32 },
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::game) struct Job {
    tile: Tile,
    yield_: Yield,
    pub(in crate::game) duration: i64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Yield {
    item: &'static str,
    amount: usize,
    replace: Option<&'static str>,
    twigs: bool,
}

fn pallet(tiles: &nec_world::TileTable, sprite: i32) -> Option<Yield> {
    let is = |name| tiles.sprite_id(name) == Some(sprite);
    let (item, amount, replace) = if is("construction_01_4") {
        ("Base.ClayBrick", 20, Some("construction_01_5"))
    } else if is("location_military_knox_01_1") {
        ("Base.GoldBar", 30, Some("location_military_knox_01_0"))
    } else if [
        "vegetation_farm_01_16",
        "vegetation_farm_01_8",
        "vegetation_farm_01_9",
        "vegetation_farm_01_17",
    ]
    .into_iter()
    .any(is)
    {
        ("Base.HayTuft", 20, None)
    } else if [
        "vegetation_farm_01_18",
        "vegetation_farm_01_10",
        "vegetation_farm_01_11",
        "vegetation_farm_01_19",
    ]
    .into_iter()
    .any(is)
    {
        ("Base.HayTuft", 40, None)
    } else {
        return None;
    };
    Some(Yield {
        item,
        amount,
        replace,
        twigs: false,
    })
}

fn cover(tiles: &nec_world::TileTable, sprite: i32) -> Option<Yield> {
    let name = tiles.loose_ground_item(sprite)?;
    let item = match name {
        // Stock grants extra stones for "Stones" only. The real tile says "4Stones".
        "4Stones" | "StoneTwigs" | "Stone2" => "Base.Stone2",
        "LargeStoneTwigs" | "LargeStone" => "Base.LargeStone",
        "FlatStone" => "Base.FlatStone",
        "Twigs" => "Base.Twigs",
        "Log" => "Base.Log",
        "TreeBranch2" => "Base.TreeBranch2",
        "Limestone" => "Base.Limestone",
        // Stock offers Stone via the Stone2 alias but has no Stone item script.
        "Stone" => {
            return Some(Yield {
                item: "",
                amount: 0,
                replace: None,
                twigs: false,
            })
        }
        _ => return None,
    };
    Some(Yield {
        item,
        amount: 1,
        replace: None,
        twigs: matches!(name, "StoneTwigs" | "LargeStoneTwigs"),
    })
}

fn grab_time(weight: f32, load: f32, max: i32, multiplier: f32) -> i64 {
    let fraction = (f64::from(load) / f64::from(max.max(1))).max(0.4);
    (120.0
        * f64::from(weight.min(3.0))
        * fraction
        * f64::from(multiplier)
        * DURATION_UNIT_MS as f64) as i64
}

impl Game {
    pub(in crate::game) fn prepare_gather(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args = timed_action::arguments(&request.arguments)
            .map_err(|_| "invalid collection arguments")?;
        let arg = |k| Argument::named(&args, k);
        if !matches!(arg("character"),Some(Argument::Player(id,0)) if self.wire_player_is(actor,*id))
        {
            return Err("wrong collecting player");
        }
        let bulk = request.kind == "ISTakeBricks";
        let Some(Argument::Object(obj)) = arg(if bulk { "pallet" } else { "object" }) else {
            return Err("missing object");
        };
        let at = (obj.x, obj.y, i32::from(obj.z));
        if !matches!(arg("square"),Some(Argument::Square(x,y,z)) if (*x,*y,i32::from(*z))==at) {
            return Err("wrong collection square");
        }
        let job = self.gather_job(actor, at, obj.index, bulk)?;
        if bulk {
            let expected = job.yield_;
            let sprite = match arg("sprite") {
                Some(Argument::Text(s)) => Some(s.as_str()),
                None | Some(Argument::Null) => None,
                _ => return Err("bad replacement"),
            };
            if !matches!(arg("item"),Some(Argument::Text(s)) if s==expected.item)
                || !matches!(arg("amount"),Some(Argument::Number(n)) if *n==expected.amount as f64)
                || sprite != expected.replace
            {
                return Err("pallet does not match contents");
            }
        }
        Ok(job)
    }

    fn gather_job(
        &mut self,
        actor: i16,
        at: At,
        index: i16,
        bulk: bool,
    ) -> Result<Job, &'static str> {
        if self.seated_position(actor).is_some() || !self.can_reach_ignition_tile(actor, at) {
            return Err("out of reach");
        }
        let tile = self.loose_tile(actor, at, index)?;
        let tiles = self.map.as_ref().ok_or("missing map")?.tiles();
        if tiles.containers_of(tile.sprite).is_some() {
            return Err("storage is not loose material");
        }
        let yield_ = if bulk {
            pallet(tiles, tile.sprite)
        } else {
            cover(tiles, tile.sprite)
        }
        .ok_or("not collectible")?;
        let duration = if bulk {
            10 * yield_.amount as i64 * DURATION_UNIT_MS
        } else if yield_.amount == 0 || tiles.sprite_id("d_generic_1_23") == Some(tile.sprite) {
            // Lua uses the flatRock alias for the reward but defaults to 100 ticks for its timer.
            100 * DURATION_UNIT_MS
        } else {
            let catalog = self.inventory.catalog();
            let weight = catalog
                .lookup(yield_.item)
                .and_then(|id| catalog.info(id))
                .ok_or("missing ground item")?
                .script
                .weight;
            let (max, _, load) = self
                .player_carry_sample(actor)
                .ok_or("missing player load")?;
            grab_time(weight, load, max, self.transfer_timing(actor).multiplier())
        };
        Ok(Job {
            tile,
            yield_,
            duration,
        })
    }

    pub(in crate::game) fn finish_gather(&mut self, actor: i16, job: Job) -> Result<(), Reject> {
        let Tile { at, index, .. } = job.tile;
        let reward = job.yield_;
        let bulk = reward.amount > 1;
        let current = self
            .gather_job(actor, at, index, bulk)
            .map_err(Reject::Unsupported)?;
        if current.tile != job.tile || current.yield_ != reward {
            return Err(Reject::NotInSource);
        }
        let root = ContainerId::PlayerInventory { player: actor };
        let mut edits = Vec::new();
        let mut items = Vec::new();
        let mut drops = Vec::new();
        let (_, _, mut weight) = self.player_carry_sample(actor).ok_or(Reject::NotInSource)?;
        let capacity = self
            .inventory
            .player_inventory_capacity(actor)
            .ok_or(Reject::NotInSource)? as f32;
        for name in std::iter::repeat_n(reward.item, reward.amount)
            .chain(reward.twigs.then_some("Base.Twigs"))
        {
            let registry = self
                .inventory
                .catalog()
                .lookup(name)
                .ok_or(Reject::Unsupported("missing reward"))?;
            let id = self.inventory.allocate_container_id();
            let item = self
                .inventory
                .build_item(registry, id)
                .ok_or(Reject::Unsupported("invalid reward"))?;
            let mass = self.inventory.catalog().weight(&item);
            // Only ground pickup checks room per item. Pallets use AddItems unconditionally.
            if !bulk && (weight * 100.0).round() / 100.0 + mass > capacity {
                drops.push(item);
            } else {
                if !self.player_unlimited_carry(actor) {
                    weight += mass;
                }
                edits.push(ItemEdit {
                    container: root.clone(),
                    remove: None,
                    insert: Some(item.clone()),
                });
                items.push(item);
            }
        }
        let floor = if drops.is_empty() {
            None
        } else {
            let &(x, y, z) = self.positions.get(&actor).ok_or(Reject::NotInSource)?;
            let square = super::position_square([x, y, z]).ok_or(Reject::NotOnTheFloor)?;
            let base = self
                .site(square)
                .ok_or(Reject::NotOnTheFloor)?
                .authored_len()
                + self.object_rows(square).len();
            let first = self
                .append_topology_drops(square, base, &drops, &mut edits)
                .map_err(Reject::Unsupported)?;
            Some((square, first - usize::from(square == at)))
        };
        self.consume_tile(job.tile, reward.replace, &edits)?;
        if let Some((square, first)) = floor {
            self.tell_topology_drops(square, first, drops);
        }
        if bulk {
            self.push(
                Target::Player(actor),
                PacketType::AddInventoryItemToContainer,
                inventory::encode_add_items(&root, &items),
            );
        } else {
            for item in items {
                self.push(
                    Target::Player(actor),
                    PacketType::AddInventoryItemToContainer,
                    inventory::encode_add_items(&root, &[item]),
                );
            }
        }
        self.sync_carry_change(actor);
        Ok(())
    }
}

impl Game {
    pub(super) fn loose_tile(
        &mut self,
        actor: i16,
        at: At,
        index: i16,
    ) -> Result<Tile, &'static str> {
        self.check_fixture_move_access(actor, at)?;
        let i = usize::try_from(index).map_err(|_| "invalid tile index")?;
        let map = self.map.as_ref().ok_or("map unavailable")?;
        let square = map.square(at.0, at.1, at.2).ok_or("missing tile square")?;
        let (sprite, source) = if let Some(local) = square.dynamic_slot(i) {
            let row = self
                .object_rows(at)
                .get(local)
                .ok_or("missing dynamic object")?;
            (row.visible_sprite(), Source::Built(row.id))
        } else {
            // Fire changes the sprite sent to the client. The map tombstone
            // must still identify the original object when loading a save.
            let original = *square.sprites.get(i).ok_or("missing map object")?;
            let sprite = self.fires.burnt_sprite(at, i).unwrap_or(original);
            (
                sprite,
                Source::Map {
                    slot: square.legacy_object_index(i),
                    original,
                },
            )
        };
        Ok(Tile {
            at,
            index,
            sprite,
            source,
        })
    }

    // One transaction covers removal, the empty pallet (when present) and every reward.
    pub(super) fn consume_tile(
        &mut self,
        tile: Tile,
        replacement: Option<&str>,
        edits: &[ItemEdit],
    ) -> Result<(), Reject> {
        let Tile {
            at, index, source, ..
        } = tile;
        let mut rows = self.objects_on_site(at);
        let mut extra = Vec::new();
        let mut removed = None;
        match source {
            Source::Built(id) => {
                let (local, row) = self
                    .dynamic_object(at, index.into())
                    .ok_or(Reject::NotInSource)?;
                if row.id != id || row.container().is_some() {
                    return Err(Reject::NotInSource);
                }
                rows.remove(local);
            }
            Source::Map { slot, original } => {
                let square = self.site(at).ok_or(Reject::NotInSource)?;
                let removal =
                    self.stage_authored_removal(at, index, slot, original, &square.sprites)?;
                extra = removal.writes;
                removed = Some((removal.object, removal.laundry));
            }
        }
        let add = if let Some(name) = replacement {
            let id = self
                .next_object_id()
                .ok_or(Reject::Unsupported("object IDs exhausted"))?;
            let sprite = self
                .map
                .as_ref()
                .and_then(|map| map.tiles().sprite_id(name))
                .ok_or(Reject::Unsupported("missing empty pallet"))?;
            let row = editor::plain(id, sprite, name.to_owned());
            rows.push(row.clone());
            Some(row)
        } else {
            None
        };
        let count = rows.len();
        if removed.is_none() || add.is_some() {
            self.commit_topology_edits(vec![(at, rows)], edits, extra, None)
                .map_err(Reject::Unsupported)?;
        } else {
            self.inventory.apply_item_edits(edits, extra)?;
        }
        if let Some((object, laundry)) = removed {
            self.finish_authored_removal(object, laundry);
        }
        self.tell_topology_removed(at, index as usize);
        if let Some(row) = add {
            if let Some(site) = self.site(at) {
                self.tell_topology_added(at, site.dynamic_index(count - 1), &row);
            }
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::fixtures::store_with_failure_injection;
    use nec_persist::MemoryStore;

    #[test]
    fn ground_pickup_time_uses_weight_and_the_stock_minimum_load() {
        assert_eq!(grab_time(1.0, 0.0, 8, 1.0), 960);
        assert_eq!(grab_time(40.0, 8.0, 8, 1.0), 7200);
        assert_eq!(grab_time(1.0, 9.0, 12, 0.5), 900);
        assert_eq!(grab_time(1.0, 18.0, 12, 2.0), 7200);
    }

    #[test]
    fn pallet_and_ground_pickups_recheck_the_object_and_commit_once() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let (store, fail) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 42));
        game.set_world(data.world.clone());
        game.prepare_character(1, "maker", 0, &[], &[], &[])
            .unwrap();
        game.slots.insert(1, 0);
        let at = (10703, 9252, 0);
        let pos = (10702.5, 9252.5, 0.0);
        assert!(game.player_ready(1, pos));
        let tiles = data.world.tiles();
        let place = |g: &mut Game, name: &str| {
            let row = editor::plain(
                g.next_object_id().unwrap(),
                tiles.sprite_id(name).unwrap(),
                name.into(),
            );
            g.commit_topology(at, vec![row], &[], vec![]).unwrap();
        };
        let root = ContainerId::PlayerInventory { player: 1 };
        let count = |g: &mut Game, name: &str| {
            let id = g.inventory.catalog().lookup(name).unwrap();
            g.inventory
                .items_in(&root)
                .unwrap()
                .iter()
                .filter(|i| i.registry_id() == id)
                .count()
        };
        for (i, n) in [
            (8, 20),
            (9, 20),
            (16, 20),
            (17, 20),
            (10, 40),
            (11, 40),
            (18, 40),
            (19, 40),
        ] {
            let s = tiles.sprite_id(&format!("vegetation_farm_01_{i}")).unwrap();
            let y = pallet(tiles, s).unwrap();
            assert_eq!((y.item, y.amount, y.replace), ("Base.HayTuft", n, None));
            assert!(tiles.containers_of(s).is_none());
        }
        let gold = pallet(
            tiles,
            tiles.sprite_id("location_military_knox_01_1").unwrap(),
        )
        .unwrap();
        assert_eq!(
            (gold.item, gold.amount, gold.replace),
            ("Base.GoldBar", 30, Some("location_military_knox_01_0"))
        );
        // Native 42.23.0 brickNormal request, stock42 frame 287.
        let hex="07010000000c495354616b65427269636b730000000000060100096368617261637465720800000001000670616c6c657407010001000029cf00002424000100067371756172650d000029cf0000242400010006737072697465010011636f6e737472756374696f6e5f30315f350100046974656d01000e426173652e436c6179427269636b010006616d6f756e74024034000000000000";
        let wire: Vec<_> = (0..hex.len())
            .step_by(2)
            .map(|p| u8::from_str_radix(&hex[p..p + 2], 16).unwrap())
            .collect();
        let request = timed_action::NetTimedAction::decode(&wire)
            .unwrap()
            .request
            .unwrap();
        place(&mut game, "construction_01_4");
        let job = game.prepare_gather(1, &request).unwrap();
        assert_eq!(job.duration, 4000);
        assert!(game.gather_job(1, at, 1, false).is_err());
        let mut bad = request.clone();
        let n = bad.arguments.len();
        bad.arguments[n - 8..].copy_from_slice(&1000f64.to_be_bytes());
        assert!(game.prepare_gather(1, &bad).is_err());
        game.positions.insert(1, (10710.5, 9252.5, 0.0));
        assert!(game.finish_gather(1, job.clone()).is_err());
        game.positions.insert(1, pos);
        place(&mut game, "construction_01_4");
        assert!(game.finish_gather(1, job).is_err());
        let job = game.prepare_gather(1, &request).unwrap();
        game.outbox.clear();
        fail();
        assert!(game.finish_gather(1, job.clone()).is_err());
        assert!(game.outbox.is_empty());
        assert_eq!(count(&mut game, "Base.ClayBrick"), 0);
        assert_eq!(game.object_rows(at)[0].name, "construction_01_4");
        game.finish_gather(1, job.clone()).unwrap();
        assert_eq!(game.object_rows(at)[0].name, "construction_01_5");
        assert!(game.finish_gather(1, job).is_err());
        assert_eq!(count(&mut game, "Base.ClayBrick"), 20);
        for (i, kind, amount, twigs) in [
            (8, "Base.Twigs", 1, false),
            (13, "Base.Stone2", 1, true),
            (22, "Base.LargeStone", 1, false),
            (23, "Base.FlatStone", 1, false),
            (24, "Base.Stone2", 1, false),
        ] {
            let y = cover(tiles, tiles.sprite_id(&format!("d_generic_1_{i}")).unwrap()).unwrap();
            assert_eq!((y.item, y.amount, y.twigs), (kind, amount, twigs));
        }
        // Twenty bricks weigh only 6. The first large stone still fits the
        // 50-unit inventory. A second one must be dropped on the actor's tile.
        let capacity = game.inventory.player_inventory_capacity(1).unwrap() as f32;
        for fits in [true, false] {
            let (_, _, load) = game.player_carry_sample(1).unwrap();
            assert_eq!(load + 40.0 <= capacity, fits);
            place(&mut game, "d_generic_1_22");
            let large = game.gather_job(1, at, 1, false).unwrap();
            game.finish_gather(1, large).unwrap();
            assert_eq!(count(&mut game, "Base.LargeStone"), 1);
        }
        assert!(game.object_rows(at).is_empty());
        let floor = ContainerId::Floor {
            x: 10702,
            y: 9252,
            z: 0,
            squares: vec![],
        };
        let drops = game.inventory.items_in(&floor).unwrap();
        assert_eq!(drops.len(), 1);
        assert_eq!(
            Some(drops[0].registry_id()),
            game.inventory.catalog().lookup("Base.LargeStone")
        );
    }
}
