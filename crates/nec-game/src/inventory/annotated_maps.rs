//! ItemPickerJava.checkStashItem and StashSystem.checkStashItem.
//! Commit point retirement alongside the generated inventory, including on respawn.
use super::*;
use nec_proto::tails::{MapMark, MapStamp};
use nec_world::stashes::Mark;

fn point(x: i32, y: i32) -> String {
    format!("stash:assigned:{x}:{y}")
}

fn roll(setting: u8, chance: i32, draw: u32) -> bool {
    let extra = match setting {
        1 => return false,
        2 => 15,
        3 => 10,
        5 => -10,
        6 => -20,
        _ => 0,
    };
    (draw as i64) <= 100 - i64::from(if chance > 0 { chance } else { 60 }) - extra
}

impl Inventory {
    pub fn possible_stash_at(&self, x: i32, y: i32) -> io::Result<bool> {
        Ok(self.store.try_meta(&point(x, y))?.is_none())
    }

    // Stock visitedBuilding removes all points in these bounds, including
    // overlapping definitions. This does not cancel an already queued read.
    pub fn retire_streamed_stashes(&mut self, bounds: (i32, i32, i32, i32)) -> io::Result<()> {
        let Some(world) = self.world.authored_map() else {
            return Ok(());
        };
        let (a, b, c, d) = bounds;
        let mut writes = Vec::new();
        for (x, y) in world.stashes().values().map(|s| s.target) {
            if a < x && x <= c && b < y && y <= d {
                let key = point(x, y);
                if !writes
                    .iter()
                    .any(|w: &StoreWrite| matches!(&w.key,Key::Meta(k) if k==&key))
                    && self.store.try_meta(&key)?.is_none()
                {
                    writes.push(StoreWrite::put(Key::Meta(key), vec![1]));
                }
            }
        }
        if !writes.is_empty() {
            self.store.commit(&writes)?;
        }
        Ok(())
    }

    pub(super) fn annotate_loot(
        &self,
        item: ItemRecord,
        full_type: &str,
        chance: i32,
        corpse: bool,
        writes: &mut Vec<StoreWrite>,
    ) -> Result<ItemRecord, Reject> {
        let Some(world) = self.world.authored_map() else {
            return Ok(item);
        };
        let mut rng = Rng::new(self.seed ^ (item.id() as u32 as u64) ^ 0x7374617368);
        let chance = if chance > 0 && item.map().is_some_and(|m| !m.map_id.is_empty()) {
            chance
        } else {
            0
        };
        if !roll(self.annotated_map_chance, chance, rng.below(100)) {
            return Ok(item);
        }
        let mut choices = Vec::new();
        for (name, stash) in world.stashes() {
            // GameTime.getDaysSurvived reads local players only. Dedicated servers
            // have none. The sole installed range (0–30) includes every day % 30.
            if !stash.eligible(full_type, corpse, 0) {
                continue;
            }
            let (x, y) = stash.target;
            let Some(id) = world.building_id_at(x, y, 0) else {
                continue;
            };
            let key = point(x, y);
            let saved = |key: &str| {
                self.store
                    .try_meta(key)
                    .map(|v| v.is_some())
                    .map_err(|e| Reject::Storage(e.to_string()))
            };
            if writes
                .iter()
                .any(|w| matches!(&w.key,Key::Meta(k) if k==&key))
                || saved(&key)?
                || saved(&format!(
                    "stash:visited:{}:{}:{}",
                    id.cell.0, id.cell.1, id.index
                ))?
                || saved(&format!("stash:read:{name}"))?
            {
                continue;
            }
            choices.push((name, stash, key));
        }
        if choices.is_empty() {
            return Ok(item);
        }
        let (name, stash, key) = choices.swap_remove(rng.below(choices.len() as u32) as usize);
        let texts = &self.catalog.content.stash_text;
        let display = texts.get(&stash.custom_name).unwrap_or(&stash.custom_name);
        let symbols: Vec<_> = stash
            .stamps
            .iter()
            .map(|s| MapStamp {
                mark: match &s.mark {
                    Mark::Texture(id) => MapMark::Texture(id),
                    Mark::Text(value) => MapMark::Text {
                        value,
                        translated: !texts.contains_key(value),
                    },
                },
                xy: s.xy,
                rgb: s.rgb,
            })
            .collect();
        let item = item
            .with_stash_map(name, display, &symbols)
            .ok_or(Reject::Unsupported("stash map"))?;
        writes.push(StoreWrite::put(Key::Meta(key), vec![1]));
        Ok(item)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::population::Sandbox;
    #[test]
    fn stock_chance_uses_inclusive_cutoff() {
        for (setting, count) in [0, 26, 31, 41, 51, 61].into_iter().enumerate() {
            let setting = setting as u8 + 1;
            assert_eq!(
                Sandbox::parse(&format!("AnnotatedMapChance = {setting},")).annotated_map_chance,
                setting
            );
            assert_eq!((0..100).filter(|&n| roll(setting, 0, n)).count(), count);
        }
        assert_eq!((0..100).filter(|&n| roll(4, 10, n)).count(), 91);
        assert_eq!(
            Sandbox::parse("AnnotatedMapChance = 7,").annotated_map_chance,
            4
        );
    }

    #[test]
    fn first_inspection_fills_existing_survivalist_and_bandit_bags_once() {
        use nec_proto::lifecycle::{default_visual, DEAD_BODY_TYPE};
        let media = crate::find_media_dir().unwrap();
        let data = crate::GameData::load(&media, "Muldraugh, KY").unwrap();
        let outfits = crate::outfit_table::OutfitTable::load(&media);
        let mut inv = data.inventory(Box::new(nec_persist::MemoryStore::new()), 52649515);
        inv.configure_loot(
            &crate::population::Sandbox::parse(
                "AnnotatedMapChance = 6,\n RollsMultiplier = 2,\n LiteratureLootNew = 4,",
            ),
            true,
        );
        for n in 0..6 {
            let name = if n < 3 { "Survivalist" } else { "Bandit" };
            let female = n % 2 == 1;
            let index = 0;
            let square = CorpseSquare {
                x: 10746 + n,
                y: 9410,
                z: 0,
                index,
            };
            let id = ContainerId::DeadBody {
                x: square.x,
                y: square.y,
                z: 0,
                index,
            };
            let mut inventory = ItemContainerData::new("", 12);
            prepare_human_corpse_inventory(&mut inventory, female);
            inventory.explored = false;
            let reg = inv.catalog.lookup("Base.Bag_ALICEpack").unwrap();
            inventory
                .items
                .push(inv.catalog.build(reg, 900100 + n, inv.seed).unwrap());
            let body = DeadBody {
                was_zombie: true,
                persistent_outfit_id: outfits.id(name, female, 1).unwrap(),
                position: [square.x as f32 + 0.5, 9410.5, 0.],
                female,
                descriptor: None,
                visual: &default_visual(),
                object_id: ((n + 300) as _, DEAD_BODY_TYPE),
                container_id: 5,
                inventory: &inventory,
                worn: &[],
                attached: &[],
                fall_on_front: false,
                angle: 0.,
                death_time: 1.,
                reanimate_time: -1.,
            };
            inv.add_corpse(square, &body, None).unwrap();
            let mut items = inv
                .open_container_with_outfits(&id, Some(&outfits))
                .unwrap();
            let bag = items
                .iter()
                .find(|i| i.id() == 900100 + n)
                .unwrap()
                .bag()
                .unwrap();
            assert!(!bag.contents.items.is_empty(), "{name}");
            let dist = inv
                .loot
                .outfit_distribution(Some(name))
                .unwrap()
                .bags
                .as_ref()
                .unwrap();
            for item in &bag.contents.items {
                let info = inv.catalog.info(item.registry_id()).unwrap();
                assert!(
                    dist.items
                        .iter()
                        .any(|(key, _)| key == info.full_type.rsplit('.').next().unwrap()
                            || key == &info.full_type),
                    "{}",
                    info.full_type
                );
            }
            inv.tops.remove(&TopKey::Corpse(square));
            let mut reopened = inv
                .open_container_with_outfits(&id, Some(&outfits))
                .unwrap();
            // The save codec groups identical top-level items.
            items.sort_by_key(ItemRecord::id);
            reopened.sort_by_key(ItemRecord::id);
            assert_eq!(reopened, items);
        }
    }

    #[test]
    fn first_corpse_open_rolls_once_with_outfit_exclusions_and_saved_map_claims() {
        use nec_proto::lifecycle::{default_visual, DEAD_BODY_TYPE};
        let media = crate::find_media_dir().unwrap();
        let mut data = crate::GameData::load(&media, "Muldraugh, KY").unwrap();
        let outfits = crate::outfit_table::OutfitTable::load(&media);
        data.loot = LootTables::parse(
            "local distributionTable = { all = {
            inventorymale = { rolls = 8, stashChance = 10, items = { 'WestpointMap', 10000 } },
            inventoryfemale = { rolls = 1, items = { 'Pencil', 10000 } },
            Outfit_Bathrobe = { defaultInventoryLoot = false, rolls = 1, items = { 'Pen', 10000 } }
        } }",
            "",
        );
        let mut inv = data.inventory(Box::new(nec_persist::MemoryStore::new()), 4242);
        inv.configure_loot(
            &crate::population::Sandbox::parse("AnnotatedMapChance = 6,"),
            true,
        );
        let mut points = HashSet::new();
        let mut exclusive = 0;
        for (index, female, zombie, explored, bathrobe) in [
            (0, false, true, false, false),
            (1, true, true, false, false),
            (2, false, false, false, false),
            (3, false, true, true, false),
            (4, false, true, false, true),
        ] {
            let square = CorpseSquare {
                x: 10744,
                y: 9410,
                z: 0,
                index,
            };
            let id = ContainerId::DeadBody {
                x: square.x,
                y: square.y,
                z: 0,
                index,
            };
            let mut inventory = ItemContainerData::new("", 12);
            prepare_human_corpse_inventory(&mut inventory, female);
            inventory.explored = explored;
            let body = DeadBody {
                was_zombie: zombie,
                persistent_outfit_id: if bathrobe {
                    outfits.id("Bathrobe", false, 1).unwrap()
                } else {
                    0
                },
                position: [10744.5, 9410.5, 0.],
                female,
                descriptor: None,
                visual: &default_visual(),
                object_id: (index + 1, DEAD_BODY_TYPE),
                container_id: 5,
                inventory: &inventory,
                worn: &[],
                attached: &[],
                fall_on_front: false,
                angle: 0.,
                death_time: 1.,
                reanimate_time: -1.,
            };
            inv.add_corpse(square, &body, None).unwrap();
            let items = inv
                .open_container_with_outfits(&id, Some(&outfits))
                .unwrap();
            if !zombie || explored {
                assert!(items.is_empty());
                continue;
            }
            assert!(inv.is_explored(&id).unwrap());
            if bathrobe || female {
                assert_eq!(items.len(), 1);
                assert_eq!(
                    items[0].registry_id(),
                    inv.catalog
                        .lookup(if bathrobe { "Pen" } else { "Pencil" })
                        .unwrap()
                );
            } else {
                assert_eq!(items.len(), 8);
                for i in &items {
                    let Some(name) = i.stash_map() else { continue };
                    let stash = &data.world.stashes()[&name];
                    assert!(points.insert(stash.target));
                    assert!(inv
                        .store
                        .meta(&point(stash.target.0, stash.target.1))
                        .is_some());
                    exclusive += usize::from(stash.corpse_only);
                }
            }
            inv.tops.remove(&TopKey::Corpse(square));
            assert_eq!(
                inv.open_container_with_outfits(&id, Some(&outfits))
                    .unwrap(),
                items
            );
        }
        assert!(exclusive > 0);
    }

    #[test]
    fn rosewood_shelf_claims_points_once_and_persists_symbols() {
        let mut data =
            crate::GameData::load(&crate::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
        data.loot=LootTables::parse("local distributionTable = { all = { all = { rolls = 5, stashChance = 10, items = { 'RosewoodMap', 10000 } } } }","");
        let path = std::env::temp_dir().join(format!(
            "necrod-map-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let open = || {
            data.inventory(
                Box::new(nec_persist::SqliteStore::open(&path).unwrap()),
                4242,
            )
        };
        let mut inv = open();
        let sandbox = Sandbox::parse("AnnotatedMapChance = 6,");
        inv.configure_loot(&sandbox, true);
        let shelf = data
            .world
            .square(10779, 9423, 0)
            .unwrap()
            .sprites
            .iter()
            .position(|&s| s == 30751)
            .unwrap() as i16;
        let sites = [(10779, 9423, 0, shelf)];
        let target = (8238, 11555);
        let bounds = data
            .world
            .building_bounds_at(target.0, target.1, 0)
            .unwrap();
        inv.retire_streamed_stashes(bounds).unwrap();
        let first = inv.explore_map_storage(&sites).unwrap();
        let items = &first[0].1[0].items;
        assert_eq!(items.len(), 5);
        let mut points = HashSet::from([target]);
        for item in items {
            let name = item.stash_map().expect("forced distribution chance");
            let s = &data.world.stashes()[&name];
            assert!(!s.corpse_only && s.item == "Base.RosewoodMap");
            assert!(points.insert(s.target));
            assert_eq!(item.saved_display_name().as_deref(), Some("Annotated Map"));
            assert!(inv.store.meta(&format!("stash:read:{name}")).is_none());
        }
        drop(inv);
        let mut inv = open();
        inv.configure_loot(&sandbox, true);
        assert_eq!(
            inv.explore_map_storage(&sites).unwrap()[0].1[0].items,
            *items
        );
        for &(x, y) in &points {
            assert!(inv.store.meta(&point(x, y)).is_some());
        }
        let mut writes = Vec::new();
        let reg = inv.catalog.lookup("RosewoodMap").unwrap();
        for id in 1..=64 {
            let item = inv.catalog.build(reg, id, 42).unwrap();
            let result = inv
                .annotate_loot(item, "Base.RosewoodMap", 10, false, &mut writes)
                .unwrap();
            if let Some(name) = result.stash_map() {
                assert!(points.insert(data.world.stashes()[&name].target));
            }
        }
        assert!(points.len() > 6);
        for w in &writes {
            let Key::Meta(k) = &w.key else { panic!() };
            assert!(inv.store.meta(k).is_none());
        }
        drop(inv);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn installed_bin_and_closet_draws_can_claim_maps() {
        let data =
            crate::GameData::load(&crate::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
        let mut inv = data.inventory(Box::new(nec_persist::MemoryStore::new()), 0);
        inv.configure_loot(
            &Sandbox::parse(
                "AnnotatedMapChance = 6,\n LiteratureLootNew = 4,\n RollsMultiplier = 2,",
            ),
            true,
        );
        // Seeds selected by scanning the unmodified stock distributions.
        for (x, y, z, kind, seed) in [
            (8004, 11603, 0, "bin", 1307),
            (2610, 14461, 1, "metal_shelves", 552),
        ] {
            let sq = inv.world.square(x, y, z).unwrap();
            let index = (0..sq.sprites.len() as i16)
                .find(|&i| {
                    inv.container_specs(x, y, z, i)
                        .is_ok_and(|slots| slots.first().is_some_and(|s| s.0 == kind))
                })
                .unwrap();
            inv.seed = seed;
            let mut batch = inv.loot_batch();
            let mut contents = ItemContainerData::new(kind, 50);
            inv.fill(&mut contents, (x, y, z, index, 0), 0, &mut batch)
                .unwrap();
            let name = contents.items.iter().find_map(|i| i.stash_map()).unwrap();
            let stash = &data.world.stashes()[&name];
            assert!(!stash.corpse_only);
            let key = point(stash.target.0, stash.target.1);
            assert!(batch
                .maps
                .iter()
                .any(|w| matches!(&w.key,Key::Meta(k) if k==&key)));
        }
    }

    #[test]
    fn stock_factory_distributions_produce_distinct_annotated_maps() {
        let data =
            crate::GameData::load(&crate::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
        let mut inv = data.inventory(Box::new(nec_persist::MemoryStore::new()), 52649515);
        let mut sites = Vec::new();
        data.world.with_square_reads(|| {
            for (x, y) in data.world.room_tiles_in([12221, 1610, 12240, 1630], 0) {
                let Some(sq) = inv.world.square(x, y, 0) else {
                    continue;
                };
                if sq.room.as_deref() != Some("mapfactory") {
                    continue;
                }
                for index in 0..sq.sprites.len() as i16 {
                    if inv
                        .container_specs(x, y, 0, index)
                        .is_ok_and(|s| !s.is_empty())
                    {
                        sites.push((x, y, 0, index));
                    }
                }
            }
        });
        assert!(!sites.is_empty());
        for setting in [1, 6] {
            let mut inv = data.inventory(Box::new(nec_persist::MemoryStore::new()), 52649515);
            inv.configure_loot(
                &Sandbox::parse(&format!("AnnotatedMapChance = {setting},")),
                true,
            );
            let fills = inv.explore_map_storage(&sites).unwrap();
            let mut points = HashSet::new();
            let mut maps = 0;
            for (_, slots) in &fills {
                for item in &slots[0].items {
                    let info = inv.catalog.info(item.registry_id()).unwrap();
                    if info.script.kind != "map" {
                        continue;
                    }
                    maps += 1;
                    if let Some(name) = item.stash_map() {
                        let stash = &data.world.stashes()[&name];
                        assert_eq!(stash.item, info.full_type);
                        assert!(!stash.corpse_only);
                        assert!(points.insert(stash.target));
                    }
                }
            }
            println!(
                "setting {setting}: {} sites, {maps} maps, {} annotated",
                sites.len(),
                points.len()
            );
            assert!(maps > 0);
            assert_eq!(points.is_empty(), setting == 1);
        }
    }

    #[test]
    fn shops_exclude_ordinary_maps_but_allow_trash_and_corpses() {
        let tables =
            LootTables::parse("local distributionTable = { shop = { isShop = true } }", "");
        let mut d = crate::loot::Distribution::default();
        assert!(!tables.allows_stash(Some("shop"), &d, false));
        assert!(tables.allows_stash(Some("shop"), &d, true));
        d.is_shop = true;
        assert!(!tables.allows_stash(None, &d, false));
        d.is_trash = true;
        assert!(tables.allows_stash(None, &d, false));
    }
}
