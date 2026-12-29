//! Dedicated-server SpawnItems.OnNewGame grants. Only run for a new inventory.
use super::{Inventory, ItemContainerData, ItemRecord, Reject, Rng, StoreWrite};

pub struct CharacterGrants<'a> {
    pub name: &'a str,
    pub profession: &'a str,
    pub traits: &'a [String],
    pub starter_kit: bool,
    pub building: Option<nec_world::BuildingId>,
    pub world_seed: u64,
}

fn local_id(name: &str) -> String {
    name.rsplit(':').next().unwrap_or(name).to_ascii_lowercase()
}

impl CharacterGrants<'_> {
    fn documents(&self, rng: &mut Rng) -> Vec<&'static str> {
        let mut items = vec![if rng.below(100) < 1 {
            "Base.Passport"
        } else {
            "Base.IDcard"
        }];
        if self.traits.iter().any(|t| local_id(t) == "speeddemon") && rng.below(100) < 1 {
            items.push("Base.SpeedingTicket");
        }
        match local_id(self.profession).as_str() {
            "parkranger" | "policeofficer" | "fireofficer" => items.push("Base.Badge"),
            "doctor" => items.push("Base.Pager"),
            _ => {}
        }
        items
    }

    fn ring(&self, rng: &mut Rng) -> &'static str {
        if rng.below(100) < 1 {
            // Each matching trait and the profession contribute independently.
            let mut candidates = Vec::new();
            for name in self.traits {
                candidates.extend_from_slice(trait_rings(&local_id(name)));
            }
            candidates.extend_from_slice(profession_rings(&local_id(self.profession)));
            if !candidates.is_empty() {
                return candidates[rng.below(candidates.len() as u32) as usize];
            }
        }
        "Base.KeyRing"
    }
}

impl Inventory {
    fn starting_item(&mut self, name: &str) -> Result<ItemRecord, Reject> {
        let id = self.allocate_container_id();
        self.catalog
            .lookup(name)
            .and_then(|reg| self.build_item(reg, id))
            .ok_or_else(|| Reject::NoSuchContainer(format!("unavailable spawn item {name}")))
    }

    fn name_document(&self, item: &mut ItemRecord, owner: &str) {
        let Some(info) = self.catalog.info(item.registry_id()) else {
            return;
        };
        if let Some(label) = self.catalog.display_name(&info.full_type) {
            if let Some(named) = item.with_display_name(&format!("{label}: {owner}")) {
                *item = named
            }
        }
    }

    pub(super) fn grant_new_character(
        &mut self,
        inventory: &mut ItemContainerData,
        worn: &mut Vec<(String, i16)>,
        g: CharacterGrants<'_>,
        writes: &mut Vec<StoreWrite>,
    ) -> Result<(), Reject> {
        // Minimal test catalogs have no player identity items.
        if self.catalog.lookup("Base.IDcard").is_none() {
            return Ok(());
        }
        let mut rng = Rng::new(self.id_rng.next_u64());
        let order = nec_proto::item::saved_order(&inventory.items);
        let mut wear: Vec<_> = worn
            .iter()
            .filter_map(|(loc, i)| Some((loc.clone(), order.get(*i as usize)?.id())))
            .collect();
        for item in &inventory.items {
            self.known_ids.insert(item.id());
        }
        if g.starter_kit {
            let configured = inventory.items.split_off(worn.len());
            let bag = self.starting_item("Base.Bag_Schoolbag")?;
            let mut tail = bag.bag().ok_or(Reject::Unsupported("starter bag"))?;
            tail.container_id = self.allocate_container_id();
            for (name, condition) in [("Base.BaseballBat", 7), ("Base.Hammer", 5)] {
                let mut tool = self.starting_item(name)?;
                tool.set_condition(condition)
                    .ok_or(Reject::Unsupported("starter tool condition"))?;
                tail.contents.items.push(tool);
            }
            wear.retain(|(location, _)| local_id(location) != "back");
            wear.push(("base:back".to_owned(), bag.id()));
            inventory.items.push(
                bag.with_bag(&tail)
                    .ok_or(Reject::Unsupported("starter bag contents"))?,
            );
            for name in ["Base.WaterBottle", "Base.Crisps"] {
                inventory.items.push(self.starting_item(name)?);
            }
            inventory.items.extend(configured);
        }
        if let Some(tag) = inventory.items.iter_mut().find(|item| {
            self.catalog.info(item.registry_id()).is_some_and(|info| {
                info.full_type == "Base.Necklace_DogTag"
                    || info.script.tags.iter().any(|t| t == "base:dogtag")
            })
        }) {
            self.name_document(tag, g.name);
        }
        for name in g.documents(&mut rng) {
            let mut item = self.starting_item(name)?;
            if name != "Base.Pager" {
                self.name_document(&mut item, g.name);
            }
            inventory.items.push(item);
        }
        let ring = self.starting_item(g.ring(&mut rng))?;
        let mut tail = ring.bag().ok_or(Reject::Unsupported("key ring"))?;
        tail.container_id = self.allocate_container_id();
        if let Some(building) = g.building.filter(|_| rng.below(100) < 40) {
            let (lock, write) =
                crate::building_keys::plan_lock(self.store(), building, g.world_seed)
                    .map_err(|e| Reject::Storage(e.to_string()))?;
            writes.extend(write);
            tail.contents.items.push(
                self.mint_building_key(lock, false, None)
                    .ok_or(Reject::Unsupported("spawn building key"))?,
            );
        }
        let ring = ring
            .with_bag(&tail)
            .ok_or(Reject::Unsupported("key ring contents"))?;
        inventory.items.push(
            ring.with_display_name(&format!("{}'s Key Ring", g.name))
                .unwrap_or(ring),
        );
        let order = nec_proto::item::saved_order(&inventory.items);
        *worn = wear
            .into_iter()
            .filter_map(|(location, id)| {
                Some((location, order.iter().position(|i| i.id() == id)? as i16))
            })
            .collect();
        Ok(())
    }
}
fn trait_rings(name: &str) -> &'static [&'static str] {
    match name {
        "adrenalinejunkie" => &["Base.KeyRing_EightBall", "Base.KeyRing_Panther"],
        "axeman" => &["Base.KeyRing_PineTree"],
        "brave" => &["Base.KeyRing_Panther"],
        "brawler" => &["Base.KeyRing_EightBall", "Base.KeyRing_Panther"],
        "burglar" => &["Base.KeyRing_EightBall", "Base.KeyRing_Panther"],
        "cook" => &["Base.KeyRing_Hotdog"],
        "cook2" => &["Base.KeyRing_Hotdog"],
        "desensitized" => &["Base.KeyRing_Panther"],
        "dextrous" => &["Base.KeyRing_Kitty"],
        "fishing" => &["Base.KeyRing_Bass"],
        "gardener" => &["Base.KeyRing_Bug"],
        "graceful" => &["Base.KeyRing_Kitty"],
        "heartyappetite" => &["Base.KeyRing_Hotdog"],
        "herbalist" => &["Base.KeyRing_PineTree"],
        "herbalist_prof" => &["Base.KeyRing_PineTree"],
        "hiker" => &["Base.KeyRing_PineTree"],
        "hunter" => &["Base.KeyRing_PineTree"],
        "irongut" => &["Base.KeyRing_Hotdog"],
        "mechanics" => &[
            "Base.KeyRing_EagleFlag",
            "Base.KeyRing_EightBall",
            "Base.KeyRing_Panther",
            "Base.KeyRing_Sexy",
        ],
        "nightvision" => &["Base.KeyRing_Kitty"],
        "outdoorsman" => &["Base.KeyRing_PineTree"],
        "formerscout" => &["Base.KeyRing_PineTree"],
        "smoker" => &[
            "Base.KeyRing_EightBall",
            "Base.KeyRing_Panther",
            "Base.KeyRing_Sexy",
        ],
        "speeddemon" => &[
            "Base.KeyRing_EagleFlag",
            "Base.KeyRing_EightBall",
            "Base.KeyRing_Panther",
            "Base.KeyRing_Sexy",
        ],
        "thickskinned" => &["Base.KeyRing_Panther"],
        "weakstomach" => &["Base.KeyRing_StinkyFace"],
        "wildernessknowledge" => &["Base.KeyRing_PineTree"],
        _ => &[],
    }
}
fn profession_rings(name: &str) -> &'static [&'static str] {
    match name {
        "burgerflipper" => &["Base.KeyRing_Spiffos"],
        "carpenter" => &["Base.KeyRing_EagleFlag", "Base.KeyRing_PineTree"],
        "constructionworker" => &["Base.KeyRing_EagleFlag"],
        "electrician" => &["Base.KeyRing_EagleFlag"],
        "engineer" => &["Base.KeyRing_EagleFlag"],
        "farmer" => &["Base.KeyRing_EagleFlag"],
        "fireofficer" => &["Base.KeyRing_EagleFlag"],
        "fisherman" => &["Base.KeyRing_Bass"],
        "mechanics" => &["Base.KeyRing_EagleFlag", "Base.KeyRing_Panther"],
        "metalworker" => &["Base.KeyRing_EagleFlag", "Base.KeyRing_Panther"],
        "nurse" => &["Base.KeyRing_Kitty", "Base.KeyRing_RainbowStar"],
        "parkranger" => &["Base.KeyRing_PineTree"],
        "policeofficer" => &["Base.KeyRing_EagleFlag"],
        "repairman" => &[
            "Base.KeyRing_EagleFlag",
            "Base.KeyRing_EightBall",
            "Base.KeyRing_Panther",
            "Base.KeyRing_Sexy",
        ],
        "veteran" => &["Base.KeyRing_EagleFlag"],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn grants() -> CharacterGrants<'static> {
        CharacterGrants {
            name: "Jane Smith",
            profession: "base:PoliceOfficer",
            traits: &[],
            starter_kit: true,
            building: Some(nec_world::BuildingId {
                cell: (42, 19),
                index: 2,
            }),
            world_seed: 9,
        }
    }

    #[test]
    fn new_character_grants_survive_rejoin_and_link_to_the_spawn_lock() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = crate::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut inv = data.inventory(Box::new(nec_persist::MemoryStore::new()), 19);
        for name in [
            "Base.KeyRing_Bass",
            "Base.KeyRing_Bug",
            "Base.KeyRing_EagleFlag",
            "Base.KeyRing_EightBall",
            "Base.KeyRing_Hotdog",
            "Base.KeyRing_Kitty",
            "Base.KeyRing_Panther",
            "Base.KeyRing_PineTree",
            "Base.KeyRing_RainbowStar",
            "Base.KeyRing_Sexy",
            "Base.KeyRing_Spiffos",
            "Base.KeyRing_StinkyFace",
        ] {
            let item = inv.starting_item(name).unwrap();
            assert!(item.bag().is_some(), "{name}");
        }
        for name in ["Base.Passport", "Base.SpeedingTicket"] {
            let mut item = inv.starting_item(name).unwrap();
            inv.name_document(&mut item, grants().name);
            assert!(item.saved_display_name().unwrap().contains(grants().name));
        }
        for id in 1..=64 {
            inv.player_joined(id, &format!("new{id}"), 0);
            let start = inv
                .start_character_with_grants(id, &[], "Base.Necklace_DogTag", Some(grants()))
                .unwrap();
            assert!(!start.returning);
            let items = &start.inventory.items;
            let kinds: Vec<_> = items
                .iter()
                .map(|q| {
                    inv.catalog
                        .info(q.registry_id())
                        .unwrap()
                        .full_type
                        .as_str()
                })
                .collect();
            assert_eq!(
                kinds[..4],
                [
                    "Base.Bag_Schoolbag",
                    "Base.WaterBottle",
                    "Base.Crisps",
                    "Base.Necklace_DogTag"
                ]
            );
            assert!(matches!(kinds[4], "Base.IDcard" | "Base.Passport"));
            assert_eq!(kinds[5], "Base.Badge");
            assert!(kinds[6].starts_with("Base.KeyRing"));
            for q in &items[3..] {
                assert!(
                    q.saved_display_name()
                        .unwrap_or_default()
                        .contains("Jane Smith"),
                    "{:?}",
                    q.registry_id()
                );
            }
            assert_eq!(start.worn, [("base:back".to_owned(), 0)]);
            let bag = items[0].bag().unwrap();
            let tools = &bag.contents.items;
            assert_eq!(
                tools.iter().map(ItemRecord::condition).collect::<Vec<_>>(),
                [Some(7), Some(5)]
            );
            let again = inv
                .start_character_with_grants(id, &[], "Base.Hammer", Some(grants()))
                .unwrap();
            assert!(again.returning);
            assert_eq!(start.inventory.encode(), again.inventory.encode());
            assert_eq!(start.worn, again.worn);
            let ring = items[6].bag().unwrap();
            if let Some(key) = ring.contents.items.first() {
                let (lock, pending) =
                    crate::building_keys::plan_lock(inv.store(), grants().building.unwrap(), 9)
                        .unwrap();
                assert!(pending.is_none());
                assert_eq!(key.key().unwrap().key_id, lock);
                inv.end_character(id);
                let next = inv
                    .start_character_with_grants(
                        id,
                        &[],
                        "",
                        Some(CharacterGrants {
                            name: "Alex Brown",
                            profession: "base:Doctor",
                            starter_kit: false,
                            building: None,
                            ..grants()
                        }),
                    )
                    .unwrap();
                assert!(!next.returning);
                assert!(next.worn.is_empty());
                let fresh = &next.inventory.items;
                assert_eq!(fresh.len(), 3);
                assert!(fresh[0]
                    .saved_display_name()
                    .unwrap()
                    .contains("Alex Brown"));
                assert_eq!(
                    fresh[1].registry_id(),
                    inv.catalog.lookup("Base.Pager").unwrap()
                );
                assert_ne!(fresh[2].id(), items[6].id());
                assert!(fresh[2].bag().unwrap().contents.items.is_empty());
                return;
            }
        }
        panic!("no spawn key in seeded sequence");
    }

    #[test]
    fn new_character_rare_variants() {
        let traits = vec!["base:SpeedDemon".to_owned()];
        let g = CharacterGrants {
            traits: &traits,
            profession: "base:Doctor",
            ..grants()
        };
        let mut rng = Rng::new(193);
        let (mut passport, mut ticket, mut special) = (false, false, false);
        for _ in 0..10000 {
            let docs = g.documents(&mut rng);
            assert!(docs.contains(&"Base.Pager"));
            passport |= docs.contains(&"Base.Passport");
            ticket |= docs.contains(&"Base.SpeedingTicket");
            special |= g.ring(&mut rng) != "Base.KeyRing";
        }
        assert!(passport && ticket && special);
    }
}
