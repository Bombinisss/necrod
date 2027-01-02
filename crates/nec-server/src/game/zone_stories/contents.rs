use super::{pools::*, *};
impl Plan<'_> {
    pub(super) fn drop(&mut self, game: &mut Game, name: &str) {
        self.scatter(game, &[name], 1, 2)
    }
    pub(super) fn pool(&mut self, game: &mut Game, key: &str, min: u32, end: u32) {
        for _ in 0..self.n(min, end) {
            if let Some(items) = game.clutter.zones.get(key) {
                let name = items[self.rng.below(items.len() as u32) as usize].clone();
                self.drop(game, &name);
            }
        }
    }
    pub(super) fn bag(&mut self, game: &mut Game, name: &str, pool: &[&str], min: u32, end: u32) {
        let i = self.out.edits.len();
        // Stock adds the scene pool before ItemSpawner rolls the ordinary
        // container distribution against the remaining capacity.
        let Some((x, y, _)) = self.draw_square(game, matches!(self.rule.kind, HermitCamp | RockerParty)) else {
            return;
        };
        let pos = [
            x as f32 + self.n(2, 9) as f32 / 10.,
            y as f32 + self.n(2, 9) as f32 / 10.,
        ];
        self.out.place_item(game, pos, name, false);
        let Some(mut item) = self.out.edits.get(i).and_then(|e| e.insert.clone()) else {
            return;
        };
        let Some(mut bag) = item.bag() else { return };
        bag.contents.items.clear();
        bag.contents.explored = true;
        for _ in 0..self.n(min, end) {
            let kind = self.pick(pool);
            // The zone scripts use ItemContainer.AddItem directly. Only the
            // outer placement and subsequent random fill consult loot settings.
            let Some(reg) = game.inventory.catalog().lookup(kind) else {
                continue;
            };
            let id = game.inventory.allocate_container_id();
            if let Some(nested) = game.inventory.build_table_item(reg, id) {
                bag.contents.items.push(nested);
            }
        }
        if let Some(updated) = item.with_bag(&bag) {
            item = updated;
            self.out.bag_fills.insert(item.id(), nec_game::inventory::SceneBag::Ground([pos[0], pos[1], self.origin.2 as f32]));
        }
        self.out.edits[i].insert = Some(item);
    }
    fn named(&mut self, game: &mut Game) -> Result<(), &'static str> {
        let k = self.rule.kind;
        if game.sandbox.zombies.stock_options().0 == 6 {
            return Ok(());
        }
        let Some(at) = self.square(game) else {
            return Ok(());
        };
        if matches!(k, KirstyKormick | FrankHemingway) {
            for _ in 0..self.n(15, 20) {
                self.out.actor(game, at, "", 50, &mut self.rng)?;
            }
        }
        let (outfit, sex) = match k {
            JackieJaye => ("Jackie_Jaye", 100),
            KirstyKormick => ("KirstyKormick", 100),
            Duke => ("Duke", 0),
            FrankHemingway => ("FrankHemingway", 0),
            SirTwiggy => ("Sir_Twiggy", 0),
            _ => unreachable!(),
        };
        let id = self.out.actor(game, at, outfit, sex, &mut self.rng)?;
        let named = self
            .out
            .packets
            .last_mut()
            .ok_or("missing named scene actor")?;
        named.skin_texture_index = match k {
            JackieJaye | FrankHemingway => 1,
            KirstyKormick | Duke => 4,
            SirTwiggy => 0,
            _ => unreachable!(),
        };
        let prop = match k {
            JackieJaye | KirstyKormick => {
                let name = if k == JackieJaye {
                    "Jackie Jaye"
                } else {
                    "Kirsty Cormick"
                };
                game.named_prop("Base.PressID")
                    .map_err(|_| "missing press ID")?
                    .with_display_name(&format!("{}: {name}", game.clutter.press_badge))
            }
            SirTwiggy => game
                .named_prop("Base.OfficialDocument")
                .map_err(|_| "missing license")?
                .with_display_name(&game.clutter.twiggy_license),
            _ => None,
        };
        if let Some(item) = prop {
            game.story_keys.entry(id).or_default().push(item);
        }
        Ok(())
    }
    pub(super) fn beast(&mut self, game: &Game, kind: &str, breed: &str, dead: bool) {
        if let Some(at) = self.square(game) {
            self.beast_at(at, kind, breed, dead);
        }
    }
    fn beast_at(&mut self, at: At, kind: &str, breed: &str, dead: bool) {
        self.out.residents.push(Resident::Animal {
            at,
            seed: self.rng.next_u64(),
            kind: kind.to_owned(),
            breed: breed.to_owned(),
            dead,
            trailer: None,
            tied: None,
        });
    }
    fn animals(&mut self, game: &mut Game) -> Result<(), &'static str> {
        let k = self.rule.kind;
        if k == OrphanedFawn {
            if let Some(at) = self.square(game) {
                self.beast_at(at, "doe", "whitetailed", true);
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
                let near = (at.0 + dx, at.1 + dy, at.2);
                if game.vermin_free(near) {
                    self.beast_at(near, "fawn", "whitetailed", false);
                } else {
                    self.beast(game, "fawn", "whitetailed", false);
                }
            }
            if let Some(at) = self.square(game) {
                if game.sandbox.zombies.stock_options().0 != 6 {
                    self.out.actor(game, at, "Hunter", 0, &mut self.rng)?;
                }
                let item = self.pick(&[
                    "Base.VarmintRifle",
                    "Base.HuntingRifle",
                    "Base.Shotgun",
                    "Base.DoubleBarrelShotgun",
                ]);
                self.out
                    .item(game, [at.0 as f32 + 0.5, at.1 as f32 + 0.5], item);
            }
        } else if k == HogWild {
            let Some(at) = self.square(game) else {
                return Ok(());
            };
            let seed = self.rng.next_u64();
            self.out.residents.push(Resident::Devoured { at, seed });
            self.out.stain(at, seed, 20);
            let mut effects = Rng::new(seed);
            let count = if self.one(3) {
                2 + u32::from(self.one(4))
            } else {
                1
            };
            for i in 0..count {
                let pos = if i == 0 {
                    at
                } else {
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
                    let near = (at.0 + dx, at.1 + dy, at.2);
                    if !game.vermin_free(near)
                        || self
                            .out
                            .residents
                            .iter()
                            .any(|r| matches!(r,Resident::Animal{at,..} if *at==near))
                    {
                        continue;
                    }
                    near
                };
                let pig = self.pick(&["boar", "sow"]);
                let breed = self.pick(&["largeblack", "landrace"]);
                self.beast_at(pos, pig, breed, false);
                self.out
                    .stain(pos, effects.next_u64(), 7 + effects.below(5) as u8);
            }
        } else {
            let breeds = [
                ("bull", "cow", "angus"),
                ("bull", "cow", "simmental"),
                ("bull", "cow", "holstein"),
                ("boar", "sow", "landrace"),
                ("boar", "sow", "largeblack"),
                ("ram", "ewe", "suffolk"),
                ("ram", "ewe", "rambouillet"),
                ("ram", "ewe", "friesian"),
                ("cockerel", "hen", "rhodeisland"),
                ("cockerel", "hen", "leghorn"),
            ];
            let (male, female, breed) =
                self.pick(&breeds[..if k == AttachedAnimal { 8 } else { 10 }]);
            let animal = if k == EscapedHerd || self.one(5) {
                male
            } else {
                female
            };
            if k == AttachedAnimal {
                let (Some(at), Some(stake)) = (self.square(game), self.square(game)) else {
                    return Ok(());
                };
                self.out
                    .prop(game, stake, "location_community_cemetary_01_31");
                self.out.residents.push(Resident::Animal {
                    at,
                    seed: self.rng.next_u64(),
                    kind: animal.to_owned(),
                    breed: breed.to_owned(),
                    dead: false,
                    trailer: None,
                    tied: self
                        .out
                        .tiles
                        .last()
                        .filter(|(pos, _)| *pos == stake)
                        .map(|_| (stake.0, stake.1)),
                });
                return Ok(());
            }
            self.beast(game, animal, breed, false);
            if k == EscapedHerd {
                for _ in 0..self.n(1, 6) {
                    self.beast(game, female, breed, false);
                }
            }
        }
        Ok(())
    }
    fn party(&mut self, game: &mut Game) -> Result<(), &'static str> {
        let k = self.rule.kind;
        let bbq = k == BBQParty;
        if bbq && self.one(2) {
            self.out.prop(game, self.origin, "appliances_cooking_01_35");
        } else if bbq || (k == BeachParty && self.one(2)) {
            let (x, y, z) = self.origin;
            for i in x - 1..=x + 1 {
                for j in y - 1..=y + 1 {
                    self.out.clean_squares.insert((i, j, z));
                }
            }
            let fire = if bbq || self.one(2) { "camping_03_19" } else { "camping_01_6" };
            if fire == "camping_03_19" {
                self.out.stamp_dirt(game, self.origin);
            }
            self.out.prop(game, self.origin, fire);
        }
        if k == BeachParty {
            for _ in 0..self.n(1, 4) {
                let (head, foot, dx, dy) = self.pick(&[
                    (25, 24, 0, 1),
                    (26, 27, 1, 0),
                    (28, 29, 0, -1),
                    (31, 30, -1, 0),
                ]);
                if let Some((x, y, z)) = self.square(game) {
                    for (at, id) in [((x, y, z), head), ((x + dx, y + dy, z), foot)] {
                        self.replace_tile(game, at, &format!("furniture_seating_outdoor_01_{id}"));
                    }
                }
            }
        }
        for _ in 0..self.n(1, if bbq { 4 } else { 3 }) {
            let i = self.n(16, 20);
            self.tile(game, &format!("furniture_seating_outdoor_01_{i}"));
        }
        if k == FishingTrip {
            self.car = Some(("Base.PickUpTruck", self.site.x, self.site.y));
            self.bag(game, "Base.Cooler", FISHING_TRIP_FISHES, 4, 10);
            self.bag(game, "Base.Tacklebox", FISHING_TRIP_FISHING_TOOLS, 3, 8);
            self.scatter(game, &["Base.FishingRod"], 2, 5);
            self.camp_group(game, "Fisherman", 0, 2, 5)?;
        } else {
            self.bag(game, "Base.Cooler", FOREST_CAMP_COOLER, 4, 8);
            self.pool(game, if bbq { "BBQ" } else { "BeachParty" }, 3, 7);
            if bbq {
                self.crowd(game, "Tourist", 50, 2, 7)?;
                self.actor(game, "Meat_Master", 50)?;
            } else {
                self.crowd(game, "Swimmer", 50, 3, 8)?;
                self.crowd(game, "Tourist", 50, 1, 3)?;
            }
        }
        Ok(())
    }
    pub(super) fn populate(&mut self, game: &mut Game) -> Result<(), &'static str> {
        self.out.level = self.origin.2 as i8;
        if !matches!(
            self.rule.kind,
            JackieJaye
                | Duke
                | KirstyKormick
                | FrankHemingway
                | SirTwiggy
                | AttachedAnimal
                | EscapedAnimal
                | EscapedHerd
                | OrphanedFawn
                | BBQParty
                | BeachParty
                | Baseball
                | MusicFest
                | MusicFestStage
        ) {
            self.out.clearing = Some((self.origin, self.rule.size));
        }
        if matches!(
            self.rule.kind,
            TrapperCamp
                | TragicPicnic
                | SurvivalistCamp
                | SadCamp
                | RockerParty
                | OldFirepit
                | Dean
                | HunterCamp
                | CharcoalBurner
                | Campsite
                | ForestCampEaten
                | HermitCamp
                | HillbillyHoedown
                | ForestCamp
        ) {
            let (x, y, z) = self.origin;
            for i in x - 1..=x + 1 {
                for j in y - 1..=y + 1 {
                    self.out.clean_squares.insert((i, j, z));
                }
            }
        }
        match self.rule.kind {
            JackieJaye | Duke | KirstyKormick | FrankHemingway | SirTwiggy => self.named(game)?,
            AttachedAnimal | HogWild | OrphanedFawn | EscapedHerd | EscapedAnimal => {
                self.animals(game)?
            }
            FishingTrip | BBQParty | BeachParty => self.party(game)?,
            Baseball => {
                let teams = [
                    "BaseballPlayer_KY",
                    "BaseballPlayer_Rangers",
                    "BaseballPlayer_Z",
                ];
                let first = self.n(0, 3);
                let second = (first + self.n(1, 3)) % 3;
                for _ in 0..20 {
                    if self.one(4) {
                        self.drop(game, "Base.BaseballBat");
                    }
                    if self.one(6) {
                        self.drop(game, "Base.Baseball");
                    }
                }
                for _ in 0..10 {
                    for team in [first, second] {
                        self.actor(game, teams[team as usize], 0)?;
                    }
                }
            }
            MusicFest => self.scatter(
                game,
                &[
                    "Base.BeerCan",
                    "Base.BeerBottle",
                    "Base.BeerCanEmpty",
                    "Base.BeerEmpty",
                ],
                20,
                50,
            ),
            MusicFestStage => {
                for _ in 0..2 {
                    let guitar = if self.one(4) {
                        "Base.GuitarAcoustic"
                    } else {
                        "Base.GuitarElectric"
                    };
                    self.drop(game, guitar);
                    if self.one(2) {
                        self.drop(game, "Base.GuitarPick");
                    }
                }
                for name in [
                    "Base.GuitarElectricBass",
                    "Base.Speaker",
                    "Base.Speaker",
                    "Base.Drumstick",
                    "Base.Bag_ProtectiveCaseBulky_Audio",
                ] {
                    self.drop(game, name);
                }
                for (name, odds) in [
                    ("Base.Keytar", 6),
                    ("Base.GuitarElectricNeck_Broken", 2),
                    ("Base.GuitarElectricBassNeck_Broken", 2),
                ] {
                    if self.one(odds) {
                        self.drop(game, name);
                    }
                }
                self.crowd(game, "Punk", 0, 4, 5)?;
                self.actor(game, "Punk", 100)?;
            }
            _ => self.camp(game)?,
        }
        Ok(())
    }
}
