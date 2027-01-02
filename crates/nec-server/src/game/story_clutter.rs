//! Forced commercial building stories, first streamed chunk only.
use super::Game;
use nec_game::{
    inventory::ItemEdit,
    loot::Rng,
    lua_table::{table_after, Value},
};
use nec_persist::{Key, StoreWrite};
use nec_proto::inventory::ContainerId;
use nec_world::Chunk;
use std::{collections::HashMap, io, path::Path};

impl Game {
    fn commit_clutter(
        &mut self,
        edits: &mut [ItemEdit],
        fills: &HashMap<i32, nec_game::inventory::SceneBag>,
        records: Vec<StoreWrite>,
        offsets: &HashMap<i32, (f32, f32, f32)>,
    ) -> Result<(), nec_game::inventory::Reject> {
        if fills.is_empty() {
            return self.inventory.commit_story_batch(edits, records, offsets);
        }
        self.commit_cache_with_cars(records, |inv, mut records, pick| {
            inv.fill_scene_bags(edits, fills, &mut records, pick)?;
            inv.commit_story_batch(edits, records, offsets)
        })
    }
}

#[derive(Default)]
pub(crate) struct Clutter {
    pub(super) zones: HashMap<&'static str, Vec<String>>,
    pub(super) roadside: [Vec<String>; 2],
    office: [Vec<String>; 4],
    pub(super) press_badge: String,
    pub(super) twiggy_license: String,
    dealer: Vec<String>,
    twiggy: Vec<String>,
    woodcraft: Vec<String>,
    oven_food: Vec<String>,
    pub(super) football_drinks: Vec<String>,
    pub(super) football_snacks: Vec<String>,
    pub(super) party: Vec<String>,
    pub(super) poker: Vec<String>,
    pub(super) hen_drinks: Vec<String>,
    pub(super) hen_snacks: Vec<String>,
    cafe: Vec<String>,
    salon: Vec<String>,
    dorm: Vec<String>,
    barn: Vec<String>,
    farm_storage: Vec<String>,
    medical: Vec<String>,
    home: HashMap<&'static str, Vec<String>>,
}

impl Clutter {
    pub(crate) fn load(media: &Path) -> io::Result<Self> {
        let src =
            std::fs::read_to_string(media.join(
                "lua/server/RandomizedWorldContent/StoryClutter/StoryClutter_Definitions.lua",
            ))?;
        let list = |name: &str| {
            let marker = format!("StoryClutter.{name} =");
            // Duplicate entries in the Lua arrays are weights.
            let entries: Vec<_> = table_after(&src, &marker)
                .into_iter()
                .flat_map(|t| t.array)
                .filter_map(|v| if let Value::Str(s) = v { Some(s) } else { None })
                .collect();
            if entries.is_empty() {
                return Err(io::Error::other(marker));
            }
            Ok(entries)
        };
        let pool = |name: &str| list(&format!("{name}Clutter"));
        let label = |file: &str, key: &str| -> io::Result<String> {
            let labels = nec_game::language::read(media, file)?;
            labels.get(key).cloned().ok_or_else(|| io::Error::other(format!("missing {key}")))
        };
        Ok(Self {
            zones: ["BBQ", "BeachParty", "Hoedown", "MurderScene", "NastyMattress",
                "OldShelter", "SadCampsite", "SurvivalistCampsite", "VanCamp"]
                .into_iter().map(|name| Ok((name, pool(name)?))).collect::<io::Result<_>>()?,
            roadside: [pool("DeadEnd")?, pool("RichJerk")?],
            press_badge: label("ItemName.json", "Base.PressID")?,
            twiggy_license: label("IG_UI.json", "IGUI_Document_Twiggys")?,
            office: [
                pool("OfficePen")?,
                pool("OfficePaperwork")?,
                pool("OfficeOther")?,
                pool("OfficeTreat")?,
            ],
            dealer: pool("OfficeCarDealer")?,
            twiggy: pool("Twiggy")?,
            woodcraft: pool("Woodcraft")?,
            oven_food: pool("OvenFood")?,
            party: pool("HouseParty")?,
            poker: pool("PokerNight")?,
            hen_drinks: list("HenDoDrinks")?,
            hen_snacks: list("HenDoSnacks")?,
            football_drinks: list("FootballNightDrinks")?,
            football_snacks: list("FootballNightSnacks")?,
            cafe: pool("Cafe")?,
            salon: pool("HairSalon")?,
            dorm: pool("Dorm")?,
            barn: pool("Barn")?,
            farm_storage: pool("FarmStorage")?,
            medical: pool("Medical")?,
            home: [
                "KitchenSink",
                "KitchenCounter",
                "KitchenStove",
                "BathroomSink",
                "Livingroom",
                "Bed",
                "Sidetable",
                "Pillow",
                "Kid",
                "Watch",
                "LaundryRoom",
                "Hall",
                "GarageStorage",
                "Grocery",
                "Judge",
            ]
            .into_iter()
            .map(|name| Ok((name, pool(name)?)))
            .collect::<io::Result<_>>()?,
        })
    }
}

fn pick<'a>(pool: &'a [String], rng: &mut Rng) -> &'a str {
    &pool[rng.below(pool.len() as u32) as usize]
}

fn offset(rng: &mut Rng) -> f32 {
    0.4 + rng.below(65536) as f32 * (0.4 / 65536.0)
}

#[derive(Clone, Copy, PartialEq)]
enum Dining {
    Pizza,
    Burgers,
    Crepes,
}

impl Dining {
    fn room(room: Option<&str>) -> Option<Self> {
        match room? {
            "pizzawhirled" | "italianrestaurant" => Some(Self::Pizza),
            "spiffo_dining" | "burgerkitchen" => Some(Self::Burgers),
            "pileocrepe" | "kitchen_crepe" => Some(Self::Crepes),
            _ => None,
        }
    }

    fn roll(self, rng: &mut Rng, mut add: impl FnMut(&'static str, &mut Rng)) {
        if rng.below(if self == Self::Crepes { 3 } else { 2 }) != 0 {
            return;
        }
        let utensils = match self {
            Self::Pizza => {
                add("Base.Pizza", rng);
                ["Base.PlasticFork", "Base.PlasticKnife"]
            }
            Self::Burgers => {
                for name in ["Base.Burger", "Base.Fries", "Base.Ketchup"] {
                    if rng.below(2) == 0 {
                        add(name, rng);
                    }
                }
                ["Base.PlasticFork", "Base.PlasticKnife"]
            }
            Self::Crepes => {
                let name = if rng.below(10000) <= 5854 {
                    "Base.PancakesRecipe"
                } else {
                    "Base.WafflesRecipe"
                };
                add(name, rng);
                ["Base.Fork", "Base.ButterKnife"]
            }
        };
        for name in utensils {
            if rng.below(3) == 0 {
                add(name, rng);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum BarSurface {
    Floor,
    Billiards,
    Table,
}

impl BarSurface {
    fn roll(self, rng: &mut Rng, mut add: impl FnMut(&'static str, &mut Rng)) {
        match self {
            Self::Floor => {
                if rng.below(160) == 0 {
                    add("Base.Dart", rng);
                }
            }
            Self::Billiards => {
                for name in ["Base.PoolBall", "Base.Poolcue"] {
                    if rng.below(3) == 0 {
                        add(name, rng);
                    }
                }
            }
            Self::Table if rng.below(2) == 0 => {
                if rng.below(3) == 0 {
                    add("Base.CigaretteSingle", rng);
                    if rng.below(2) == 0 {
                        add("Base.Matches", rng);
                    } else if rng.below(2) == 0 {
                        add("Base.LighterDisposable", rng);
                    }
                }
                // RBBar leaves two drink rolls and one snack roll empty.
                let drinks = ["Base.Whiskey", "Base.Wine", "Base.Wine2", "Base.BeerCan", "Base.BeerBottle"];
                if let Some(&name) = drinks.get(rng.below(7) as usize) {
                    add(name, rng);
                }
                if rng.below(3) == 0 {
                    let snacks = ["Base.Crisps", "Base.Crisps2", "Base.Crisps3", "Base.Crisps4",
                        "Base.Peanuts", "Base.ScratchTicket_Loser"];
                    if let Some(&name) = snacks.get(rng.below(7) as usize) {
                        add(name, rng);
                    }
                }
                if rng.below(4) == 0 {
                    add("Base.CardDeck", rng);
                }
            }
            _ => {}
        }
    }
}

mod building;
mod club;
mod household;
pub(super) use household::story_item;
mod home_floor;
impl Game {
    pub(crate) fn prepare_table_items(
        &mut self,
        wx: i32,
        wy: i32,
        chunk: &Chunk,
    ) -> io::Result<()> {
        self.prepare_building_items(wx, wy, chunk)?;
        if self.clutter.cafe.is_empty() {
            return Ok(());
        }
        self.prepare_table_pass(wx, wy, chunk, false)?;
        if chunk.squares.iter().any(|sq| Self::named_room(sq.room.as_deref())) {
            self.prepare_table_pass(wx, wy, chunk, true)?;
        }
        Ok(())
    }

    // A named room can be pending while unrelated tables in this chunk are ready.
    fn prepare_table_pass(&mut self, wx: i32, wy: i32, chunk: &Chunk, named: bool) -> io::Result<()> {
        let Some(world) = &self.map else {
            return Ok(());
        };
        let mut tables = chunk
            .squares
            .iter()
            .filter(|s| {
                !s.stock_nature && if named {
                    Self::named_room(s.room.as_deref())
                } else {
                    Dining::room(s.room.as_deref()).is_some() || matches!(
                        s.room.as_deref(),
                        Some("bar" | "office" | "cardealershipoffice" | "cafe" | "aesthetic"
                            | "medical" | "clinic" | "hospitalroom")
                    )
                }
            })
            .peekable();
        if tables.peek().is_none() {
            return Ok(());
        }
        let pass = if named { "named-tables" } else { "tables" };
        let marker = format!("story:{pass}:{wx}:{wy}");
        if self.inventory.store().try_meta(&marker)?.is_some() {
            return Ok(());
        }
        let existing = self.inventory.floor_items_in_chunk(wx, wy);
        let mut rng = Rng::new(self.zombie_seed ^ 0x7461626c6573 ^ ((wx as u64) << 32) ^ wy as u64);
        let mut edits = Vec::new();
        let mut offsets = HashMap::new();
        let mut buildings = HashMap::new();
        for sq in tables {
            let (x, y, z) = (wx * 8 + i32::from(sq.x), wy * 8 + i32::from(sq.y), sq.z);
            if existing
                .iter()
                .any(|((sx, sy, sz), _)| (*sx, *sy, i32::from(*sz)) == (sq.x, sq.y, z))
            {
                continue;
            }
            // Unlike office desks, these three stories allow other objects on the square.
            let themed = match sq.room.as_deref() {
                Some("nolansoffice") => Some((&self.clutter.dealer, "desk", 80, 50, 2)),
                Some("woodcraftset") => Some((&self.clutter.woodcraft, "desk", 80, 50, 2)),
                Some("barcountertwiggy") => Some((&self.clutter.twiggy, "counter", 50, 30, 1)),
                _ => None,
            };
            let bar = sq.room.as_deref() == Some("bar");
            let cafe = sq.room.as_deref() == Some("cafe");
            let salon = sq.room.as_deref() == Some("aesthetic");
            let clinic = matches!(sq.room.as_deref(), Some("medical" | "clinic" | "hospitalroom"));
            let dining = Dining::room(sq.room.as_deref());
            let special = salon || clinic || dining.is_some();
            let tiles = world.tiles();
            if special && sq.sprites.iter().any(|&s| tiles.water_source(s).is_some()) {
                continue;
            }
            let mut accessible = None;
            for (index, &sprite) in sq.sprites.iter().enumerate() {
                let mut bar_surface = None;
                let surface = if bar {
                    if sq.sprites.len() == 1 {
                        bar_surface = Some(BarSurface::Floor);
                        Some((0., false))
                    } else if tiles.sprite_id("recreational_01_6") == Some(sprite)
                        || tiles.sprite_id("recreational_01_7") == Some(sprite)
                    {
                        bar_surface = Some(BarSurface::Billiards);
                        let height = |key| tiles.moveable_by_id(sprite)
                            .and_then(|m| m.get(key)).and_then(|v| v.parse::<u8>().ok()).unwrap_or(0) as f32;
                        Some(((height("Surface") + height("ItemHeight")) / 96., false))
                    } else {
                        bar_surface = Some(BarSurface::Table);
                        tiles.story_table(sprite)
                    }
                } else if let Some((_, kind, ..)) = themed {
                    tiles.story_surface(sprite, kind)
                } else if special {
                    let Some(m) = tiles.moveable_by_id(sprite) else {
                        continue;
                    };
                    if (!salon && tiles.containers_of(sprite).is_some())
                        || (!clinic && m.get("BedType").is_some())
                        || m.get("FluidContainer").is_some()
                    {
                        continue;
                    }
                    let height = |k| m.get(k).and_then(|v| v.parse::<u8>().ok()).unwrap_or(0) as f32;
                    let h = (height("Surface") + height("ItemHeight")) / 96.;
                    if h <= 0. {
                        continue;
                    }
                    Some((h, false))
                } else {
                    tiles.story_table(sprite)
                };
                let Some((height, desk)) = surface else {
                    continue;
                };
                if special || bar || themed.is_some() {
                    // Stock accepts any of the eight adjacent standing squares.
                    let reachable = accessible.get_or_insert_with(|| building::adjacent(world, chunk, sq, x, y));
                    if !*reachable {
                        continue;
                    }
                }
                if self.fires.burnt_sprite((x, y, z), index).is_some() {
                    continue;
                }
                let Some(id) = world.building_id_at(x, y, z) else {
                    continue;
                };
                if named {
                    match self.inventory.store().try_meta(&Self::named_marker(id))?.as_deref() {
                        Some([1]) => {}
                        Some(_) => continue,
                        None => return Ok(()),
                    }
                }
                let (small, medical, club) = *buildings.entry(id).or_insert_with(|| {
                    let rooms = world.building_rooms(id);
                    (rooms.len() <= 500, rooms.iter().any(|(_, r)| {
                        matches!(r.name.as_str(), "medical" | "clinic")
                    }), rooms.iter().any(|(_, r)| r.name == "stripclub"))
                });
                if !small || (clinic && !medical) || (bar && club) {
                    continue;
                }
                let clear = desk && sq.sprites.len() == 2;
                let mut spawn = |name: &str, rng: &mut Rng| {
                    if !self.inventory.story_item_allowed(&self.sandbox, name) {
                        return;
                    }
                    // 42.22.2 RandomizedBuildingBase.trySpawnStoryItem(String, square,
                    // object) checks the requested item but passes PlasticFork to addWorldItem.
                    let name = if dining == Some(Dining::Pizza) {
                        if !self.inventory.story_item_allowed(&self.sandbox, "Base.PlasticFork") {
                            return;
                        }
                        "Base.PlasticFork"
                    } else {
                        name
                    };
                    let Some(reg) = self.inventory.catalog().lookup(name) else {
                        return;
                    };
                    let id = self.inventory.allocate_container_id();
                    let item = if bar || dining.is_some() || themed.is_some() {
                        self.inventory.build_table_item(reg, id)
                    } else {
                        self.inventory.build_item(reg, id)
                    };
                    let Some(mut item) = item else {
                        return;
                    };
                    // IsoWorldInventoryObject assigns a random angle when none was set.
                    // Keep the placement draw independent of later scene selection.
                    let mut angles = Rng::new(self.zombie_seed ^ id as u64);
                    let angle = if bar_surface == Some(BarSurface::Table) {
                        rng.below(360)
                    } else {
                        angles.below(360)
                    };
                    let _ = item.set_world_z_rotation(angle as f32);
                    let mut coordinate = || {
                        if salon {
                            0.5
                        } else if clinic {
                            0.4 + rng.below(65536) as f32 * (0.2 / 65536.0)
                        } else if bar || dining.is_some() {
                            0.3 + rng.below(65536) as f32 * (0.6 / 65536.0)
                        } else {
                            offset(rng)
                        }
                    };
                    offsets.insert(id, (coordinate(), coordinate(), height));
                    edits.push(ItemEdit {
                        container: ContainerId::Floor {
                            x,
                            y,
                            z: z as i8,
                            squares: Vec::new(),
                        },
                        remove: None,
                        insert: Some(item),
                    });
                };
                if salon {
                    if rng.below(3) == 0 {
                        spawn(pick(&self.clutter.salon, &mut rng), &mut rng);
                    }
                } else if clinic {
                    if rng.below(2) == 0 {
                        for _ in 0..=rng.below(2) {
                            spawn(pick(&self.clutter.medical, &mut rng), &mut rng);
                        }
                    }
                } else if let Some(restaurant) = dining {
                    restaurant.roll(&mut rng, spawn);
                } else if let Some(surface) = bar_surface {
                    surface.roll(&mut rng, spawn);
                } else if cafe {
                    if rng.below(3) == 0 {
                        spawn("Base.MugWhite", &mut rng)
                    }
                    if clear && rng.below(100) < 40 {
                        spawn(pick(&self.clutter.cafe, &mut rng), &mut rng);
                        if rng.below(100) < 40 {
                            spawn(pick(&self.clutter.cafe, &mut rng), &mut rng)
                        }
                    }
                } else if let Some((pool, _, chance, extra, count)) = themed {
                    if desk && rng.below(100) < chance {
                        spawn(pick(pool, &mut rng), &mut rng);
                        if rng.below(100) < extra {
                            for _ in 0..count {
                                spawn(pick(pool, &mut rng), &mut rng);
                            }
                        }
                    }
                } else if clear && rng.below(2) == 0 {
                    for (pool, chance) in self.clutter.office.iter().zip([66, 66, 66, 20]) {
                        if rng.below(100) < chance {
                            spawn(pick(pool, &mut rng), &mut rng)
                        }
                    }
                }
            }
        }
        self.inventory
            .commit_story_items(
                &edits,
                StoreWrite::put(Key::Meta(marker), vec![1]),
                &offsets,
            )
            .map_err(|e| io::Error::other(format!("table items: {e:?}")))
    }
}

#[test]
fn office_and_cafe_tables_are_rolled_once() {
    use nec_world::ChunkLookup;
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let (store, fail) =
        nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
    let mut game = Game::new(data.inventory(store, 82));
    game.set_world(data.world.clone());
    game.setup_m7_options("", None, Some(&media)).unwrap();
    assert_eq!(game.console_command("reloadlua StoryClutter_Definitions.lua"), "Lua file reloaded");
    let mut counts = [0, 0];
    let mut failed = false;
    for wx in 1006..1011 {
        for wy in 1449..1454 {
            let ChunkLookup::Chunk(chunk) = data.world.lookup_chunk(wx, wy) else {
                continue;
            };
            if !failed
                && chunk
                    .squares
                    .iter()
                    .any(|s| s.room.as_deref() == Some("office"))
            {
                fail();
                assert!(game.prepare_table_items(wx, wy, &chunk).is_err());
                assert!(game.inventory.floor_items_in_chunk(wx, wy).is_empty());
                assert!(game
                    .inventory
                    .store()
                    .meta(&format!("story:tables:{wx}:{wy}"))
                    .is_none());
                failed = true;
            }
            game.prepare_table_items(wx, wy, &chunk).unwrap();
            let floor = game.inventory.floor_items_in_chunk(wx, wy);
            for ((x, y, z), items) in &floor {
                let sq = chunk
                    .squares
                    .iter()
                    .find(|s| (s.x, s.y, s.z) == (*x, *y, i32::from(*z)))
                    .unwrap();
                counts[usize::from(sq.room.as_deref() == Some("cafe"))] += items.len();
                for item in items {
                    let (u, v, h) = item.offset;
                    assert!((0.4..0.8).contains(&u) && (0.4..0.8).contains(&v));
                    assert!(sq.sprites.iter().any(|s| data
                        .world
                        .tiles()
                        .story_table(*s)
                        .is_some_and(|t| t.0 == h)));
                }
            }
            game.prepare_table_items(wx, wy, &chunk).unwrap();
            assert_eq!(floor, game.inventory.floor_items_in_chunk(wx, wy));
        }
    }
    assert!(failed);
    assert!(counts.iter().all(|n| *n > 0), "{counts:?}");
}

#[test]
fn named_story_surfaces_use_installed_pools_and_keep_item_ids() {
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let path = std::env::temp_dir().join(format!(
        "necrod-named-tables-{}-{}.db",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    let open = || {
        let store = nec_persist::SqliteStore::open(&path).unwrap();
        let mut game = Game::new(data.inventory(Box::new(store), 82));
        game.set_world(data.world.clone());
        game.set_zombie_seed(52649515); // Matched live run.
        game.clutter = Clutter::load(&media).unwrap();
        game
    };
    let mut game = open();
    let mut saved = HashMap::new();
    for (name, x, y) in [
        ("nolansoffice", 11690, 8385),
        ("woodcraftset", 12648, 1900),
        ("barcountertwiggy", 12061, 6791),
        ("mayorwestpointoffice", 11953, 6882),
        ("joanstudio", 12632, 1884),
        ("jackiejayestudio", 12482, 3912),
    ] {
        let mut count = 0;
        let level = i32::from(matches!(name,"woodcraftset"|"mayorwestpointoffice"|"joanstudio"));
        let id = data.world.building_id_at(x,y,level).unwrap();
        game.inventory.store_mut().set_meta(&Game::named_marker(id), &[1]).unwrap();
        for wx in (x - 8) / 8..=(x + 17) / 8 {
            for wy in (y - 8) / 8..=(y + 10) / 8 {
                let Some(chunk) = data.world.chunk(wx, wy) else { continue };
                game.prepare_table_items(wx, wy, &chunk).unwrap();
                let floor = game.inventory.floor_items_in_chunk(wx, wy);
                for ((i, j, z), items) in &floor {
                    let sq = chunk.squares.iter()
                        .find(|s| (s.x, s.y, s.z) == (*i, *j, i32::from(*z))).unwrap();
                    if sq.room.as_deref() != Some(name) {
                        continue;
                    }
                    for item in items {
                        count += 1;
                        let info = game.inventory.catalog().info(item.record.registry_id()).unwrap();
                        let c = &game.clutter;
                        // Some installed lists use unqualified script names.
                        let contains = |pool: &Vec<String>| pool.iter().any(|entry| {
                            game.inventory.catalog().lookup(entry) == Some(item.record.registry_id())
                        });
                        assert!(match name {
                            "nolansoffice" => contains(&c.dealer),
                            "woodcraftset" => contains(&c.woodcraft),
                            "barcountertwiggy" => contains(&c.twiggy),
                            _ => c.office.iter().any(contains),
                        }, "{name}: {}", info.full_type);
                        let (u, v, h) = item.offset;
                        assert!((0.4..0.8).contains(&u) && (0.4..0.8).contains(&v));
                        let kind = if name == "barcountertwiggy" { "counter" } else { "desk" };
                        assert!(sq.sprites.iter().any(|&s| {
                            data.world.tiles().story_surface(s, kind) == Some((h, true))
                        }));
                    }
                }
                game.prepare_table_items(wx, wy, &chunk).unwrap();
                assert_eq!(floor, game.inventory.floor_items_in_chunk(wx, wy));
                if !floor.is_empty() {
                    saved.insert((wx, wy), floor);
                }
            }
        }
        assert!(count > 0, "{name}");
    }
    drop(game);
    let mut cold = open();
    for ((wx, wy), floor) in saved {
        let chunk = data.world.chunk(wx, wy).unwrap();
        assert_eq!(floor, cold.inventory.floor_items_in_chunk(wx, wy));
        cold.prepare_table_items(wx, wy, &chunk).unwrap();
        assert_eq!(floor, cold.inventory.floor_items_in_chunk(wx, wy));
    }
    drop(cold);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn salon_and_clinic_use_different_offsets_and_keep_item_ids() {
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 82));
    game.set_world(data.world.clone());
    game.clutter = Clutter::load(&media).unwrap();
    let mut counts = [0, 0];
    for wx in 1009..=1012 {
        for wy in 1440..=1444 {
            let Some(chunk) = data.world.chunk(wx, wy) else {
                continue;
            };
            game.prepare_table_items(wx, wy, &chunk).unwrap();
            let floor = game.inventory.floor_items_in_chunk(wx, wy);
            for ((x, y, z), items) in &floor {
                let sq = chunk.squares.iter()
                    .find(|s| (s.x, s.y, s.z) == (*x, *y, i32::from(*z))).unwrap();
                for item in items {
                    let (u, v, h) = item.offset;
                    match sq.room.as_deref() {
                        Some("aesthetic") => {
                            counts[0] += 1;
                            assert_eq!((u, v), (0.5, 0.5));
                        }
                        Some("medical" | "clinic" | "hospitalroom") => {
                            counts[1] += 1;
                            assert!((0.4..0.6).contains(&u) && (0.4..0.6).contains(&v));
                        }
                        _ => continue,
                    }
                    assert!(h > 0.);
                }
            }
            game.prepare_table_items(wx, wy, &chunk).unwrap();
            assert_eq!(floor, game.inventory.floor_items_in_chunk(wx, wy));
        }
    }
    assert!(counts.iter().all(|n| *n > 0), "{counts:?}");
}

#[test]
fn restaurant_story_items_use_stock_helpers_and_age_before_streaming() {
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 82));
    game.set_world(data.world.clone());
    game.clutter = Clutter::load(&media).unwrap();
    game.inventory.set_food_clock(96., 3);
    let burger = game.inventory.catalog().lookup("Base.Burger").unwrap();
    let meal = game.inventory.build_table_item(burger, 42).unwrap();
    assert!(meal.food().unwrap().age >= 4.);
    let mut breakfast = std::collections::BTreeSet::new();
    let mut rng = Rng::new(44);
    for _ in 0..256 {
        Dining::Crepes.roll(&mut rng, |name, _| {
            assert!(game.inventory.catalog().lookup(name).is_some(), "{name}");
            breakfast.insert(name);
        });
    }
    assert_eq!(breakfast.len(), 4);
    let mut counts = [0, 0];
    for wx in 1008..=1010 {
        for wy in 1413..=1418 {
            let Some(chunk) = data.world.chunk(wx, wy) else {
                continue;
            };
            game.prepare_table_items(wx, wy, &chunk).unwrap();
            let floor = game.inventory.floor_items_in_chunk(wx, wy);
            for ((x, y, z), items) in &floor {
                let sq = chunk.squares.iter()
                    .find(|s| (s.x, s.y, s.z) == (*x, *y, i32::from(*z))).unwrap();
                for item in items {
                    let info = game.inventory.catalog().info(item.record.registry_id()).unwrap();
                    match Dining::room(sq.room.as_deref()) {
                        Some(Dining::Pizza) => {
                            counts[0] += 1;
                            assert_eq!(info.full_type, "Base.PlasticFork");
                        }
                        Some(Dining::Burgers) => counts[1] += 1,
                        _ => continue,
                    }
                    let (u, v, h) = item.offset;
                    assert!(h > 0. && (0.3..0.9).contains(&u) && (0.3..0.9).contains(&v));
                }
            }
            game.prepare_table_items(wx, wy, &chunk).unwrap();
            assert_eq!(floor, game.inventory.floor_items_in_chunk(wx, wy));
        }
    }
    assert!(counts.iter().all(|n| *n > 0), "{counts:?}");
    assert!(Dining::room(Some("dining_crepe")).is_none());
    assert!(matches!(Dining::room(Some("kitchen_crepe")), Some(Dining::Crepes)));
    let mut filtered = nec_game::population::Sandbox::parse("SandboxVars = {\n FoodLootNew = 0,\n}");
    filtered.remove_story_loot = true;
    game.inventory.configure_loot(&filtered, true);
    assert!(!game.inventory.story_item_allowed(&filtered, "Base.Burger"));
    filtered.remove_story_loot = false;
    assert!(game.inventory.story_item_allowed(&filtered, "Base.Burger"));
    game.inventory.configure_loot(&game.sandbox, true);
    game.sandbox.remove_story_loot = true;
    game.sandbox.loot_item_removal_list = "Pizza".into();
    game.inventory.configure_loot(&game.sandbox, false);
    assert!(!game.inventory.story_item_allowed(&game.sandbox, "Base.Pizza"));
    assert!(game.inventory.story_item_allowed(&game.sandbox, "Base.PlasticFork"));
    game.sandbox.loot_item_removal_list = "Base.PlasticFork".into();
    game.inventory.configure_loot(&game.sandbox, false);
    assert!(!game.inventory.story_item_allowed(&game.sandbox, "Base.PlasticFork"));
}

#[test]
fn bar_tables_billiards_and_floor_each_use_their_own_pool() {
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 82));
    game.set_world(data.world.clone());
    game.clutter = Clutter::load(&media).unwrap();
    let mut rng = Rng::new(197);
    for (surface, expected) in [(BarSurface::Floor, 1), (BarSurface::Billiards, 2), (BarSurface::Table, 15)] {
        let mut pool = std::collections::BTreeSet::new();
        for _ in 0..4096 {
            surface.roll(&mut rng, |name, _| {
                assert!(game.inventory.catalog().lookup(name).is_some(), "{name}");
                pool.insert(name);
            });
        }
        assert_eq!(pool.len(), expected, "{pool:?}");
    }
    let mut count = 0;
    for wx in 1344..=1346 {
        for wy in 1317..=1319 {
            let Some(chunk) = data.world.chunk(wx, wy) else {
                continue;
            };
            game.prepare_table_items(wx, wy, &chunk).unwrap();
            let floor = game.inventory.floor_items_in_chunk(wx, wy);
            for ((x, y, z), items) in &floor {
                let sq = chunk.squares.iter()
                    .find(|s| (s.x, s.y, s.z) == (*x, *y, i32::from(*z))).unwrap();
                if sq.room.as_deref() == Some("bar") {
                    count += items.len();
                    for item in items {
                        assert!(item.ignore_remove_sandbox);
                        let (u, v, _) = item.offset;
                        assert!((0.3..0.9).contains(&u) && (0.3..0.9).contains(&v));
                    }
                }
            }
            game.prepare_table_items(wx, wy, &chunk).unwrap();
            assert_eq!(floor, game.inventory.floor_items_in_chunk(wx, wy));
        }
    }
    assert!(count > 0);
}
