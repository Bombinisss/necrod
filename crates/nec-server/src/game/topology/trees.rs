//! ISChopTreeAction runs until the tree falls or a validation check fails.
use super::super::health::{combat_fatigue, weapon_sharpness_multiplier};
use super::*;
use nec_game::{body_damage::Part, loot::Rng};

pub(in crate::game) const INTERVAL: u64 = 1500;
const PREFIX: &str = "tree:damage:";

#[derive(Clone, Debug, PartialEq)]
pub(in crate::game) struct Job {
    at: At,
    index: i16,
    slot: usize,
    sprite: i32,
    tool: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Damage {
    slot: usize,
    sprite: i32,
    hp: u16,
}

fn stump(name: &str) -> Option<String> {
    let species = [
        "redmaple",
        "easternredbud",
        "dogwood",
        "cockspurhawthorn",
        "carolinasilverbell",
        "americanlinden",
        "canadianhemlock",
        "americanholly",
        "yellowwood",
        "virginiapine",
        "riverbirch",
    ];
    let (stem, frame) = name.strip_prefix("e_")?.split_once("_1_")?;
    let (tree, size) = stem.split_once("JUMBO")?;
    let i = species.iter().position(|&s| s == tree)?;
    let frame = frame.parse::<usize>().ok()?;
    if !matches!(size, "XL" | "XXL") || frame > 5 || (matches!(i, 6 | 7 | 9) && frame > 1) {
        return None;
    }
    let n = i % 8 + 8 + 32 * usize::from(frame == 1) + 64 * (i / 8);
    Some(format!("e_stumps_JUMBO{size}_{n}"))
}

fn wood(name: &str, yield_: u8, season: u8, rng: &mut Rng) -> Vec<&'static str> {
    let roll = (6 - i32::from(yield_)).min(4);
    let mut chance = |n: i32| rng.below(n.max(0) as u32) == 0;
    let oak = name.contains("oak")
        || matches!(
            name,
            "vegetation_trees_01_13" | "vegetation_trees_01_14" | "vegetation_trees_01_15"
        );
    let pine = name.contains("pine")
        || matches!(
            name,
            "vegetation_trees_01_08"
                | "vegetation_trees_01_09"
                | "vegetation_trees_01_010"
                | "vegetation_trees_01_011"
        );
    let mut drops = vec![];
    match yield_ {
        1 => drops.push("Base.TreeBranch2"),
        2 => drops.extend(["Base.Sapling", "Base.Log"]),
        _ => {
            for i in 0..yield_.saturating_sub(1) {
                drops.push("Base.Log");
                if i > 2 {
                    if chance(roll) {
                        drops.push("Base.LargeBranch")
                    }
                    if chance(roll / 2) {
                        drops.push("Base.Sapling")
                    }
                }
                if oak && chance(roll * 2) {
                    drops.push("Base.Acorn")
                }
                if pine && chance(roll) {
                    drops.push("Base.Pinecone")
                }
                if name.contains("holly") && matches!(season, 4 | 5) && chance(roll * 2) {
                    drops.push("Base.HollyBerry")
                }
            }
        }
    }
    for _ in 0..yield_ {
        if chance(roll) {
            drops.push("Base.TreeBranch2")
        }
        if chance(roll) {
            drops.push("Base.Twigs")
        }
    }
    drops.push("Base.Splinters");
    drops
}

impl Game {
    pub(super) fn load_tree_damage(&mut self) -> io::Result<()> {
        for (_, bytes) in self.inventory.store().meta_entries(PREFIX)? {
            let (at, state) = serde_json::from_slice::<(At, Damage)>(&bytes)?;
            self.topology.tree_health.insert(at, state);
        }
        Ok(())
    }
    pub(super) fn damaged_tree_body(
        &self,
        at: At,
        square: &nec_world::ChunkSquare,
        index: usize,
        sprite: i32,
    ) -> Option<(i32, ObjectBody)> {
        let d = self.topology.tree_health.get(&at)?;
        if d.sprite != sprite || d.slot != square.legacy_object_index(index) {
            return None;
        }
        let tiles = self.map.as_ref()?.tiles();
        let class = tiles.class_of(sprite)?;
        if !matches!(class, nec_world::ObjectClass::Tree(_)) {
            return None;
        }
        Some((
            sprite,
            nec_game::map_objects::object_body_at(
                Some(class),
                tiles.sheet_of(sprite).map(|sheet| (sprite, sheet)),
            ),
        ))
    }
    pub(super) fn apply_tree_damage(
        &self,
        at: At,
        sq: &nec_world::ChunkSquare,
        i: usize,
        body: &mut ObjectBody,
    ) {
        let Some(d) = self.topology.tree_health.get(&at) else {
            return;
        };
        if sq.sprites.get(i) != Some(&d.sprite) || sq.legacy_object_index(i) != d.slot {
            return;
        }
        match body {
            ObjectBody::Tree { damage, .. } => *damage = d.hp,
            ObjectBody::SeasonalTree(tree) => tree.damage = d.hp,
            _ => {}
        }
    }
    pub(in crate::game) fn prepare_chop_tree(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args =
            timed_action::arguments(&request.arguments).map_err(|_| "invalid chop arguments")?;
        let Some(Argument::Object(tree)) = Argument::named(&args, "tree") else {
            return Err("missing tree");
        };
        if self
            .timed
            .iter()
            .any(|a| a.online_id == actor && matches!(a.effect, super::super::Effect::ChopTree(_)))
        {
            return Err("already chopping");
        }
        self.chop_job(actor, (tree.x, tree.y, i32::from(tree.z)), tree.index)
            .map(|v| v.0)
    }
    fn chop_job(
        &mut self,
        actor: i16,
        at: At,
        index: i16,
    ) -> Result<(Job, ItemRecord, nec_world::ChunkSquare), &'static str> {
        let items = self.check_fixture_move_access(actor, at)?;
        let (x, y, _) = self.positions[&actor];
        if (at.0 as f32 + 0.5 - x).abs() > 1.6 || (at.1 as f32 + 0.5 - y).abs() > 1.6 {
            return Err("tree out of reach");
        }
        let body = self.bodies.get(&actor).ok_or("missing character")?;
        if nec_game::condition::endurance_level(body.condition.stats[nec_proto::health::ENDURANCE])
            >= 4
        {
            return Err("too exhausted");
        }
        let tool = self.hands.get(&actor).ok_or("missing axe")?.0;
        let item = items
            .into_iter()
            .find(|it| it.id() == tool)
            .ok_or("missing axe")?;
        if item.condition() == Some(0)
            || !self
                .inventory
                .catalog()
                .info(item.registry_id())
                .is_some_and(|s| s.script.tags.iter().any(|t| t == "base:choptree"))
        {
            return Err("invalid axe");
        }
        let sq = self.site(at).ok_or("missing tree square")?;
        let i = usize::try_from(index).map_err(|_| "invalid tree index")?;
        let sprite = *sq.sprites.get(i).ok_or("missing tree")?;
        if self.fires.burnt_sprite(at, i).is_some()
            || !matches!(
                self.map.as_ref().and_then(|m| m.tiles().class_of(sprite)),
                Some(nec_world::ObjectClass::Tree(_))
            )
        {
            return Err("not a tree");
        }
        Ok((
            Job {
                at,
                index,
                slot: sq.legacy_object_index(i),
                sprite,
                tool,
            },
            item,
            sq,
        ))
    }
    pub(in crate::game) fn advance_chop_tree(
        &mut self,
        actor: i16,
        job: &Job,
    ) -> Result<Option<u64>, Reject> {
        let Job {
            at,
            index,
            sprite,
            slot,
            tool,
        } = *job;
        let (current, item, sq) = self
            .chop_job(actor, at, index)
            .map_err(Reject::Unsupported)?;
        if current != *job {
            return Err(Reject::Unsupported("tree or axe changed"));
        }
        let tiles = self.map.as_ref().unwrap().tiles();
        let Some(nec_world::ObjectClass::Tree(tree)) = tiles.class_of(sprite) else {
            return Err(Reject::Unsupported("missing tree"));
        };
        let (mut main, mut hp, mut logs) = (sprite, tree.damage, tree.log_yield);
        if self.sandbox.erosion_days >= 0
            && at.2 == 0
            && index == 1
            && sq.sprites.len() == 2
            && !sq.stock_nature
            && sq.room.is_none()
            && tiles.natural_floor_sand(&sq.sprites).is_some()
        {
            let soil = nec_game::erosion::soil(at.0.div_euclid(8), at.1.div_euclid(8)).2;
            let season = nec_game::erosion::grass_season(at.0, at.1, self.plant_progress());
            let tick = self.erosion_time()[2];
            let xy = (at.0, at.1);
            if let Some((id, ObjectBody::SeasonalTree(t))) = self
                .town_plants
                .grown_tree_body(tiles, &sq, xy, soil, season, tick)
                .or_else(|| {
                    nec_game::map_objects::placed_tree(tiles, sprite, xy, soil, season, tick)
                })
            {
                (main, hp, logs) = (id, t.damage, t.log_yield);
            }
        }
        let (sheet, frame) = tiles
            .sheet_of(main)
            .ok_or(Reject::Unsupported("unknown tree"))?;
        let name = format!("{sheet}_{frame}");
        if let Some(d) = self
            .topology
            .tree_health
            .get(&at)
            .filter(|d| d.slot == slot && d.sprite == sprite)
        {
            hp = d.hp
        }
        let mut body = self.bodies[&actor].clone();
        let mut rng = self.bite_rng.clone();
        let catalog = self.inventory.catalog();
        let script = &catalog.info(item.registry_id()).unwrap().script;
        let w = &script.weapon;
        let level = held_weapon_level(&body.condition, script);
        let skill =
            level + level / 2 + i32::from(craft_skill_level(&body.condition, "Maintenance"));
        let worn = wear_tool(&item, script, (Some(2), false), false, skill, &mut rng)?;
        let mut damage = (w.tree_damage.unwrap_or(0) as f32
            * weapon_sharpness_multiplier(script, Some(&worn)))
        .max(1.)
        .floor();
        if self.player_has_trait(actor, "axeman")
            && script
                .weapon_skill_categories
                .iter()
                .any(|s| s == "base:axe")
        {
            damage *= 1.5
        }
        hp = (hp as f32 - damage).max(0.) as u16;
        let weight = catalog.weapon_actual_weight(script, &item);
        let both = self.hands[&actor].1 == tool;
        let penalty = if w.two_handed && !both {
            weight / 15.
        } else {
            0.
        };
        let endurance = w.endurance_mod.unwrap_or(1.);
        if w.use_endurance.unwrap_or(true) {
            let cost = weight * combat_fatigue(&body.condition, script) * endurance * 0.1 * 0.041
                + penalty / 20.;
            let stat = &mut body.condition.stats[nec_proto::health::ENDURANCE];
            *stat = (*stat - cost).max(0.);
        }
        let strength = f32::from(nec_proto::health::perk_level(
            body.condition.strength_xp,
            true,
        ));
        let strain = (weight * 0.15 * endurance * 0.3 + penalty) * 8. * (15. - strength) / 10.
            * (1. - 0.075 * level as f32)
            * w.strain_modifier.unwrap_or(1.)
            * 0.65
            * 2.5
            * self.sandbox.muscle_strain_factor as f32;
        let arms = if w.two_handed && both { 2 } else { 1 };
        let lumberjack = self
            .descriptors
            .get(&actor)
            .and_then(|d| nec_proto::survivor_desc_profession(d))
            .is_some_and(|p| p.ends_with("lumberjack"));
        for part in [
            Part::HandR,
            Part::ForeArmR,
            Part::UpperArmR,
            Part::HandL,
            Part::ForeArmL,
            Part::UpperArmL,
        ]
        .into_iter()
        .take(3 * arms)
        {
            let p = body.part_mut(part);
            p.stiffness =
                (p.stiffness + strain / arms as f32 * if lumberjack { 0.5 } else { 1. }).min(100.);
        }
        let mut edits = vec![];
        if worn != item {
            edits.push(ItemEdit {
                container: ContainerId::PlayerInventory { player: actor },
                remove: Some(tool),
                insert: Some(worn),
            })
        }
        let mut writes = vec![self
            .profile_write(actor, &body)
            .ok_or(Reject::Unsupported("missing profile"))?];
        let key = Key::Meta(format!("{PREFIX}{}:{}:{}", at.0, at.1, at.2));
        if hp > 0 {
            let state = Damage { slot, sprite, hp };
            writes.push(StoreWrite::put(
                key,
                serde_json::to_vec(&(at, &state)).unwrap(),
            ));
            self.inventory.apply_item_edits(&edits, writes)?;
            self.topology.tree_health.insert(at, state);
        } else {
            let mut rows = self.objects_on_site(at);
            let stump = stump(&name).and_then(|s| tiles.sprite_id(&s));
            if let Some(sprite) = stump {
                rows.push(Object {
                    id: self
                        .next_object_id()
                        .ok_or(Reject::Unsupported("no stump id"))?,
                    sprite,
                    name: "Tree Stump".into(),
                    health: 100,
                    max_health: 100,
                    form: Form::Fixture {
                        class: 0,
                        special: false,
                        header: 0,
                        body: vec![],
                    },
                });
            }
            let removal = self.stage_authored_removal(at, index, slot, sprite, &sq.sprites)?;
            writes.extend(removal.writes);
            writes.push(StoreWrite::delete(key));
            let names = wood(&name, logs, self.plant_season(), &mut rng);
            let count = sq.sprites.len() - 1 + rows.len();
            let added = stump.and_then(|_| rows.last().cloned());
            let drops = self.commit_wood(at, rows, count, names, edits.clone(), writes)?;
            self.topology.tree_health.remove(&at);
            self.finish_authored_removal(removal.object, removal.laundry);
            self.remove_tree_index(at, index as usize);
            self.emit_square_audio(at, "FallingTree", 70.);
            if let Some(row) = added {
                self.tell_topology_added(at, count - 1, &row)
            }
            self.publish_wood(at, drops);
        }
        self.bite_rng = rng;
        self.bodies.insert(actor, body);
        self.sync_injury(actor);
        self.send_condition(actor);
        self.publish_build_materials(actor, edits);
        Ok((hp > 0).then_some(INTERVAL))
    }
    fn remove_tree_index(&mut self, at: At, i: usize) {
        self.tell_topology_removed(at, i);
        for (owner, reply) in self.transactions.object_removed(at, i) {
            self.push(
                Target::Player(owner as i16),
                PacketType::ItemTransaction,
                reply.encode(),
            );
        }
    }
    pub(super) fn remove_created_stump(
        &mut self,
        actor: i16,
        at: At,
        index: i16,
    ) -> Result<(), Reject> {
        let (local, _) = self
            .dynamic_object(at, index.into())
            .ok_or(Reject::Unsupported("missing stump"))?;
        let mut rows = self.objects_on_site(at);
        rows.remove(local);
        let count = self.site(at).unwrap().sprites.len() + rows.len();
        let drops = self.commit_wood(at, rows, count, vec!["Base.UnusableWood"], vec![], vec![])?;
        self.remove_tree_index(at, index as usize);
        self.publish_wood(at, drops);
        self.emit_stump_removal_noise(actor);
        Ok(())
    }
    fn commit_wood(
        &mut self,
        at: At,
        rows: Vec<Object>,
        count: usize,
        names: Vec<&str>,
        mut edits: Vec<ItemEdit>,
        writes: Vec<StoreWrite>,
    ) -> Result<(usize, Vec<ItemRecord>), Reject> {
        let mut drops = vec![];
        for name in names {
            let reg = self
                .inventory
                .catalog()
                .lookup(name)
                .ok_or(Reject::Unsupported("missing wood"))?;
            let id = self.inventory.allocate_container_id();
            drops.push(
                self.inventory
                    .build_item(reg, id)
                    .ok_or(Reject::Unsupported("invalid wood"))?,
            );
        }
        let first = self
            .append_topology_drops(at, count, &drops, &mut edits)
            .map_err(Reject::Unsupported)?;
        self.commit_topology_records(vec![(at, rows)], &edits, writes, None, |inv, writes, _| {
            inv.commit_item_edits_with_floor_offset(&edits, writes, (0., 0., 0.))
        })
        .map_err(Reject::Unsupported)?;
        Ok((first, drops))
    }
    fn publish_wood(&mut self, at: At, (first, drops): (usize, Vec<ItemRecord>)) {
        for (i, item) in drops.into_iter().enumerate() {
            let packet = super::super::ground_add_packet(
                self.inventory.world_hours(),
                at.0,
                at.1,
                at.2,
                (first + i) as i32,
                (0., 0., 0.),
                item,
            );
            self.announce_m8_square(at, PacketType::AddItemToMap, packet);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::fixtures::store_with_failure_injection;
    use nec_persist::MemoryStore;

    #[test]
    fn yields_and_stump_frames() {
        let mut rng = Rng::new(9);
        for (n, expected) in [(1, 0), (2, 1), (3, 0), (4, 0), (5, 1), (6, 2), (8, 4)] {
            let drops = wood("maple", n, 1, &mut rng);
            assert_eq!(
                drops.iter().filter(|&&s| s == "Base.Sapling").count(),
                expected
            );
            assert_eq!(drops.last(), Some(&"Base.Splinters"));
        }
        for (name, season, item) in [
            ("oak", 1, "Base.Acorn"),
            ("virginiapine", 2, "Base.Pinecone"),
            ("americanholly", 4, "Base.HollyBerry"),
        ] {
            assert_eq!(
                wood(name, 6, season, &mut rng)
                    .iter()
                    .filter(|&&s| s == item)
                    .count(),
                5
            )
        }
        assert!(!wood("americanholly", 6, 2, &mut rng).contains(&"Base.HollyBerry"));
        assert_eq!(
            stump("e_redmapleJUMBOXL_1_0").as_deref(),
            Some("e_stumps_JUMBOXL_8")
        );
        assert_eq!(
            stump("e_riverbirchJUMBOXXL_1_1").as_deref(),
            Some("e_stumps_JUMBOXXL_106")
        );
        assert_eq!(stump("e_americanlindenJUMBO_1_1"), None);
    }
    #[test]
    fn chop_rechecks_each_swing_and_commits_once() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 82));
        // Axe wear changes sharpness and hence the number of swings.
        // Pin it so the second injected failure hits the felling commit.
        game.bite_rng = Rng::new(82);
        game.set_world(data.world.clone());
        game.prepare_character(1, "owner", 0, &[], &[], &[])
            .unwrap();
        let at = (10704, 10277, 0);
        let pos = (10703.5, 10277.5, 0.);
        game.positions.insert(1, pos);
        let root = ContainerId::PlayerInventory { player: 1 };
        let floor = ContainerId::Floor {
            x: at.0,
            y: at.1,
            z: 0,
            squares: vec![],
        };
        let reg = game.inventory.catalog().lookup("Base.Axe").unwrap();
        let axe = game.inventory.build_item(reg, 24).unwrap();
        game.inventory.insert_item(&root, axe).unwrap();
        assert!(game.chop_job(1, at, 1).is_err());
        game.hands.insert(1, (24, 24));
        assert!(game.chop_job(1, at, 0).is_err());
        let job = game.chop_job(1, at, 1).unwrap().0;
        let before = game.inventory.items_in(&root).unwrap();
        fail();
        assert!(game.advance_chop_tree(1, &job).is_err());
        assert_eq!(game.inventory.items_in(&root).unwrap(), before);
        assert!(game.topology.tree_health.is_empty());
        assert_eq!(game.advance_chop_tree(1, &job).unwrap(), Some(1500));
        let hp = game.topology.tree_health[&at].hp;
        assert_eq!(hp, 365);
        game.topology.tree_health.clear();
        game.load_tree_damage().unwrap();
        assert_eq!(game.topology.tree_health[&at].hp, hp);
        game.hands.insert(1, (-1, 24));
        assert!(game.advance_chop_tree(1, &job).is_err());
        game.hands.insert(1, (24, 24));
        game.positions.insert(1, (10700., 10277., 0.));
        assert!(game.advance_chop_tree(1, &job).is_err());
        game.positions.insert(1, pos);
        for _ in 1..11 {
            assert_eq!(game.advance_chop_tree(1, &job).unwrap(), Some(1500))
        }
        fail();
        assert!(game.advance_chop_tree(1, &job).is_err());
        assert!(game.inventory.items_in(&floor).unwrap().is_empty());
        assert_eq!(game.advance_chop_tree(1, &job).unwrap(), None);
        assert!(game.advance_chop_tree(1, &job).is_err());
        assert_eq!(game.inventory.items_in(&floor).unwrap().len(), 22);
        assert_eq!(game.objects_on_site(at).len(), 1);
        assert!(game
            .inventory
            .store()
            .meta_entries(PREFIX)
            .unwrap()
            .is_empty());
    }
}
