use super::*;
use nec_game::inventory::ItemCatalog;

// FishingUtils.skillSizeLimit and fishSizeChancesBySkillLevel in 42.22.2.
const LIMITS: [f64; 11] = [1.4, 1.5, 1.9, 2.2, 2.3, 2.8, 4.5, 9., 27., 32., 45.];
const CHANCES: [[u32; 3]; 11] = [
    [95, 5, 0],
    [85, 15, 0],
    [75, 24, 1],
    [70, 25, 5],
    [60, 30, 10],
    [48, 40, 12],
    [35, 45, 20],
    [25, 45, 30],
    [20, 40, 40],
    [15, 40, 45],
    [10, 40, 50],
];

impl FishSizeRange {
    pub(super) fn setting(&mut self, line: &str, lures: &HashMap<String, Lure>) {
        let number = |prefix: &str| {
            line.strip_prefix(prefix)?
                .split_once(')')?
                .0
                .trim()
                .parse::<f64>()
                .ok()
        };
        if let Some(v) = number(":setMaxWeight(") {
            self.kg = v;
        }
        if let Some(v) = number(":setWeightFactor(") {
            self.factor = v;
        }
        if let Some(v) = number(":setTrophyLength(") {
            self.trophy_len = v;
        }
        if let Some(v) = number(":setTrophyWeight(") {
            self.trophy_kg = v;
        }
        if line.starts_with(":setPredator(true)") {
            self.predator = true;
        }
        if let Some((group, w)) = line
            .strip_prefix(":addLures(Fishing.lure.")
            .and_then(|v| v.split_once(','))
        {
            if let Some(w) = w
                .split_once(')')
                .and_then(|(v, _)| v.trim().parse::<f64>().ok())
            {
                for (name, l) in lures {
                    if l.group == group {
                        self.baits.insert(name.clone(), l.modifier * w);
                    }
                }
            }
        }
        if let Some((name, w)) = line
            .strip_prefix(".lure[\"")
            .and_then(|v| v.split_once("\"] = "))
        {
            if let Some(w) = w.split_whitespace().next().and_then(|v| v.parse().ok()) {
                self.baits.insert(name.into(), w);
            }
        }
    }
    fn bounds(&self) -> [i32; 4] {
        let span = self.max - self.min;
        [
            self.min as i32,
            (self.min + span * 0.3333).floor() as i32 + 1,
            (self.min + span * 0.6666).floor() as i32 + 1,
            self.max as i32 + 1,
        ]
    }
    fn size(&self, roll: u32, chances: [u32; 3]) -> (usize, i32, f64) {
        // Stock weights every length separately, not each bucket.
        let b = self.bounds();
        let weights = std::array::from_fn::<_, 3, _>(|i| chances[i] * (b[i + 1] - b[i]) as u32);
        let mut r = roll % weights.iter().sum::<u32>().max(1);
        let mut i = 0;
        while i < 2 && r >= weights[i] {
            r -= weights[i];
            i += 1;
        }
        let length = b[i] + (r / chances[i].max(1)) as i32;
        let t = f64::from(length - b[i]) / f64::from((b[i + 1] - 1 - b[i]).max(1));
        let kg = match i {
            0 => 0.1 + t * (self.kg * 0.2 - 0.1),
            1 => self.kg * (0.2 + t * 0.4),
            _ => self.kg * (0.6 + t * 0.4),
        };
        (i, length, kg.min(45. / 2.2))
    }
}

impl Fishing {
    pub(super) fn select_species(
        &self,
        lure: &str,
        level: usize,
        reeling: bool,
        rng: &mut Rng,
    ) -> Option<&str> {
        let eligible = || {
            self.species.iter().filter_map(|name| {
                let cfg = self.size_ranges.get(name)?;
                let weight = *cfg.baits.get(lure)?;
                (weight > 0. && cfg.kg <= LIMITS[level] && (!cfg.predator || reeling))
                    .then_some((name.as_str(), weight))
            })
        };
        let mut pick =
            eligible().map(|(_, w)| w).sum::<f64>() * rng.below(1_000_000) as f64 / 1_000_000.;
        eligible().find_map(|(name, w)| {
            pick -= w;
            (pick < 0.).then_some(name)
        })
    }
    pub(super) fn size_item(
        &self,
        catalog: &ItemCatalog,
        name: &str,
        item: &ItemRecord,
        rod: Option<(usize, bool)>,
        rng: &mut Rng,
    ) -> Option<(ItemRecord, f64)> {
        let cfg = self.size_ranges.get(name)?;
        let chances = match rod {
            None => [70, 30, 0],
            Some((level, false)) => CHANCES[level],
            Some((level, true)) => {
                let [a, b, c] = CHANCES[level];
                [2 * a + b + c, b, c]
            }
        };
        let (mut tier, mut length, mut kg) = cfg.size(rng.next_u64() as u32, chances);
        if rod.is_some_and(|(level, _)| level >= 8) && tier == 2 && rng.below(20) == 0 {
            if cfg.trophy_len > length as f64 {
                length = (length + rng.below(cfg.trophy_len as u32 - length as u32) as i32)
                    .max(cfg.max as i32);
                if length > cfg.max as i32 {
                    tier = 3;
                }
            }
            if cfg.trophy_kg > kg {
                kg = (kg + (cfg.trophy_kg - kg) * rng.below(1000000) as f64 / 1000000.).max(cfg.kg);
                if kg > cfg.kg {
                    tier = 3;
                }
            }
        }
        let mut food = item.food()?;
        let weight = (kg * 2.2) as f32;
        let factor = weight / catalog.weight(item).max(0.001);
        food.nutrition = food.nutrition.map(|v| v.map(|n| n * factor));
        food.base_hunger = Some(-(kg / cfg.factor).max(0.05) as f32);
        food.hunger_change = food.base_hunger;
        let mut item = item.with_food(&food)?.with_custom_weight(weight)?;
        if rod.is_some() && name != "Base.BaitFish" {
            if weight >= 45. {
                tier = 2;
            }
            let display = format!(
                "{} {} - {}cm",
                self.tiers[tier],
                catalog.display_name(name)?,
                length
            );
            item = item.with_display_name(&display)?;
        }
        Some((item, length as f64))
    }
}
