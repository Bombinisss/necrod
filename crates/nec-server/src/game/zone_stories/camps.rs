use super::{pools::*, *};
// InventoryItem.randomizeGeneralCondition on the scene's HandWeapon entries.
// The head roll writes ordinary condition too. Sharpness uses the current cap.
pub(super) fn weathered_weapon(game: &Game, item: &mut nec_proto::item::ItemRecord, rng: &mut Rng) {
    use crate::game::medical::crafting::{max_sharpness, weapon_attributes};
    let Some(info) = game.inventory.catalog().info(item.registry_id()) else { return };
    let script = &info.script;
    if script.kind != "weapon" { return; }
    let Some(mut weapon) = item.weapon() else { return };
    weapon.blood_level = 1.;
    let Some(mut updated) = item.with_weapon(&weapon) else { return };
    for roll in [script.weapon.physics_object.is_some(), script.head_condition.is_some()] {
        if roll {
            let con = rng.below(u32::from(script.condition_max) + 1).max(1);
            updated.set_condition(con as u8);
        }
    }
    if script.sharpness.is_some() {
        if let Some(mut attrs) = weapon_attributes(&updated, script) {
            let cap = max_sharpness(&updated, script, &attrs);
            if let Some((_, value)) = attrs.iter_mut().find(|(id, _)| *id == 0) {
                *value = (cap * (rng.below(1 << 24) as f32 / (1 << 24) as f32)).to_be_bytes();
                if let Some(sharp) = updated.with_weapon_attributes(&attrs) {
                    updated = sharp;
                }
            }
        }
    }
    *item = updated;
}

impl Plan<'_> {
    fn camp_body(&mut self, game: &Game, at: At, marks: u8, name: Option<&str>) {
        let seed = self.rng.next_u64();
        let outfit = name.and_then(|name| {
            let mut rng = Rng::new(seed);
            game.live_population.table.id(
                name,
                rng.below(2) == 0,
                nec_game::outfit_table::pick_variant(&mut rng),
            )
        });
        let count = match self.rule.kind {
            RangerSmith => 100,
            MurderScene => 20,
            _ => 10,
        };
        self.out.stain(at, seed, count);
        self.out.residents.push(Resident::CampBody {
            at,
            seed,
            marks,
            outfit,
            worn: matches!(self.rule.kind, RangerSmith | MurderScene),
        });
    }
    fn pile_item(&mut self, game: &mut Game, (x, y, _): At, name: &str) {
        let pos = [
            x as f32 + self.n(2, 9) as f32 / 10.,
            y as f32 + self.n(2, 9) as f32 / 10.,
        ];
        self.out.item(game, pos, name);
    }
    fn camp_car(&mut self, model: &'static str) {
        // Stock samples the outer rectangle edges, including x+w and y+h.
        let x = self.site.x + if self.one(2) { self.site.w } else { 0 };
        let y = self.site.y + if self.one(2) { self.site.h } else { 0 };
        self.car = Some((model, x, y));
    }
    fn tent(&mut self, game: &Game, x: i32, y: i32, north: bool) {
        // RandomizedWorldBase chooses a two-square tent one time in five.
        if self.one(5) {
            for i in 0..2 {
                let (at, idx) = if north {
                    ((x, y - 1 - i, self.origin.2), i)
                } else {
                    ((x - 2 + i, y, self.origin.2), 2 + i)
                };
                self.replace_tile(game, at, &format!("camping_01_{idx}"));
            }
            return;
        }
        let base = self.n(0, 4) as i32 * 32 + if north { 0 } else { 16 };
        for i in 0..8 {
            let at = if north {
                (x - 1 + i / 4, y - i % 4, self.origin.2)
            } else {
                (x - 3 + i % 4, y - 1 + i / 4, self.origin.2)
            };
            self.replace_tile(game, at, &format!("camping_04_{}", base + i));
        }
    }
    fn camp_tents(&mut self, game: &Game) {
        let x = self.origin.0 + self.n(0, 3) as i32 - 1;
        let y = self.origin.1 + self.n(0, 3) as i32 - 1;
        self.tent(game, x - 2, y, false);
        if self.n(0, 100) < 70 {
            self.tent(game, x, y - 2, true);
        }
        if self.rule.kind != TrapperCamp && self.n(0, 100) < 30 {
            self.tent(game, x + 3, y - 2, true);
        }
    }
    // RandomizedWorldBase.addZombiesOnSquare picks one square for the group.
    pub(super) fn camp_group(
        &mut self,
        game: &Game,
        name: &str,
        female: u32,
        min: u32,
        end: u32,
    ) -> Result<(), &'static str> {
        let n = self.n(min, end);
        if game.sandbox.zombies.stock_options().0 != 6 {
            if let Some(at) = self.square(game) {
                for _ in 0..n {
                    self.out.actor(game, at, name, female, &mut self.rng)?;
                }
            }
        }
        Ok(())
    }
    fn random_shelter(&mut self, game: &Game, x: i32, y: i32, north: bool) {
        if self.one(2) {
            self.sleeping_bag_or_tent(game, x, y, north);
        } else {
            // The two stock random-shelter helpers call the opposite named shelter.
            self.fixed_shelter(game, x, y, !north);
        }
    }
    fn sleeping_bag_or_tent(&mut self, game: &Game, x: i32, y: i32, north: bool) {
        if self.one(2) {
            self.tent(game, x, y, north);
            return;
        }
        let base = self.n(0, 20) * 4;
        let (first, last, end) = if north {
            (base + 3, base + 2, (x, y + 1, self.origin.2))
        } else {
            (base, base + 1, (x + 1, y, self.origin.2))
        };
        self.replace_tile(game, (x, y, self.origin.2), &format!("camping_02_{first}"));
        self.replace_tile(game, end, &format!("camping_02_{last}"));
    }
    fn fixed_shelter(&mut self, game: &Game, x: i32, y: i32, north: bool) {
        let (first, last, vertical) = if north {
            self.pick(&[(5, 4, true), (13, 12, true), (26, 27, false)])
        } else {
            self.pick(&[(2, 3, false), (14, 15, false), (25, 24, true)])
        };
        let start = (x - i32::from(!vertical), y - i32::from(vertical), self.origin.2);
        self.out.stamp_dirt(game, start);
        self.out.stamp_dirt(game, (x, y, self.origin.2));
        self.out.prop(
            game,
            start,
            &format!("camping_03_{first}"),
        );
        self.out
            .prop(game, (x, y, self.origin.2), &format!("camping_03_{last}"));
    }

    fn firepit_neighbor(&mut self, game: &Game) -> Option<At> {
        let (x, y, z) = self.origin;
        let mut choices = Vec::new();
        for i in x - 1..=x + 1 {
            for j in y - 1..=y + 1 {
                let at = (i, j, z);
                if at != self.origin && self.free_square(game, at, true, false) {
                    choices.push(at);
                }
            }
        }
        if choices.is_empty() {
            None
        } else {
            Some(self.pick(&choices))
        }
    }

    // Stock rolls these after trying to create the vehicle. The closure
    // includes its footprint before it is visible in the live vehicle map.
    pub(in crate::game) fn finish_vehicle_camp(
        &mut self,
        game: &mut Game,
        placed: bool,
        blocked: impl Fn(At) -> bool,
    ) -> Result<(), &'static str> {
        if self.rule.kind == SadCamp {
            let count = self.shelters + u32::from(placed);
            for _ in 0..self.n(1 + count, 5 + count) {
                if let Some(at) = self.draw_outside_vehicle(game, true, &blocked) {
                    if let Some(items) = game.clutter.zones.get("SadCampsite") {
                        let item = items[self.rng.below(items.len() as u32) as usize].clone();
                        self.pile_item(game, at, &item);
                    }
                }
            }
            if game.sandbox.zombies.stock_options().0 == 6 {
                return Ok(());
            }
            let amount = self.n(1 + count / 2, 2 + count);
            let outfit = self.pick(SAD_CAMP_OUTFITS);
            for _ in 0..amount {
                if let Some(at) = self.draw_outside_vehicle(game, true, &blocked) {
                    self.out.actor(game, at, outfit, 50, &mut self.rng)?;
                }
            }
        } else if self.rule.kind == SexyTime && placed && game.sandbox.zombies.stock_options().0 != 6 {
            let (x, y, z) = self.origin;
            let two_male = self.one(7);
            let two_female = self.one(7);
            // RZSSexyTime passes its "male" value to the femaleChance
            // argument but selects the clothing pool from the original flag.
            let pair = if two_male { [true, true] } else if two_female { [false, false] } else { [true, false] };
            for male in pair {
                let Some(at) = (0..100).find_map(|_| {
                    let at = (x - 4 + self.n(0, 8) as i32, y - 4 + self.n(0, 8) as i32, z);
                    let world = game.map.as_ref()?;
                    let sq = world.square(at.0, at.1, z)?;
                    (!blocked(at) && !game.vehicle_intersects_square(at)
                        && !sq.sprites.iter().any(|&id| world.tiles().is_water_tile(id)))
                        .then_some(at)
                }) else { continue };
                self.out.actor(game, at, "Naked", if male { 100 } else { 0 }, &mut self.rng)?;
                let shoes = self.pick(&["Base.Shoes_Random", "Base.Shoes_TrainerTINT"]);
                let top = self.pick(&[
                    "Base.Shirt_FormalWhite", "Base.Shirt_FormalWhite_ShortSleeve",
                    "Base.Tshirt_DefaultTEXTURE_TINT", "Base.Tshirt_PoloTINT",
                    "Base.Tshirt_WhiteLongSleeveTINT", "Base.Tshirt_WhiteTINT",
                ]);
                let bottom = if male {
                    self.pick(&["Base.TrousersMesh_DenimLight", "Base.Trousers_DefaultTEXTURE_TINT", "Base.Trousers_Denim"])
                } else {
                    self.pick(&["Base.Skirt_Knees", "Base.Skirt_Long", "Base.Skirt_Short", "Base.Skirt_Normal"])
                };
                for item in [shoes, top, bottom] {
                    self.pile_item(game, at, item);
                }
            }
        }
        Ok(())
    }
    pub(super) fn camp(&mut self, game: &mut Game) -> Result<(), &'static str> {
        let k = self.rule.kind;
        let (x, y, z) = self.origin;
        if matches!(
            k,
            ForestCamp
                | ForestCampEaten
                | HermitCamp
                | HillbillyHoedown
                | HunterCamp
                | RockerParty
                | SadCamp
                | SurvivalistCamp
                | TrapperCamp
                | VanCamp
        ) {
            let fire = if matches!(k, SadCamp | VanCamp) || self.one(2) {
                "camping_01_6"
            } else if matches!(k, ForestCamp | ForestCampEaten | RockerParty) {
                "camping_03_19"
            } else {
                "camping_03_16"
            };
            self.out.stamp_dirt(game, self.origin);
            self.out.prop(game, self.origin, fire);
        }
        match k {
            BurntWreck => {
                self.camp_car("normalburnt");
                if self.one(2) {
                    self.scatter(game, BURNT_WRECK_FOREST, 2, 5);
                }
            }
            BuryingCamp => {
                let horizontal = self.one(2);
                let (left, top) = (self.site.x, self.site.y);
                let pos = |i, d| {
                    if horizontal {
                        (left + 1 + i, top + d, z)
                    } else {
                        (left + d, top + 1 + i, z)
                    }
                };
                for i in 0..self.n(3, 7) as i32 {
                    let sprites = match (horizontal, i == 2) {
                        (true, true) => [22, 35, 34],
                        (true, false) => [22, 43, 42],
                        (false, true) => [23, 32, 33],
                        (false, false) => [23, 40, 41],
                    };
                    for (d, idx) in sprites.into_iter().enumerate() {
                        self.out.prop(
                            game,
                            pos(i, d as i32 + 2),
                            &format!("location_community_cemetary_01_{idx}"),
                        );
                    }
                    if i != 2 && self.one(2) {
                        let flower = self.n(16, 19);
                        self.out.prop(
                            game,
                            pos(i, 6),
                            &format!("vegetation_ornamental_01_{flower}"),
                        );
                    }
                }
                let at = pos(2, 5);
                self.pile_item(game, (at.0 + 1, at.1 + 1, z), "Base.Shovel");
                if game.sandbox.zombies.stock_options().0 != 6 && self.square(game).is_some() {
                    self.out
                        .actor(game, (at.0 + 1, at.1, z), "", 50, &mut self.rng)?;
                    if let Some(p) = self.out.packets.last_mut() {
                        p.x = (at.0 + 1) as f32;
                        p.y = at.1 as f32;
                        p.dir_angle_rads = std::f32::consts::PI;
                    }
                    let marks = self.n(7, 12) as u8;
                    self.camp_body(game, at, marks, None);
                }
                for item in ["Base.WhiskeyEmpty", "Base.WineEmpty"] {
                    self.drop(game, item);
                }
            }
            Campsite => {
                let fire = self.pick(&["camping_01_6", "camping_03_16", "camping_03_19"]);
                self.out.stamp_dirt(game, self.origin);
                self.out.prop(game, self.origin, fire);
                if self.one(2) {
                    self.pile_item(game, self.origin, "Base.TinCanEmpty");
                }
                let fancy = fire == "camping_03_19";
                let mut bench = false;
                let wood = !self.one(3);
                let (sheet, ns, ew) = if wood {
                    ("crafted_02", 58, 57)
                } else {
                    ("furniture_seating_outdoor_01", 20, 23)
                };
                for (dx, dy) in [(0, -2), (0, 2), (-2, 0), (2, 0)] {
                    if !self.one(3) {
                        continue;
                    }
                    bench = true;
                    for i in 0..2 {
                        let (at, idx) = if dx == 0 {
                            ((x - 1 + i, y + dy, z), ns + i)
                        } else {
                            ((x + dx, y + i, z), ew - i)
                        };
                        self.out.stamp_dirt(game, at);
                        self.out.prop(game, at, &format!("{sheet}_{idx}"));
                    }
                }
                let mut logs = 0;
                for (dx, dy) in [(0, -4), (-4, 0), (0, 4), (4, 0)] {
                    if logs >= 2 || !self.one(3) {
                        continue;
                    }
                    logs += 1;
                    for i in 0..2 {
                        let (at, idx) = if dx == 0 {
                            ((x - 1 + i, y + dy, z), 28 + i)
                        } else {
                            ((x + dx, y + i, z), 35 - i)
                        };
                        self.out.stamp_dirt(game, at);
                        self.out.prop(game, at, &format!("camping_01_{idx}"));
                    }
                }
                for (enabled, pump) in [(fancy || bench, true), (fancy && bench, false)] {
                    if enabled && self.one(3) {
                        if let Some(at) = self.draw_square(game, true) {
                            if (at.0 - x).abs().max((at.1 - y).abs()) > 1
                                && !self.out.tiles.iter().any(|(p, _)| *p == at)
                            {
                                let name = if pump {
                                    format!("camping_01_{}", self.n(64, 68))
                                } else {
                                    "trashcontainers_01_16".to_string()
                                };
                                self.out.stamp_dirt(game, at);
                                self.out.prop(game, at, &name);
                            }
                        }
                    }
                }
            }
            CharcoalBurner => {
                let i = self.n(48, 52);
                self.out.stamp_dirt(game, self.origin);
                self.out.prop(game, self.origin, &format!("crafted_02_{i}"));
                // Stock rolls the loop bound again at every iteration and
                // chooses one square per pile, not one square per item.
                if let Some(logs) = self.square(game) {
                    self.out.stamp_dirt(game, logs);
                    let mut count = 0;
                    while count < self.n(0, 10) {
                        self.pile_item(game, logs, "Base.Log");
                        count += 1;
                    }
                    if self.one(2) {
                        let (dx, dy) = self.pick(&[(1, 0), (0, 1), (-1, 0), (0, -1)]);
                        let near = (logs.0 + dx, logs.1 + dy, z);
                        if game.map.as_ref().is_some_and(|m| {
                            m.square(near.0, near.1, z)
                                .is_some_and(|s| m.tiles().is_walkable_floor(&s.sprites))
                        }) && !game.vehicle_intersects_square(near)
                        {
                            self.out.stamp_dirt(game, near);
                            let tool = self.pick(&[
                                "Base.GardenSaw",
                                "Base.HandAxeForged",
                                "Base.WoodAxeForged",
                            ]);
                            self.pile_item(game, near, tool);
                        }
                    }
                    if let Some(coal) = self.square(game) {
                        self.out.stamp_dirt(game, coal);
                        let mut count = 0;
                        while count < self.n(0, 51) {
                            self.pile_item(game, coal, "Base.CharcoalCrafted");
                            count += 1;
                        }
                    }
                }
            }
            OldFirepit => {
                let fire = self.pick(&["camping_01_6", "camping_03_16", "camping_03_19"]);
                self.out.stamp_dirt(game, self.origin);
                self.out.prop(game, self.origin, fire);
                if let Some(at) = self.firepit_neighbor(game) {
                    if self.one(2) {
                        self.pile_item(game, at, "Base.TinCanEmpty");
                    }
                }
                if self.one(2) {
                    if let Some(at) = self.firepit_neighbor(game) {
                        let item = self.pick(&["Base.PanForged", "Base.PotForged"]);
                        self.pile_item(game, at, item);
                    }
                }
            }
            OldShelter => {
                let fire = self.one(2);
                if fire {
                    for i in x - 1..=x + 1 {
                        for j in y - 1..=y + 1 {
                            self.out.clean_squares.insert((i, j, z));
                        }
                    }
                    let sprite = self.pick(&["camping_01_6", "camping_03_16"]);
                    self.out.stamp_dirt(game, self.origin);
                    self.out.prop(game, self.origin, sprite);
                }
                if self.one(2) {
                    self.random_shelter(game, x - 2, y, false);
                } else {
                    self.random_shelter(game, x, y - 2, true);
                }
                if !self.one(4) {
                    if self.one(2) {
                        self.pile_item(game, self.origin, "Base.TinCanEmpty");
                    }
                    if fire && self.one(2) {
                        let item = self.pick(&["Base.PanForged", "Base.PotForged"]);
                        self.pile_item(game, self.origin, item);
                    }
                    if !self.one(3) {
                        self.pool(game, "OldShelter", 1, 2);
                    }
                }
            }
            Dean => {
                self.out.stamp_dirt(game, self.origin);
                self.out.prop(game, self.origin, "camping_03_16");
                self.pile_item(game, self.origin, "Base.TinCanEmpty");
                let item = self.pick(&["Base.PanForged", "Base.PotForged", "Base.MetalCup"]);
                self.pile_item(game, self.origin, item);
                if self.one(2) {
                    self.fixed_shelter(game, x - 2, y, false);
                } else {
                    self.fixed_shelter(game, x, y - 2, true);
                }
                self.pool(game, "OldShelter", 2, 3);
                if game.sandbox.zombies.stock_options().0 != 6 {
                    if let Some(at) = self.draw_square(game, true) {
                        self.out.actor(game, at, "Dean", 0, &mut self.rng)?;
                        self.out.packets.last_mut().unwrap().skin_texture_index = 1;
                    }
                }
            }
            ForestCamp | ForestCampEaten => {
                let fire = self.pick(FOREST_CAMP_FIRE);
                self.pile_item(game, self.origin, fire);
                if k == ForestCampEaten {
                    let mut tx = x - 4;
                    let tents = if self.one(2) { 5 } else { 4 };
                    for _ in 0..tents {
                        self.tent(game, tx, y - 2, true);
                        tx += self.n(2, 4) as i32;
                    }
                } else {
                    self.camp_tents(game);
                    self.out
                        .prop(game, (x + 2, y, z), "furniture_seating_outdoor_01_19");
                }
                self.bag(game, "Base.Cooler", FOREST_CAMP_COOLER, 2, 5);
                self.scatter(game, FOREST_CAMP_FOREST, 3, 7);
                let outfit = self.pick(&["Camper", "Backpacker"]);
                if k == ForestCampEaten {
                    for _ in 0..self.n(3, 7) {
                        let marks = self.n(5, 10) as u8;
                        if game.sandbox.zombies.stock_options().0 != 6 {
                            if let Some(at) = self.square(game) {
                                self.camp_body(game, at, marks, Some(outfit));
                            }
                        }
                    }
                    if game.sandbox.zombies.stock_options().0 != 6 {
                        let marks = self.n(5, 10) as u8;
                        self.camp_body(game, (x, y + 3, z), marks, Some(outfit));
                        if self.square(game).is_some() {
                            self.out
                                .actor(game, (x + 1, y + 3, z), outfit, 50, &mut self.rng)?;
                            if let Some(p) = self.out.packets.last_mut() {
                                p.x = (x + 1) as f32;
                                p.y = (y + 3) as f32;
                                p.dir_angle_rads = std::f32::consts::PI;
                            }
                        }
                    }
                } else {
                    self.camp_group(game, outfit, 50, 1, 3)?;
                }
            }
            HermitCamp => {
                let fire = self.pick(HERMIT_CAMP_FIRE);
                self.pile_item(game, self.origin, fire);
                if self.one(10) {
                    self.pile_item(game, self.origin, "Base.FireplacePoker");
                }
                if self.one(2) {
                    self.random_shelter(game, x - 2, y, false);
                } else {
                    self.random_shelter(game, x, y - 2, true);
                }
                self.scatter(game, HERMIT_CAMP_FOREST, 2, 5);
                self.actor(game, "Hobbo", 50)?;
                self.bag(game, "Base.EmptySandbag", HERMIT_CAMP_BAG, 2, 5);
            }
            HillbillyHoedown => {
                for _ in 0..self.n(1, 3) {
                    self.tile(game, "location_restaurant_bar_01_26");
                }
                self.pool(game, "Hoedown", 3, 7);
                let count = self.n(3, 5);
                if game.sandbox.zombies.stock_options().0 != 6 {
                    if let Some(at) = self.square(game) {
                        for _ in 0..count {
                            self.out.actor(game, at, "Farmer", 50, &mut self.rng)?;
                        }
                    }
                }
                if self.one(2) {
                    self.bag(game, "Base.EmptySandbag", HILLBILLY_HOEDOWN_BAG, 2, 5);
                }
                if self.one(2) {
                    self.camp_car("Base.PickUpTruck");
                }
            }
            HunterCamp | TrapperCamp => {
                if k == TrapperCamp {
                    self.camp_tents(game);
                    for _ in 0..self.n(2, 5) {
                        let trap = self.pick(TRAPPER_CAMP_TRAP_LIST);
                        self.tile(game, trap);
                    }
                } else {
                    let car = self.pick(&[
                        "Base.PickUpVan",
                        "Base.PickUpTruck",
                        "Base.PickUpVan_Camo",
                        "Base.PickUpTruck_Camo",
                        "Base.OffRoad",
                    ]);
                    self.camp_car(car);
                    self.camp_tents(game);
                    self.scatter(game, HUNTER_CAMP_FOREST, 2, 5);
                }
                self.camp_group(game, "Hunter", 0, 2, 5)?;
                if k == HunterCamp && self.one(2) {
                    let (animal, breed) = self.pick(&[
                        ("doe", "whitetailed"),
                        ("buck", "whitetailed"),
                        ("turkeyhen", "meleagris"),
                        ("gobblers", "meleagris"),
                    ]);
                    self.beast(game, animal, breed, true);
                }
            }
            MurderScene => {
                if game.sandbox.zombies.stock_options().0 != 6 {
                    self.camp_body(game, self.origin, 10, None);
                }
                if self.one(2) {
                    self.camp_car("normalburnt");
                    if self.one(2) {
                        self.drop(game, "Base.EmptyPetrolCan");
                    }
                }
                if self.one(2) {
                    if let Some((i, j, _)) = self.square(game) {
                        self.out
                            .prop(game, (i, j, z), "location_community_cemetary_01_32");
                        self.out
                            .prop(game, (i + 1, j, z), "location_community_cemetary_01_33");
                        self.pile_item(game, (i, j + 2, z), "Base.Shovel");
                    }
                }
                for _ in 0..self.n(2, 5) {
                    let Some(at) = self.square(game) else {
                        continue;
                    };
                    let count = self.n(15, 20) as u8;
                    self.out.stain(at, self.rng.next_u64(), count);
                    let Some(names) = game.clutter.zones.get("MurderScene") else {
                        continue;
                    };
                    let name = names[self.rng.below(names.len() as u32) as usize].clone();
                    let index = self.out.edits.len();
                    self.pile_item(game, at, &name);
                    if let Some(item) = self
                        .out
                        .edits
                        .get_mut(index)
                        .and_then(|e| e.insert.as_mut())
                    {
                        weathered_weapon(game, item, &mut self.rng);
                        game.wear_story_clothing(item, &mut self.rng, [25, 50, 100, 0]);
                        game.wear_story_clothing(item, &mut self.rng, [0, 0, 100, 0]);
                        let cat = game.inventory.catalog();
                        if let Some(info) = cat
                            .info(item.registry_id())
                            .filter(|i| i.script.kind == "drainable")
                        {
                            let cap = nec_game::item_build::full_uses(info.script.use_delta);
                            let uses = 1 + self.rng.below((cap - 2).max(1) as u32) as i32;
                            if let Some(updated) = cat.with_item_uses(item, uses) {
                                *item = updated;
                            }
                        }
                    }
                }
                self.camp_group(game, "MobCasual", 0, 3, 4)?;
            }
            NastyMattress => {
                let horizontal = self.one(2);
                let dx = x + self.n(0, 3) as i32 - 1;
                let dy = y + self.n(0, 3) as i32 - 1;
                // The two pieces can both land outside the cleared 4x4 area.
                if horizontal {
                    self.replace_tile(game, (dx - 4, dy, z), "carpentry_02_76");
                    self.replace_tile(game, (dx - 3, dy, z), "carpentry_02_77");
                } else {
                    self.replace_tile(game, (dx, dy - 4, z), "carpentry_02_79");
                    self.replace_tile(game, (dx, dy - 3, z), "carpentry_02_78");
                }
                self.pool(game, "NastyMattress", 3, 7);
            }
            OccultActivity => {
                if self.one(2) {
                    self.out
                        .prop(game, (x, y - 1, z), "location_community_cemetary_01_30");
                    self.out.stamp_dirt(game, (x, y - 1, z));
                }
                self.out.stamp_dirt(game, self.origin);
                self.out.prop(game, self.origin, "camping_01_6");
                let east = (x + 1, y, z);
                self.pile_item(game, east, "Base.Book_Occult");
                self.pile_item(game, east, "Base.Paperback_Occult");
                if self.one(2) {
                    let extra = self.pick(&["Base.TarotCardDeck", "Base.OujaBoard"]);
                    self.pile_item(game, east, extra);
                }
                if self.one(3) {
                    self.pile_item(game, east, "Base.BlackRobe");
                }
                let index = self.out.edits.len();
                self.pile_item(game, east, "Base.Candle");
                if let Some(item) = self
                    .out
                    .edits
                    .get_mut(index)
                    .and_then(|e| e.insert.as_mut())
                {
                    let cat = game.inventory.catalog();
                    if let Some(info) = cat.info(item.registry_id()) {
                        let uses = nec_game::item_build::full_uses(info.script.use_delta) / 2;
                        if let Some(updated) = cat.with_item_uses(item, uses) {
                            *item = updated;
                        }
                    }
                }
                let west = self.pick(&[
                    "Base.HuntingKnife",
                    "Base.KitchenKnife",
                    "Base.SwitchKnife",
                    "Base.Machete",
                    "Base.FightingKnife",
                ]);
                let index = self.out.edits.len();
                self.pile_item(game, (x - 1, y, z), west);
                if let Some(item) = self.out.edits.get_mut(index).and_then(|e| e.insert.as_mut()) {
                    weathered_weapon(game, item, &mut self.rng);
                }
                let count = self.n(7, 12) as u8;
                self.out.stain((x, y + 1, z), self.rng.next_u64(), count);
                self.out.residents.push(Resident::Animal {
                    at: (x, y + 1, z),
                    seed: self.rng.next_u64(),
                    kind: "rabdoe".into(),
                    breed: "swamp".into(),
                    dead: true,
                    trailer: None,
                    tied: None,
                });
            }
            RangerSmith => {
                if game.sandbox.zombies.stock_options().0 != 6 {
                    self.camp_body(game, self.origin, 100, Some("Ranger"));
                }
                let (dx, dy) = self.pick(&[
                    (-1, -1),
                    (-1, 0),
                    (-1, 1),
                    (0, -1),
                    (0, 1),
                    (1, -1),
                    (1, 0),
                    (1, 1),
                ]);
                self.pile_item(game, (x + dx, y + dy, z), "Base.Bag_PicnicBasket");
            }
            RockerParty => {
                let fire = self.pick(ROCKER_PARTY_FIRE);
                self.pile_item(game, self.origin, fire);
                self.out.prop(game, (x + 2, y, z), "appliances_radio_01_8");
                if !self.one(4) {
                    let sx = x + self.n(0, 3) as i32 - 1;
                    let sy = y + self.n(0, 3) as i32 - 1;
                    self.sleeping_bag_or_tent(game, sx - 3, sy, false);
                    if self.n(0, 100) < 70 {
                        self.sleeping_bag_or_tent(game, sx, sy - 3, true);
                    }
                    if self.n(0, 100) < 70 {
                        self.sleeping_bag_or_tent(game, sx + 3, sy - 2, true);
                    }
                }
                let (outfit, bag, car) = self.pick(&[
                    ("Rocker", "Base.Bag_Schoolbag", "Base.PickUpTruck"),
                    ("Punk", "Base.Bag_Schoolbag_Patches", "Base.VanSeats"),
                    ("Redneck", "Base.Cooler", "Base.OffRoad"),
                    ("Backpacker", "Base.Bag_Schoolbag_Travel", "Base.VanSeats"),
                ]);
                self.camp_group(game, outfit, 50, 3, 8)?;
                if !self.one(3) {
                    self.camp_car(car);
                    if outfit != "Backpacker" && self.one(2) {
                        let start = self.out.tiles.len();
                        for _ in 0..self.n(1, 3) {
                            self.tile(game, "construction_01_5");
                        }
                        self.out.car_props = self.out.tiles.split_off(start);
                    }
                }
                for _ in 0..self.n(3, 7) {
                    if let Some(at) = self.draw_square(game, true) {
                        let item = self.pick(ROCKER_PARTY_FOREST);
                        self.pile_item(game, at, item);
                    }
                }
                if self.one(2) {
                    self.bag(game, bag, ROCKER_PARTY_BAG, 2, 5);
                }
            }
            SadCamp => {
                let sx = x + self.n(0, 3) as i32 - 1;
                let sy = y + self.n(0, 3) as i32 - 1;
                for (dx, dy, north) in [(-1, -3, true), (2, -2, true), (3, 3, false), (-3, 0, false)] {
                    if (dx == -3 && self.shelters == 0) || self.n(0, 100) < 60 {
                        self.sleeping_bag_or_tent(game, sx + dx, sy + dy, north);
                        self.shelters += 1;
                    }
                }
                if self.one(2) {
                    let car = self.pick(&[
                        "Base.SUV",
                        "Base.CarNormal",
                        "Base.CarStationWagon2",
                        "Base.CarStationWagon",
                    ]);
                    self.camp_car(car);
                }
            }
            SexyTime => {
                self.car = Some(("Base.VanAmbulance", x, y));
            }
            SurvivalistCamp => {
                if self.one(2) {
                    self.random_shelter(game, x - 2, y, false);
                } else {
                    self.random_shelter(game, x, y - 2, true);
                }
                self.pool(game, "SurvivalistCampsite", 2, 5);
                // Stock Next(4) cannot select case 4.
                let outfit = self.pick(&[
                    "Survivalist",
                    "Survivalist02",
                    "Survivalist03",
                    "Survivalist04",
                ]);
                self.actor(game, outfit, 50)?;
                for bag in [
                    "Base.Bag_FoodCanned",
                    "Base.Bag_SurvivorBag",
                    "Base.Bag_WeaponBag",
                    "Base.Bag_MedicalBag",
                    "Base.Bag_Sheriff",
                    "Base.Bag_ProtectiveCaseBulky_Survivalist",
                    "Base.Bag_ProtectiveCaseBulkyAmmo",
                ] {
                    if self.one(4) {
                        self.drop(game, bag);
                    }
                }
                let car = self.pick(&[
                    "Base.SUV",
                    "Base.PickUpVan",
                    "Base.PickUpTruck",
                    "Base.PickUpVan_Camo",
                    "Base.PickUpTruck_Camo",
                    "Base.OffRoad",
                ]);
                if self.one(2) {
                    self.camp_car(car);
                }
            }
            TragicPicnic => {
                let index = self.out.edits.len();
                self.pile_item(game, self.origin, "Base.Bag_PicnicBasket");
                let ring = "Base.Ring_Left_RingFinger_GoldDiamond";
                if let (Some(basket), Some(reg)) = (
                    self.out
                        .edits
                        .get_mut(index)
                        .and_then(|e| e.insert.as_mut()),
                    game.inventory.catalog().lookup(ring),
                ) {
                    let id = game.inventory.allocate_container_id();
                    if let (Some(mut bag), Some(item)) =
                        (basket.bag(), game.inventory.build_table_item(reg, id))
                    {
                        // TragicPicnic explicitly rolls the basket again, then
                        // adds the ring directly, outside the loot modifier.
                        use nec_game::inventory::SceneBag;
                        if let Some(fill) = self.out.bag_fills.get_mut(&basket.id()) {
                            if let SceneBag::Ground(pos) = *fill {
                                *fill = SceneBag::DoubleThenAppend(pos);
                            }
                        }
                        bag.contents.items.push(item);
                        bag.contents.explored = true;
                        if let Some(updated) = basket.with_bag(&bag) {
                            *basket = updated;
                        }
                    }
                }
                let near = |plan: &mut Self| {
                    let (dx, dy) = plan.pick(&[
                        (-1, -1),
                        (0, -1),
                        (1, -1),
                        (-1, 0),
                        (1, 0),
                        (-1, 1),
                        (0, 1),
                        (1, 1),
                    ]);
                    (plan.origin.0 + dx, plan.origin.1 + dy, plan.origin.2)
                };
                let entertainment = near(self);
                if self.one(2) {
                    self.pile_item(game, entertainment, "Base.GuitarAcoustic");
                } else {
                    self.pile_item(game, entertainment, "Base.Paperback_Sexy");
                    if self.one(2) {
                        self.pile_item(game, entertainment, "Base.Bra_Strapless_AnimalPrint");
                    }
                }
                let drinks = near(self);
                let wine = self.pick(&["Base.Wine", "Base.Wine2"]);
                for name in [wine, "Base.Corkscrew", "Base.GlassWine", "Base.GlassWine"] {
                    self.pile_item(game, drinks, name);
                }
                let sweets = near(self);
                self.pile_item(game, sweets, "Base.Chocolate_HeartBox");
                if self.one(2) {
                    let pillow = near(self);
                    self.pile_item(game, pillow, "Base.Pillow_Heart");
                }
            }
            VanCamp => {
                self.out
                    .prop(game, (x, y - 2, z), "furniture_seating_indoor_01_60");
                self.out.prop(game, (x - 1, y + 2, z), "carpentry_02_76");
                self.out.prop(game, (x, y + 2, z), "carpentry_02_77");
                self.bag(game, "Base.Briefcase", VAN_CAMP_BRIEFCASE, 2, 5);
                self.pool(game, "VanCamp", 2, 5);
                self.actor(game, "OfficeWorker", 0)?;
                self.camp_car("Base.Van");
            }
            WasteDump => {
                for _ in 0..self.n(6, 14) {
                    let name = self.pick(&[
                        "industry_01_22",
                        "industry_01_23",
                        "location_military_generic_01_6",
                        "location_military_generic_01_7",
                        "location_military_generic_01_14",
                        "location_military_generic_01_15",
                        "construction_01_5",
                        "crafted_01_32",
                    ]);
                    if let Some(at) = self.square(game) {
                        self.out.stamp_dirt(game, at);
                        self.out.prop(game, at, name);
                    }
                }
            }
            WaterPump => {
                let i = self.n(64, 68);
                self.out.stamp_dirt(game, self.origin);
                self.out.prop(game, self.origin, &format!("camping_01_{i}"));
                for name in ["Base.MetalCup", "Base.Bucket", "Base.BucketWood"] {
                    if self.one(2) {
                        self.pile_item(game, self.origin, name);
                        break;
                    }
                }
            }
            JackieJaye | Duke | KirstyKormick | FrankHemingway | SirTwiggy | AttachedAnimal
            | HogWild | OrphanedFawn | EscapedHerd | EscapedAnimal | FishingTrip | BBQParty
            | BeachParty | Baseball | MusicFest | MusicFestStage => unreachable!(),
        }
        Ok(())
    }
}
