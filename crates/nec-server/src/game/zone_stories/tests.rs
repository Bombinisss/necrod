use super::*;
use crate::game::{animals::AnimalRules, vehicles::VehicleRules};
use nec_game::vehicle_content::VehicleContent;
#[test]
fn zone_eligibility_and_exact_names() {
    let media = nec_game::find_media_dir().unwrap();
    let src = std::fs::read_to_string(media.join("maps/Muldraugh, KY/objects.lua")).unwrap();
    let sites = src
        .lines()
        .filter_map(|line| Site::parse("Muldraugh, KY", line))
        .collect::<Vec<_>>();
    assert_eq!(sites.len(), 171);
    let absent = RULES
        .into_iter()
        .filter(|r| !sites.iter().any(|s| s.eligible(r, 31)))
        .map(|r| r.kind)
        .collect::<HashSet<_>>();
    assert_eq!(absent, HashSet::from([Duke, JackieJaye, KirstyKormick]));
    let mut rng = Rng::new(1);
    for site in &sites {
        assert!(site.choose(1, 30, &mut rng).is_none());
        if site.name == "Baseball" {
            assert_eq!(site.choose(2, 0, &mut rng).unwrap().kind, Baseball);
        }
        if site.name == "KirstyCormick" {
            assert!(site.choose(7, 30, &mut rng).is_none());
        }
    }
    for r in RULES {
        let site = Site {
            key: String::new(),
            name: r.names[0].to_owned(),
            x: 1,
            y: 1,
            w: 20,
            h: 20,
        };
        assert!(site.eligible(&r, r.day));
        if r.day > 0 {
            assert!(!site.eligible(&r, r.day - 1));
        }
    }
}
#[test]
fn zone_publication_and_reentry() {
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let content = Arc::new(VehicleContent::load(&media, "Muldraugh, KY"));
    let tiles = data.world.tiles();
    // At the HogWild site the stock server converts the authored plant to
    // d_plants_1 before clearing. Its slot still blocks an extra-free draw.
    let site = data.world.square(10683, 11169, 0).unwrap();
    let plant = site.sprites[1];
    assert_eq!(tiles.sheet_of(plant), Some(("vegetation_groundcover_01", 22)));
    assert!(!super::super::outdoor::cleared_vegetation(tiles, plant));
    for (x, y) in [(11529, 10960), (4357, 7713)] {
        let bush = data.world.square(x, y, 0).unwrap().sprites[1];
        assert!(tiles.is_authored_foliage(bush));
        assert!(!super::super::outdoor::cleared_vegetation(tiles, bush));
    }
    let fresh = |animals| {
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 523));
        game.set_world(data.world.clone());
        game.set_outfits(data.outfit_items.clone(), data.population.table.clone());
        game.live_population = Arc::new(data.population.clone());
        game.clutter = crate::game::story_clutter::Clutter::load(&media).unwrap();
        if animals {
            game.load_animals(Some(&media), "Muldraugh, KY", AnimalRules::default())
                .unwrap();
        }
        game.set_vehicle_content(content.clone(), VehicleRules::default())
            .unwrap();
        game
    };
    let mut game = fresh(false);
    game.load_story_zones(&media, "Muldraugh, KY").unwrap();
    game.positions.insert(1, (13708., 1960., 0.));
    let chunk = (13702 / 8, 1954 / 8);
    let site = game.story_zones.chunks[&chunk]
        .iter()
        .find(|s| s.name == "MusicFestStage")
        .unwrap()
        .clone();
    game.prepare_story_zones(chunk.0, chunk.1).unwrap();
    assert_eq!(game.zombies.len(), 5);
    let initial = game.inventory.floor_items_in_chunk(chunk.0, chunk.1);
    game.prepare_story_zones(chunk.0, chunk.1).unwrap();
    assert_eq!(game.zombies.len(), 5);
    assert_eq!(
        game.inventory.floor_items_in_chunk(chunk.0, chunk.1).len(),
        initial.len()
    );
    game.prepare_story_zones(chunk.0 + 1, chunk.1).unwrap();
    assert!(game.story_zones.done.contains(&site.key));
    let n = game.zombies.len();
    assert_eq!(n, 5);
    game.load_story_zones(&media, "Muldraugh, KY").unwrap();
    game.prepare_story_zones(chunk.0, chunk.1).unwrap();
    assert_eq!(game.zombies.len(), n);
    let frank = (12590 / 8, 4071 / 8);
    game.positions.insert(1, (12590., 4071., 0.));
    game.update_loaded_server_cells();
    game.prepare_story_zones(frank.0, frank.1).unwrap();
    game.prepare_story_zones(frank.0, frank.1).unwrap();
    assert_eq!(game.zombies.len(), n);
    game.positions.insert(1, (13010., 1565., 0.));
    game.update_loaded_server_cells();
    assert!(game
        .story_zones
        .pending
        .values()
        .any(|p| p.first_chunk.is_none()));
    // On the installed forest map, trees used to cut holes in two adjacent tents.
    let mut camp = fresh(false);
    camp.positions.insert(1, (7362., 5231., 0.));
    camp.update_loaded_server_cells();
    let mut outdoor = Outdoor::default();
    let mut at = Vec::new();
    for x in 7363..=7364 {
        for y in 5226..=5229 {
            let square = (x, y, 0);
            let name = format!("camping_04_{}", 32 + (x - 7363) * 4 + 5229 - y);
            outdoor.prop(&camp, square, &name);
            at.push(square);
        }
    }
    assert_eq!(outdoor.tiles.len(), 8);
    data.world.with_square_reads(|| {
        outdoor
            .publish(&mut camp, "story:zone:test:forest-clearing", vec![])
            .unwrap();
    });
    for square in at {
        assert_eq!(camp.object_rows(square).len(), 1, "{square:?}");
        let sq = data.world.square(square.0, square.1, 0).unwrap();
        assert!(data.world.tiles().movement_tree(&sq.sprites).is_none());
        assert!(data.world.tiles().has_floor(&sq.sprites));
    }
    // Dense groundcover left only one free tile without cleanSquareAndNeighbors.
    let mut forest = fresh(false);
    let rule = RULES.into_iter().find(|r| r.kind == ForestCampEaten).unwrap();
    let site = Site { key:"story:zone:test:dense".into(), name:"Forest".into(), x:7389,y:6743,w:20,h:30 };
    let mut scene = Plan { site:&site,rule,origin:(7396,6760,0),out:Outdoor::default(),car:None,shelters:0,rng:Rng::new(73) };
    scene.populate(&mut forest).unwrap();
    assert_eq!(scene.out.packets.len(),1);
    assert!((4..=7).contains(&scene.out.residents.len()));
    assert!(scene.out.edits.len() >= 5);
    // The pair of grave tiles on the stock 4129,7026 sample erased the
    // earlier body marks. Drops made after the grave keep theirs.
    data.world.with_square_reads(|| {
        for (i,after) in [false,true].into_iter().enumerate() {
            let mut game = fresh(false);
            let mut plan = Outdoor::default();
            let key = format!("story:zone:test:grave-stains-{i}");
            let at = (4129,7026,0);
            plan.stain(at,321,20);
            plan.prop(&game,(4128,7025,0),"location_community_cemetary_01_32");
            plan.prop(&game,(4129,7025,0),"location_community_cemetary_01_33");
            if after { plan.stain(at,123,15); }
            plan.publish(&mut game,&key,vec![]).unwrap();
            game.resume_outdoor(&key).unwrap();
            let count = game.floor_blood_splats(4129/8,7026/8).len();
            assert_eq!(count,if after {15} else {0});
        }
    });
    data.world.with_square_reads(|| {
        let mut game = fresh(false);
        let rule = RULES.into_iter().find(|r| r.kind == RockerParty).unwrap();
        let site = Site {
            key: "story:zone:rocker".into(),
            name: "Forest".into(),
            x: 13000, y: 1552, w: 20, h: 20,
        };
        let mut bags = HashSet::new();
        let mut layouts = HashSet::new();
        let mut pallets = HashSet::new();
        let mut radio_covered = HashSet::new();
        for seed in 1..=96 {
            let mut scene = Plan {
                site: &site, rule, origin: (13010, 1565, 0),
                out: Outdoor::default(), car: None, shelters: 0, rng: Rng::new(seed),
            };
            scene.populate(&mut game).unwrap();
            let out = &scene.out;
            let east: Vec<_> = out.tiles.iter().filter(|(at, _)| *at == (13012, 1565, 0)).collect();
            assert_eq!(east.len(), 1);
            let covered = east[0].1 != tiles.sprite_id("appliances_radio_01_8").unwrap();
            if covered {
                assert!(matches!(tiles.sheet_of(east[0].1), Some(("camping_02" | "camping_01" | "camping_04", _))));
            }
            radio_covered.insert(covered);
            assert!(matches!(tiles.sheet_of(out.tiles[0].1), Some(("camping_01", 6) | ("camping_03", 19))));
            assert_eq!(out.tiles[0].0, scene.origin);
            assert!(matches!(out.edits[0].container, nec_proto::inventory::ContainerId::Floor { x: 13010, y: 1565, .. }));
            let catalog = game.inventory.catalog();
            let center = out.edits[0].insert.as_ref().unwrap().registry_id();
            assert!(pools::ROCKER_PARTY_FIRE.iter().any(|name| catalog.lookup(name) == Some(center)));
            let bag = ["Base.Bag_Schoolbag", "Base.Bag_Schoolbag_Patches", "Base.Cooler", "Base.Bag_Schoolbag_Travel"]
                .into_iter().find(|name| out.edits.iter().any(|e| e.insert.as_ref()
                    .is_some_and(|item| Some(item.registry_id()) == catalog.lookup(name))));
            if bag == Some("Base.Bag_Schoolbag_Travel") {
                assert!(out.car_props.is_empty());
            }
            bags.insert(bag);
            layouts.insert((scene.car.is_some(), out.tiles.len() > 2));
            assert!(out.car_props.is_empty() || scene.car.is_some());
            pallets.insert(out.car_props.len());
            for e in out.edits.iter().skip(1) {
                if let nec_proto::inventory::ContainerId::Floor { x, y, .. } = e.container {
                    assert!(out.packets.iter().all(|z| (z.x.floor() as i32, z.y.floor() as i32) != (x, y)));
                }
            }
        }
        assert_eq!(radio_covered, HashSet::from([false, true]));
        assert_eq!(bags.len(), 5, "{bags:?}");
        assert_eq!(layouts.len(), 4);
        assert_eq!(pallets, HashSet::from([0, 1, 2]));
    });
    // Stock cleans the center only when installing a pit or campfire.
    data.world.with_square_reads(|| {
        let mut game = fresh(false);
        for kind in [BBQParty, BeachParty] {
            let rule = RULES.into_iter().find(|r| r.kind == kind).unwrap();
            let site = Site {
                key: format!("story:zone:party:{kind:?}"),
                name: "Lake".into(),
                x: 13000, y: 1552, w: 20, h: 20,
            };
            let mut variants = HashSet::new();
            for seed in 1..=32 {
                let mut scene = Plan {
                    site: &site, rule, origin: (13010, 1565, 0),
                    out: Outdoor::default(), car: None, shelters: 0, rng: Rng::new(seed),
                };
                scene.populate(&mut game).unwrap();
                let center = scene.out.tiles.iter().find_map(|&(at, sprite)| {
                    (at == scene.origin).then(|| tiles.sheet_of(sprite)).flatten()
                        .filter(|(sheet, _)| *sheet != "furniture_seating_outdoor_01")
                });
                let cleared = matches!(center, Some(("camping_01", 6) | ("camping_03", 19)));
                if cleared {
                    assert!(scene.out.clean_squares.contains(&scene.origin));
                } else {
                    assert!(scene.out.clean_squares.iter().all(|at| scene.out.tiles.iter().any(|(pos, _)| pos == at)));
                }
                let positions: HashSet<_> = scene.out.tiles.iter().map(|(at, _)| *at).collect();
                assert_eq!(positions.len(), scene.out.tiles.len());
                variants.insert(center);
            }
            let pit = Some(("camping_03", 19));
            if kind == BBQParty {
                assert_eq!(variants, HashSet::from([pit, Some(("appliances_cooking_01", 35))]));
            } else {
                assert_eq!(variants, HashSet::from([None, pit, Some(("camping_01", 6))]));
            }
        }
    });
    // A real Lake site with a composter already on the barbecue square.
    let mut lake = fresh(false);
    lake.positions.insert(1, (10213., 6795., 0.));
    lake.update_loaded_server_cells();
    let at = (10213, 6794, 0);
    let mut layout = Outdoor::default();
    layout.prop(&lake, at, "appliances_cooking_01_35");
    layout.publish(&mut lake, "story:zone:test:grill", vec![]).unwrap();
    assert_eq!(lake.site(at).unwrap().dynamic_index(0), 2);
    assert_eq!(lake.object_rows(at)[0].container(), Some(("barbecue".into(), 15)));
    data.world.with_square_reads(|| {
        let mut game = fresh(false);
        let site = Site {
            key: "story:zone:vehicle-camps".into(), name: "Forest".into(),
            x: 13000, y: 1552, w: 20, h: 20,
        };
        let build = |kind, seed| Plan {
            site: &site,
            rule: RULES.into_iter().find(|r| r.kind == kind).unwrap(),
            origin: (13010, 1565, 0),
            out: Outdoor::default(), car: None, shelters: 0, rng: Rng::new(seed),
        };
        // The dirt border clears this grass before the next extra-free draw.
        let mut edge = build(NastyMattress, 1);
        let near = (11547, 11171, 0);
        assert!(!edge.free_square(&game, near, true, false));
        edge.replace_tile(&game, (11547, 11170, 0), "carpentry_02_78");
        assert!(edge.free_square(&game, near, true, false));
        let mut bags = 0;
        let mut orientations = HashSet::new();
        let mut counts = HashSet::new();
        for seed in 1..=64 {
            let mut dance = build(HillbillyHoedown, seed);
            dance.populate(&mut game).unwrap();
            let farmers = &dance.out.packets;
            assert!((3..=4).contains(&farmers.len()));
            let square = (farmers[0].x.floor(), farmers[0].y.floor());
            assert!(farmers.iter().all(|p| (p.x.floor(), p.y.floor()) == square));
            let bag_id = game.inventory.catalog().lookup("Base.EmptySandbag").unwrap();
            for bag in dance.out.edits.iter().filter_map(|e| e.insert.as_ref())
                .filter(|item| item.registry_id() == bag_id) {
                let items = bag.bag().unwrap().contents.items;
                assert!((2..=4).contains(&items.len()));
                assert!(items.iter().all(|item| pools::HILLBILLY_HOEDOWN_BAG.iter().any(|name|
                    game.inventory.catalog().lookup(name) == Some(item.registry_id()))));
                bags += 1;
            }
            let mut mattress = build(NastyMattress, seed);
            mattress.populate(&mut game).unwrap();
            let out = mattress.out;
            let [(a, left), (b, right)] = out.tiles.as_slice() else { panic!("mattress pair") };
            let tiles = data.world.tiles();
            match (tiles.sheet_of(*left), tiles.sheet_of(*right)) {
                (Some(("carpentry_02", 76)), Some(("carpentry_02", 77))) => {
                    assert_eq!(*a, (b.0 - 1, b.1, 0));
                    assert!((13006..=13008).contains(&b.0) && (1564..=1566).contains(&b.1));
                }
                (Some(("carpentry_02", 79)), Some(("carpentry_02", 78))) => {
                    assert_eq!(*a, (b.0, b.1 - 1, 0));
                    assert!((13009..=13011).contains(&b.0) && (1561..=1563).contains(&b.1));
                }
                _ => panic!("wrong mattress sprites"),
            }
            orientations.insert(*left);
            assert!(out.clean_squares.contains(a) && out.clean_squares.contains(b));
            let mut occupied = HashSet::from([*a, *b]);
            assert!((3..=6).contains(&out.edits.len()));
            for e in &out.edits {
                let nec_proto::inventory::ContainerId::Floor { x, y, .. } = e.container else { panic!() };
                assert!(occupied.insert((x, y, 0)));
            }
            for placed in [true, false] {
                let mut camp = build(SadCamp, seed);
                camp.populate(&mut game).unwrap();
                counts.insert(camp.shelters);
                let n = (camp.shelters + u32::from(placed)) as usize;
                camp.finish_vehicle_camp(&mut game, placed, |_| false).unwrap();
                assert!((1 + n / 2..=1 + n).contains(&camp.out.packets.len()));
                assert!(camp.out.packets.iter().all(|actor| {
                    nec_game::outfit_table::unpack(actor.outfit_id).1 ==
                        nec_game::outfit_table::unpack(camp.out.packets[0].outfit_id).1
                }));
                let mut van = build(SexyTime, seed);
                van.populate(&mut game).unwrap();
                van.finish_vehicle_camp(&mut game, placed, |(x, _, _)| x < 13010).unwrap();
                assert_eq!(van.out.packets.len(), if placed { 2 } else { 0 });
                assert_eq!(van.out.edits.len(), if placed { 6 } else { 0 });
                for (actor, items) in van.out.packets.iter().zip(van.out.edits.chunks_exact(3)) {
                    assert!(actor.x >= 13010. && actor.x < 13014.);
                    assert!(items.iter().all(|e| matches!(e.container,
                        nec_proto::inventory::ContainerId::Floor { x, y, .. }
                        if (x,y) == (actor.x.floor() as i32, actor.y.floor() as i32))));
                }
            }
        }
        assert!((1..64).contains(&bags));
        assert_eq!(orientations.len(), 2);
        assert_eq!(counts, HashSet::from([1, 2, 3, 4]));
        let mut game = fresh(false);
        game.positions.insert(1, (13010., 1565., 0.));
        game.update_loaded_server_cells();
        for (i, dx) in [0, 0, 9].into_iter().enumerate() {
            let mut van = build(SexyTime, 11 + i as u64);
            van.origin.0 += dx;
            van.populate(&mut game).unwrap();
            game.publish_zone_scene(van, &format!("story:zone:test:van{i}"), SexyTime).unwrap();
            assert!(game.story_zones.ambulance_key_given);
            assert_eq!(game.zombies.len(), if i < 2 { 2 } else { 4 });
            assert_eq!(game.story_keys.values().flatten().filter(|item| item.key().is_some()).count(), 1);
        }
    });
    // Controlled dispatch of every kind over clear ground, with distinct identities.
    data.world.with_square_reads(|| {
        let mut seen = HashSet::new();
        for (i, rule) in RULES.into_iter().enumerate() {
            let mut game = fresh(matches!(
                rule.kind,
                AttachedAnimal | EscapedAnimal | EscapedHerd | HogWild | OrphanedFawn | HunterCamp | OccultActivity
            ));
            game.positions.insert(1, (13010., 1565., 0.));
            let key = format!("story:zone:test:{:?}", rule.kind);
            let site = Site {
                key: key.clone(),
                name: rule.names[0].into(),
                x: 13000,
                y: 1552,
                w: 20,
                h: 20,
            };
            let mut scene = Plan {
                site: &site,
                rule,
                origin: (13010, 1565, 0),
                out: Outdoor::default(),
                car: None, shelters: 0,
                rng: Rng::new(123 + i as u64),
            };
            scene.populate(&mut game).unwrap();
            let out = &scene.out;
            assert!(
                !out.packets.is_empty()
                    || !out.tiles.is_empty()
                    || !out.edits.is_empty()
                    || !out.residents.is_empty()
                    || scene.car.is_some(),
                "{key}"
            );
            if matches!(rule.kind, FrankHemingway | KirstyKormick | RockerParty | MurderScene | FishingTrip) {
                let first = &out.packets[0];
                assert!(out.packets.iter().all(|p| p.x.floor() == first.x.floor()
                    && p.y.floor() == first.y.floor()), "{key}");
            }
            if rule.kind == BeachParty {
                let mut pairs = 0;
                for &((x, y, z), id) in &out.tiles {
                    let Some(("furniture_seating_outdoor_01", n)) = data.world.tiles().sheet_of(id) else { continue };
                    let (dx, dy, end) = match n {
                        25 => (0, 1, 24),
                        26 => (1, 0, 27),
                        28 => (0, -1, 29),
                        31 => (-1, 0, 30),
                        _ => continue,
                    };
                    pairs += 1;
                    assert!(out.tiles.iter().any(|&(at, other)| at == (x+dx, y+dy, z)
                        && data.world.tiles().sheet_of(other) == Some(("furniture_seating_outdoor_01", end))));
                }
                assert!((1..=3).contains(&pairs));
            }
            if matches!(rule.kind, VanCamp | HillbillyHoedown | SurvivalistCamp) {
                let mut occupied: HashSet<_> = out.tiles.iter().map(|(at,_)| *at).collect();
                for e in &out.edits {
                    if let nec_proto::inventory::ContainerId::Floor{x,y,z,..} = e.container {
                        assert!(occupied.insert((x,y,z as i32)), "{:?} overlap", rule.kind);
                    }
                }
                let actor = &out.packets[0];
                let pos = (actor.x.floor() as i32,actor.y.floor() as i32,0);
                assert!(out.packets.iter().all(|p| (p.x.floor() as i32,p.y.floor() as i32,0)==pos));
                if rule.kind == VanCamp {
                    assert!(!occupied.contains(&pos));
                    assert!((3..=5).contains(&out.edits.len()));
                    assert_eq!(scene.car.unwrap().0,"Base.Van");
                }
            }
            match rule.kind {
                JackieJaye | FrankHemingway | Duke | KirstyKormick | SirTwiggy => {
                    let packet = out.packets.last().unwrap();
                    let expected = match rule.kind {
                        JackieJaye | FrankHemingway => 1,
                        KirstyKormick | Duke => 4,
                        _ => 0,
                    };
                    assert_eq!(packet.skin_texture_index, expected, "{key}");
                    let count = out.packets.len();
                    if matches!(rule.kind, KirstyKormick | FrankHemingway) {
                        assert!((16..=20).contains(&count));
                    } else {
                        assert_eq!(count, 1);
                    }
                    let name = game.story_keys.get(&packet.id).and_then(|i| i[0].saved_display_name());
                    match rule.kind {
                        JackieJaye => assert!(name.unwrap().ends_with("Jackie Jaye")),
                        KirstyKormick => assert!(name.unwrap().ends_with("Kirsty Cormick")),
                        SirTwiggy => assert_eq!(name, Some(game.clutter.twiggy_license.as_str())),
                        _ => assert!(name.is_none()),
                    }
                }
                EscapedAnimal => {
                    let [Resident::Animal {at, ..}] = out.residents.as_slice() else { panic!("{key}") };
                    assert_ne!(*at, scene.origin);
                    let mut blocked = fresh(false);
                    for (player,(x,y)) in [(13009.,1564.),(13009.,1565.),(13010.,1564.),(13010.,1565.)].into_iter().enumerate() {
                        blocked.positions.insert(player as i16, (x,y,0.));
                    }
                    let mut no_room = Plan { site: &site, rule, origin: scene.origin, out: Outdoor::default(), car:None,shelters:0,rng:Rng::new(1) };
                    no_room.populate(&mut blocked).unwrap();
                    assert!(no_room.out.residents.is_empty());
                }
                HogWild => {
                    let [Resident::Devoured{at,..},Resident::Animal{at:pig,..},..] = out.residents.as_slice() else {panic!("{key}")};
                    assert_eq!(at,pig);
                    assert_eq!(out.stains.len(),out.residents.len());
                    assert_eq!(out.stains[0].2,20);
                    assert!(out.stains[1..].iter().all(|e| (7..12).contains(&e.2)));
                }
                RangerSmith => {
                    assert!(matches!(out.residents.as_slice(), [Resident::CampBody{at:(13010,1565,0),outfit:Some(_),worn:true,..}]));
                    assert_eq!(out.stains[0].2,100);
                    assert!(matches!(out.edits[0].container,nec_proto::inventory::ContainerId::Floor{x,y,..}
                        if (x-13010).abs().max((y-1565).abs())==1));
                }
                MurderScene => {
                    assert_eq!(out.stains[0].2,20);
                    assert!(out.stains[1..].iter().all(|e| (15..20).contains(&e.2)));
                    for packet in &out.packets {
                        assert!(!out.edits.iter().any(|edit| matches!(edit.container,
                            nec_proto::inventory::ContainerId::Floor{x,y,..} if
                            x==packet.x.floor() as i32 && y==packet.y.floor() as i32)));
                    }
                    assert!(matches!(out.residents.as_slice(), [Resident::CampBody{at:(13010,1565,0),worn:true,..}]));
                    if !out.tiles.is_empty() {
                        assert_eq!(out.tiles.len(),2);
                        let (x,y,_) = out.tiles[0].0;
                        assert_eq!(out.tiles[1].0,(x+1,y,0));
                    }
                }
                BurntWreck => {
                    assert!(scene.car.is_some());
                    assert!(out.edits.is_empty() || (2..=4).contains(&out.edits.len()));
                }
                OccultActivity => {
                    assert_eq!(out.edits.last().unwrap().insert.as_ref().unwrap().weapon().unwrap().blood_level, 1.);
                    assert_eq!(out.stains[0].0,(13010,1566,0));
                    assert!((7..12).contains(&out.stains[0].2));
                    assert!(matches!(out.residents.as_slice(), [Resident::Animal { at: (13010,1566,0),dead:true,.. }]));
                    assert!((4..=6).contains(&out.edits.len()));
                    assert!(out.edits[..out.edits.len()-1].iter().all(|e|matches!(e.container, nec_proto::inventory::ContainerId::Floor { x:13011,y:1565,.. })));
                }
                OldFirepit => {
                    assert_eq!(out.tiles.len(), 1);
                    assert_eq!(out.tiles[0].0, scene.origin);
                    assert!(out.edits.len() <= 2);
                    let mut spots = HashSet::new();
                    for edit in &out.edits {
                        let nec_proto::inventory::ContainerId::Floor { x, y, .. } = edit.container else { panic!() };
                        assert_eq!((x - scene.origin.0).abs().max((y - scene.origin.1).abs()), 1);
                        assert!(spots.insert((x, y)));
                    }
                }
                OldShelter => {
                    assert!(out.tiles.len() >= 2);
                    assert!(out.edits.len() <= 3);
                    assert!(out.packets.is_empty());
                }
                Dean => {
                    assert_eq!(out.tiles.len(), 3);
                    assert_eq!(out.tiles[0].0, scene.origin);
                    assert_eq!(out.edits.len(), 4);
                    assert_eq!(out.packets.len(), 1);
                    assert_eq!(out.packets[0].skin_texture_index, 1);
                }
                WasteDump => {
                    assert!((6..14).contains(&out.tiles.len()));
                    assert_eq!(out.tiles.iter().map(|t| t.0).collect::<HashSet<_>>().len(), out.tiles.len());
                }
                Campsite => {
                    assert_eq!(out.tiles[0].0, scene.origin);
                    assert!(out.edits.len() <= 1);
                }
                HunterCamp | TrapperCamp | ForestCamp => {
                    let first = &out.packets[0];
                    let pos = (first.x.floor() as i32,first.y.floor() as i32);
                    assert!(out.packets.iter().all(|p| (p.x.floor() as i32,p.y.floor() as i32)==pos));
                    assert!(!out.tiles.iter().any(|(at,_)| (at.0,at.1)==pos));
                    assert!(!out.edits.iter().any(|e|matches!(e.container, nec_proto::inventory::ContainerId::Floor{x,y,..} if (x,y)==pos)));
                    if rule.kind == HunterCamp {
                        let mut counts = HashSet::new();
                        for seed in 1..=24 {
                            let mut trial = Plan { site:&site,rule,origin:scene.origin,out:Outdoor::default(),car:None,shelters:0,rng:Rng::new(seed) };
                            trial.populate(&mut game).unwrap();
                            counts.insert(trial.out.residents.len());
                        }
                        assert_eq!(counts, HashSet::from([0,1]));
                    }
                }
                HermitCamp => {
                    assert!(matches!(out.edits[0].container,nec_proto::inventory::ContainerId::Floor{x:13010,y:1565,..}));
                    let bag = out.edits.last().unwrap();
                    assert!(bag.insert.as_ref().unwrap().bag().is_some());
                    assert!(!matches!(bag.container,nec_proto::inventory::ContainerId::Floor{x:13010,y:1565,..}));
                }
                ForestCampEaten => {
                    assert!((4..=7).contains(&out.residents.len()));
                    assert!(matches!(out.residents.last(),Some(Resident::CampBody{at:(13010,1568,0),outfit:Some(_),..})));
                    assert_eq!(out.packets.len(),1);
                    assert_eq!(out.packets[0].x.floor() as i32,13011);
                    assert_eq!(out.packets[0].y.floor() as i32,1568);
                    assert!(out.tiles.len()>=9);
                }
                BuryingCamp => {
                    for name in ["Base.Whiskey", "Base.Wine"] {
                        let reg = game.inventory.catalog().lookup(name).unwrap();
                        let item = out.edits.iter().filter_map(|e| e.insert.as_ref())
                            .find(|i| i.registry_id() == reg).unwrap();
                        assert_eq!(nec_game::inventory::item_fluid(item, None).unwrap().amount(), 0.);
                    }
                    let [Resident::CampBody { at, .. }] = out.residents.as_slice() else { panic!("{key}") };
                    assert!([ (site.x+3,site.y+5,0), (site.x+5,site.y+3,0) ].contains(at));
                    assert_eq!(out.packets.len(),1);
                    assert!(matches!(out.edits[0].container,nec_proto::inventory::ContainerId::Floor{x,y,..} if x==at.0+1 && y==at.1+1));
                    assert!(out.tiles.len()>=9);
                }
                VanCamp => {
                    let briefcase = game.inventory.catalog().lookup("Base.Briefcase").unwrap();
                    let bag = out.edits.iter().filter_map(|e| e.insert.as_ref())
                        .find(|i| i.registry_id() == briefcase).unwrap().bag().unwrap();
                    assert!(bag.contents.items.len() >= 2);
                    let (_,x,y) = scene.car.unwrap();
                    assert!([site.x,site.x+site.w].contains(&x));
                    assert!([site.y,site.y+site.h].contains(&y));
                    assert_eq!(out.tiles.iter().map(|t|t.0).collect::<Vec<_>>(),[(13010,1565,0),(13010,1563,0),(13009,1567,0),(13010,1567,0)]);
                }
                AttachedAnimal => {
                    let [Resident::Animal {
                        tied: Some((x, y)), ..
                    }] = out.residents.as_slice()
                    else {
                        panic!("{key}")
                    };
                    assert_eq!(out.tiles[0].0, (*x, *y, 0));
                }
                TragicPicnic => {
                    assert!((7..=9).contains(&out.edits.len()));
                    let ring = game
                        .inventory
                        .catalog()
                        .lookup("Base.Ring_Left_RingFinger_GoldDiamond")
                        .unwrap();
                    let first = &out.edits[0];
                    assert!(matches!(
                        first.container,
                        nec_proto::inventory::ContainerId::Floor {
                            x: 13010,
                            y: 1565,
                            ..
                        }
                    ));
                    let bag = first.insert.as_ref().unwrap().bag().unwrap();
                    assert!(bag.contents.items.iter().any(|i| i.registry_id() == ring));
                    let glasses = game.inventory.catalog().lookup("Base.GlassWine").unwrap();
                    let opener = game.inventory.catalog().lookup("Base.Corkscrew").unwrap();
                    let group: Vec<_> = out
                        .edits
                        .iter()
                        .filter(|e| {
                            [glasses, opener].contains(&e.insert.as_ref().unwrap().registry_id())
                        })
                        .collect();
                    assert_eq!(group.len(), 3);
                    assert!(group.iter().all(|e| e.container == group[0].container));
                }
                WaterPump | CharcoalBurner => {
                    let mut squares = std::collections::HashSet::new();
                    for edit in &out.edits {
                        let nec_proto::inventory::ContainerId::Floor { x, y, .. } = edit.container
                        else {
                            panic!("{key}")
                        };
                        if rule.kind == WaterPump {
                            assert_eq!((x, y), (13010, 1565));
                        }
                        squares.insert((x, y));
                    }
                    assert!(squares.len() <= 3, "{key}");
                }
                Baseball => assert_eq!(out.packets.len(), 20),
                MusicFestStage => assert_eq!(out.packets.len(), 5),
                MusicFest => assert!((20..50).contains(&out.edits.len())),
                EscapedHerd => assert!((2..=6).contains(&out.residents.len())),
                FishingTrip | BBQParty | BeachParty => assert!(
                    out.edits.iter().any(|e| e
                        .insert
                        .as_ref()
                        .and_then(|i| i.bag())
                        .is_some_and(|b| !b.contents.items.is_empty())),
                    "{key}"
                ),
                _ => {}
            }
            let bodies: Vec<_> = out.residents.iter().filter_map(|r| match r {
                Resident::CampBody {at, ..} => Some((at.0/8, at.1/8)),
                _ => None,
            }).collect();
            let before = bodies.iter().map(|&(x,y)| game.floor_blood_splats(x,y).len()).sum::<usize>();
            game.publish_zone_scene(scene, &key, rule.kind)
                .unwrap_or_else(|e| panic!("{key}: {e}"));
            assert_eq!(
                game.inventory.store().try_meta(&key).unwrap().as_deref(),
                Some(&b"[]"[..]),
                "{key}"
            );
            if !bodies.is_empty() {
                let after = bodies.iter().map(|&(x,y)| game.floor_blood_splats(x,y).len()).sum::<usize>();
                assert!(after > before, "{key}");
                assert!(game.resume_outdoor(&key).unwrap());
                assert_eq!(after,bodies.iter().map(|&(x,y)| game.floor_blood_splats(x,y).len()).sum::<usize>());
            }
            if matches!(rule.kind, SirTwiggy | JackieJaye | KirstyKormick) {
                let mut restored = Game::new(game.inventory);
                restored.set_world(data.world.clone());
                restored.load_ordinary_zombies().unwrap();
                assert_eq!(restored.story_keys.len(), 1, "{key}");
                let (&actor, items) = restored.story_keys.iter().next().unwrap();
                let [document] = items.as_slice() else { panic!("{key}") };
                let expected = match rule.kind {
                    SirTwiggy => ("Base.OfficialDocument", "Liquor License: Twiggy's"),
                    JackieJaye => ("Base.PressID", "Press Badge: Jackie Jaye"),
                    _ => ("Base.PressID", "Press Badge: Kirsty Cormick"),
                };
                assert_eq!(document.saved_display_name(), Some(expected.1));
                assert_eq!(Some(document.registry_id()), restored.inventory.catalog().lookup(expected.0));
                let document = document.clone();
                let packet = restored.zombies.packet(actor).unwrap();
                let pos = (packet.x, packet.y, packet.z.unwrap_or(0));
                let id = restored.inventory.next_corpse_id().unwrap();
                restored.zombie_died(actor, pos, 1, 0.);
                let (_, loot, _) = restored.inventory.corpse_at(
                    pos.0 as i32, pos.1 as i32, i32::from(pos.2),
                    (id, nec_proto::lifecycle::DEAD_BODY_TYPE),
                ).unwrap();
                assert_eq!(loot.items.iter().filter(|item| **item == document).count(), 1, "{key}");
                assert!(restored.story_keys.is_empty());
            }
            seen.insert(rule.kind);
        }
        assert_eq!(seen.len(), 41);
    });
}

#[test]
fn zone_camp_storage_survives_open_and_restore() {
    use nec_proto::inventory::ContainerId;
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 52693652));
    game.set_world(data.world.clone());
    game.positions.insert(1, (3488., 6555., 0.));
    game.update_loaded_server_cells();
    let mut out = Outdoor::default();
    let sites = [
        (3487,6554,"camping_03_14","shelter",20),
        (3488,6554,"camping_03_15","shelter",20),
        (3488,6556,"camping_01_6","campfire",15),
        (3486,6556,"camping_03_16","campfire",15),
        (3487,6557,"camping_03_24","tent",30),
        (3488,6557,"camping_04_100","tent",50),
    ];
    for (x,y,sprite,_,_) in sites {
        out.prop(&game, (x,y,0), sprite);
    }
    let devices = [
        ((3486,6557,0), "camping_03_19", nec_proto::map_object::CLASS_FIREPLACE),
        ((3486,6555,0), "appliances_cooking_01_35", nec_proto::map_object::CLASS_BARBECUE),
        ((3487,6555,0), "appliances_radio_01_8", nec_proto::map_object::CLASS_RADIO),
    ];
    for (at, sprite, _) in devices {
        out.prop(&game, at, sprite);
        game.animal_chunk(1, at.0.div_euclid(8), at.1.div_euclid(8));
    }
    game.outbox.clear();
    out.publish(&mut game, "story:zone:test:camp-storage", vec![]).unwrap();
    for (at, sprite, class) in devices {
        let id = data.world.tiles().sprite_id(sprite).unwrap();
        let mut prefix = vec![1, class];
        prefix.extend(id.to_be_bytes());
        let index = game.site(at).unwrap().dynamic_index(0) as i32;
        let mut suffix = [at.0, at.1, at.2, index].map(i32::to_be_bytes).concat();
        let messages: Vec<_> = game.outbox.iter()
            .filter(|m| m.kind == nec_proto::PacketType::AddItemToMap && m.payload.starts_with(&prefix))
            .collect();
        assert_eq!(messages.len(), 1, "{sprite}");
        let payload = &messages[0].payload;
        suffix.extend_from_slice(&payload[payload.len() - 2..]);
        assert!(payload.ends_with(&suffix), "{sprite}");
    }
    assert_eq!(game.outbox.iter().filter(|m| m.kind == nec_proto::PacketType::GlobalObjects).count(), 1);
    let mut visits = vec![];
    for (x,y,sprite,kind,cap) in sites {
        let row = &game.object_rows((x,y,0))[0];
        assert_eq!(row.container(), Some((kind.to_string(), cap)), "{sprite}");
        let index = game.site((x,y,0)).unwrap().dynamic_index(0) as i16;
        let id = ContainerId::ObjectContainer { x, y, z: 0, index, container_index: 0 };
        assert!(!game.inventory.is_explored(&id).unwrap(), "{sprite}");
        let items = game.inventory.open_container(&id).unwrap();
        assert!(game.inventory.is_explored(&id).unwrap());
        assert_eq!(game.inventory.open_container(&id).unwrap(), items);
        visits.push((id, items));
    }
    assert!(visits.iter().any(|(_,items)| !items.is_empty()));
    assert!(game.has_campfire_at((3488,6556,0)));
    let mut restored = Game::new(game.inventory);
    restored.set_world(data.world.clone());
    restored.load_topology(None).unwrap();
    restored.load_fires("").unwrap();
    assert!(restored.has_campfire_at((3488,6556,0)));
    for (at, sprite, expected) in devices {
        let row = restored.object_rows(at)[0].clone();
        let index = restored.site(at).unwrap().dynamic_index(0);
        let body = restored.scene_device_body(at, index, &row, None);
        assert!(matches!(body, Some(nec_proto::map_object::ObjectBody::Custom { class, .. }) if class == expected), "{sprite} {body:?}");
    }
    for (id, items) in visits {
        assert!(restored.inventory.is_explored(&id).unwrap());
        assert_eq!(restored.inventory.open_container(&id).unwrap(), items);
    }
}

#[test]
fn story_floor_removal_resolves_synthetic_empty_only_after_literal_lookup() {
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 52693652));
    let catalog = game.inventory.catalog();
    assert!(catalog.lookup("Base.WhiskeyEmpty").is_none());
    assert!(catalog.lookup("Base.Whiskey").is_some());
    assert!(catalog.lookup("Base.BeerCanEmpty").is_some());
    for (enabled, list, expected) in [
        (true, "Base.WhiskeyEmpty, BeerCanEmpty", vec!["Base.Whiskey"]),
        (true, "Whiskey, Base.BeerCan", vec!["Base.BeerCanEmpty"]),
        (true, "Base.Whiskey, Base.BeerCanEmpty", vec![]),
        (false, "Whiskey, BeerCanEmpty", vec!["Base.Whiskey", "Base.BeerCanEmpty"]),
    ] {
        let mut sandbox = data.population.sandbox.clone();
        sandbox.remove_story_loot = enabled;
        sandbox.loot_item_removal_list = list.into();
        game.set_sandbox(sandbox);
        let mut out = Outdoor::default();
        for name in ["Base.WhiskeyEmpty", "Base.BeerCanEmpty"] {
            out.item(&mut game, [3556.5, 6702.5], name);
        }
        let actual: Vec<_> = out.edits.iter().map(|edit| {
            let item = edit.insert.as_ref().unwrap();
            game.inventory.catalog().info(item.registry_id()).unwrap().full_type.as_str()
        }).collect();
        assert_eq!(actual, expected, "{enabled} {list}");
    }
}

#[test]
fn story_bags_filter_placement_but_keep_explicit_contents() {
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 523));
    game.set_world(data.world.clone());
    game.clutter = crate::game::story_clutter::Clutter::load(&media).unwrap();
    let ring = "Base.Ring_Left_RingFinger_GoldDiamond";
    let mut sandbox = data.population.sandbox.clone();
    sandbox.remove_story_loot = true;
    sandbox.loot_item_removal_list = format!("{ring},{}", pools::VAN_CAMP_BRIEFCASE.join(","));
    let site = Site {
        key: "story:zone:test:list".into(), name: "Forest".into(),
        x: 13000, y: 1552, w: 20, h: 20,
    };
    data.world.with_square_reads(|| {
        for (kind, outer) in [(VanCamp, "Base.Briefcase"), (TragicPicnic, "Base.Bag_PicnicBasket")] {
            let reg = game.inventory.catalog().lookup(outer).unwrap();
            for blocked in [false, true] {
                let mut options = sandbox.clone();
                if blocked {
                    options.loot_item_removal_list.push_str(&format!(",{outer}"));
                }
                game.set_sandbox(options);
                let mut plan = Plan {
                    site: &site, rule: RULES.into_iter().find(|r| r.kind == kind).unwrap(),
                    origin: (13010, 1565, 0), out: Outdoor::default(), car: None,
                    shelters: 0, rng: Rng::new(73),
                };
                if kind == VanCamp {
                    plan.bag(&mut game, outer, pools::VAN_CAMP_BRIEFCASE, 3, 4);
                } else {
                    plan.populate(&mut game).unwrap();
                }
                let out = &mut plan.out;
                let placed = out.edits.iter().filter_map(|e| e.insert.as_ref())
                    .position(|i| i.registry_id() == reg);
                assert_eq!(placed.is_none(), blocked, "{kind:?}");
                if blocked {
                    assert!(out.bag_fills.is_empty());
                    continue;
                }
                let item = out.edits[placed.unwrap()].insert.as_ref().unwrap();
                let explicit = item.bag().unwrap().contents.items;
                if kind == VanCamp {
                    assert_eq!(explicit.len(), 3);
                } else {
                    assert!(matches!(out.bag_fills[&item.id()], nec_game::inventory::SceneBag::DoubleThenAppend(_)));
                    assert_eq!(explicit.len(), 1);
                    assert_eq!(Some(explicit[0].registry_id()), game.inventory.catalog().lookup(ring));
                }
                game.stage_scene_bags(&mut out.edits, &out.bag_fills, &mut vec![]).unwrap();
                let items = out.edits[placed.unwrap()].insert.as_ref().unwrap().bag().unwrap().contents.items;
                if kind == VanCamp {
                    assert!(items.starts_with(&explicit));
                } else {
                    assert!(items.ends_with(&explicit));
                }
            }
        }
    });
}

#[test]
fn sad_camp_floor_bags_use_their_own_stock_distributions() {
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 52693652));
    game.set_sandbox(data.population.sandbox.clone().overridden_by("SandboxVars = { TimeSinceApo = 3, MaximumLooted = 0, }"));
    for name in ["Base.Bag_Schoolbag_Kids", "Base.Bag_NormalHikingBag", "Base.PhotoAlbum", "Base.Cooler"] {
        let mut out = Outdoor::default();
        for _ in 0..64 {
            out.item(&mut game, [3556.5, 6702.5], name);
        }
        // Floor bags are resolved together after layout, before the scene commit.
        assert_eq!(out.bag_fills.len(), 64);
        let claims = game.stage_scene_bags(&mut out.edits, &out.bag_fills, &mut vec![]).unwrap();
        assert!(claims.is_empty());
        let filled = out.edits.iter().filter(|e| !e.insert.as_ref().unwrap()
            .bag().unwrap().contents.items.is_empty()).count();
        // The plain Cooler has empty main and junk lists. Cooler_Beer is a different item.
        assert_eq!(filled > 0, name != "Base.Cooler", "{name}");
    }
    // These live SadCamp draws were already empty before publication.
    for (name, id, pos) in [
        ("Base.Bag_Schoolbag_Kids", 698248602, [3556.,6702.,0.]),
        ("Base.Bag_NormalHikingBag", 1099015826, [3558.,6703.,0.]),
        ("Base.Bag_NormalHikingBag", 1468122237, [10559.,11048.,0.]),
    ] {
        let item = game.inventory.story_prop(name, id).unwrap();
        let full = game.inventory.fill_story_bag(item, pos);
        assert!(full.bag().unwrap().contents.items.is_empty(), "{id}");
    }
}

#[test]
fn zone_scene_item_condition_uses_installed_attributes() {
    use crate::game::medical::crafting::{max_sharpness, weapon_attributes};
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
    game.clutter = crate::game::story_clutter::Clutter::load(&media).unwrap();
    let mut rng = Rng::new(72);
    let mut blades = 0;
    let mut ordinary = 0;
    let mut worn = 0;
    for name in ["Base.HuntingKnife","Base.KitchenKnife","Base.SwitchKnife",
        "Base.Machete","Base.FightingKnife"].into_iter()
        .chain(game.clutter.zones["MurderScene"].iter().map(String::as_str)) {
        let Some(base) = game.inventory.story_prop(name, 9714) else { continue };
        let script = &game.inventory.catalog().info(base.registry_id()).unwrap().script;
        for _ in 0..32 {
            let mut item = base.clone();
            camps::weathered_weapon(&game, &mut item, &mut rng);
            if script.kind != "weapon" {
                assert_eq!(item, base);
                continue;
            }
            assert_eq!(item.id(), base.id());
            assert_eq!(item.weapon().unwrap().blood_level, 1., "{name}");
            let condition = item.condition().unwrap_or(script.condition_max);
            assert!((1..=script.condition_max).contains(&condition), "{name}");
            if script.head_condition.is_none() && script.weapon.physics_object.is_none() {
                assert_eq!(item.condition(), base.condition());
                ordinary += 1;
            } else if condition < script.condition_max {
                worn += 1;
            }
            if script.sharpness.is_some() {
                let attrs = weapon_attributes(&item, script).unwrap();
                let value = f32::from_be_bytes(attrs.iter().find(|a| a.0 == 0).unwrap().1);
                assert!((0.0..max_sharpness(&item, script, &attrs)).contains(&value), "{name} {value}");
                blades += 1;
            }
        }
    }
    assert!(blades >= 32 && ordinary >= 32, "{blades} {ordinary} {worn}");
}
