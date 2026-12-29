use super::{Game, Place, Record, Rng, Species};
use nec_proto::animal::{AnimalAllele, AnimalGene, MAX_ANIMAL_GENES};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

const FILE: &str = "AnimalGenomeDefinitions.lua";
const STOCK_GENES: &str = "AnimalGenomeDefinitions.genes[\"";

#[derive(Clone, Copy, Debug)]
struct Bounds {
    min: f32,
    max: f32,
    forced: bool,
    supported: bool,
}

impl Default for Bounds {
    fn default() -> Self {
        Self {
            min: 0.2,
            max: 0.6,
            forced: false,
            supported: true,
        }
    }
}

#[derive(Debug)]
pub(super) struct Definitions {
    disorders: Vec<String>,
    bounds: BTreeMap<String, Bounds>,
    ratios: BTreeMap<String, BTreeMap<String, f32>>,
}

#[derive(Clone, Debug)]
pub(super) struct Roster {
    disorders: Vec<String>,
    bounds: BTreeMap<String, Bounds>,
    ratios: Vec<(String, String, f32)>,
}

fn code(source: &str) -> impl Iterator<Item = &str> {
    source.lines().map(|line| {
        line.split_once("--")
            .map_or(line, |(head, _)| head)
            .trim()
            .trim_end_matches(';')
            .trim_end()
    })
}

fn gene_name(name: &str) -> Option<String> {
    let name = name.trim();
    (!name.is_empty()
        && name.len() <= 128
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'))
    .then(|| name.to_ascii_lowercase())
}

impl Definitions {
    pub(super) fn load(folder: &Path) -> Option<Self> {
        let path = folder.join(FILE);
        match std::fs::read_to_string(&path) {
            Ok(source) => match Self::parse(&source) {
                Ok(found) => Some(found),
                Err(reason) => {
                    eprintln!("m8: {}: {reason}", path.display());
                    None
                }
            },
            Err(error) => {
                eprintln!("m8: could not load {}: {error}", path.display());
                None
            }
        }
    }

    fn parse(source: &str) -> Result<Self, &'static str> {
        let mut definitions = BTreeMap::<_, Bounds>::new();
        let mut ratios = BTreeMap::<String, BTreeMap<String, f32>>::new();
        for line in code(source).filter_map(|line| line.strip_prefix(STOCK_GENES)) {
            let (name, field) = line.split_once("\"]").ok_or("malformed gene name")?;
            let name = gene_name(name).ok_or("invalid gene name")?;
            let (field, value) = field.split_once('=').ok_or("malformed gene assignment")?;
            let (field, value) = (field.trim(), value.trim());
            if field.is_empty() {
                if value != "{}" || definitions.insert(name, Bounds::default()).is_some() {
                    return Err("invalid or duplicate gene declaration");
                }
                continue;
            }
            let def = definitions
                .get_mut(&name)
                .ok_or("gene field before declaration")?;
            match field {
                ".minValue" => def.min = value.parse().unwrap_or(f32::NAN),
                ".maxValue" => def.max = value.parse().unwrap_or(f32::NAN),
                ".forcedValues" => match value {
                    "true" => def.forced = true,
                    "false" => def.forced = false,
                    _ => def.supported = false,
                },
                ".ratio" if value == "{}" => {
                    ratios.entry(name).or_default();
                }
                field if field.starts_with(".ratio[\"") => {
                    let target = field.strip_prefix(".ratio[\"").and_then(|field| field.strip_suffix("\"]"))
                        .and_then(gene_name).ok_or("invalid ratio target")?;
                    let value = value.parse::<f32>().ok().filter(|value| value.is_finite()).ok_or("invalid gene ratio")?;
                    ratios.entry(name).or_default().insert(target, value);
                }
                _ => def.supported = false,
            }
        }
        if definitions.is_empty() {
            return Err("no definitions");
        }
        let disorders = code(source).filter_map(|line| {
            let tail = line.strip_prefix("AnimalGenomeDefinitions.geneticDisorder[\"")?;
            gene_name(tail.split_once("\"]")?.0)
        }).collect::<BTreeSet<_>>().into_iter().collect();
        Ok(Self { bounds: definitions, ratios, disorders })
    }

    pub(super) fn roster(
        &self,
        source: &str,
        group: &str,
        breed: &str,
        kind: &str,
    ) -> Result<Roster, &'static str> {
        self.definition_roster(source, group, breed, kind, false)
    }

    pub(super) fn trapped_roster(
        &self, source: &str, group: &str, breed: &str, kind: &str,
    ) -> Result<Roster, &'static str> {
        self.definition_roster(source, group, breed, kind, true)
    }

    fn definition_roster(
        &self, source: &str, group: &str, breed: &str, kind: &str, trapped: bool,
    ) -> Result<Roster, &'static str> {
        let reference = format!("AnimalDefinitions.animals[\"{kind}\"].genes");
        let roster = format!("AnimalDefinitions.genome[\"{group}\"].genes");
        let forced =
            format!("AnimalDefinitions.breeds[\"{group}\"].breeds[\"{breed}\"].forcedGenes");
        let Some((_, assigned)) = code(source)
            .filter_map(|line| line.split_once('='))
            .find(|(field, _)| field.trim() == reference)
        else {
            return Err("missing gene roster reference");
        };
        if assigned.trim() != roster || (!trapped && code(source).any(|line| line.starts_with(&forced))) {
            return Err("unsupported roster or breed overrides");
        }
        let mut names = BTreeSet::new();
        for line in code(source).filter_map(|line| line.strip_prefix(&roster)) {
            let (left, right) = line.split_once('=').ok_or("malformed gene roster")?;
            let (left, right) = (left.trim(), right.trim());
            if left.is_empty() && right == "{}" {
                continue;
            }
            let key = left
                .strip_prefix("[\"")
                .and_then(|key| key.strip_suffix("\"]"))
                .and_then(gene_name)
                .ok_or("invalid roster gene key")?;
            let name = right
                .strip_prefix('"')
                .and_then(|name| name.strip_suffix('"'))
                .and_then(gene_name)
                .ok_or("invalid roster gene value")?;
            if key != name {
                return Err("roster gene reference differs from its key");
            }
            names.insert(name);
        }
        if names.len() > MAX_ANIMAL_GENES || (!trapped && !names.contains("fertility")) {
            return Err("gene roster must fit the codec and include fertility");
        }
        let rows: Result<BTreeMap<_, _>, _> = names
            .into_iter()
            .map(|name| {
                let bounds = self
                    .bounds
                    .get(&name)
                    .ok_or("missing referenced gene definition")?;
                if !bounds.supported || (!trapped && self.ratios.contains_key(&name))
                    || !(0.0..=1.0).contains(&bounds.min)
                    || !(bounds.min..=1.0).contains(&bounds.max)
                {
                    return Err("unsupported gene declaration or invalid bounds");
                }
                Ok((name, *bounds))
            })
            .collect();
        let mut rows = rows?;
        if trapped {
            for line in code(source).filter_map(|line| line.strip_prefix(&forced)) {
                let Some(line) = line.strip_prefix("[\"") else { continue };
                let (name, assignment) = line.split_once("\"]").ok_or("invalid forced gene name")?;
                let (field, value) = assignment.split_once('=').ok_or("invalid forced gene field")?;
                let name = gene_name(name).ok_or("invalid forced gene reference")?;
                let bounds = rows.get_mut(&name).ok_or("forced gene not in roster")?;
                match field.trim() {
                    "" if value.trim() == "{}" => bounds.forced = true,
                    ".minValue" => bounds.min = value.trim().parse().map_err(|_| "invalid forced trait minimum")?,
                    ".maxValue" => bounds.max = value.trim().parse().map_err(|_| "invalid forced trait maximum")?,
                    _ => return Err("unsupported forced gene field"),
                }
            }
            if rows.values().any(|bounds| !(0.0..=1.0).contains(&bounds.min) || !(bounds.min..=1.0).contains(&bounds.max)) {
                return Err("invalid forced gene bounds");
            }
        }
        let ratios = if trapped {
            self.ratios.iter().filter(|(source, _)| rows.contains_key(*source)).flat_map(|(source, targets)| {
                targets.iter().filter(|(target, _)| rows.contains_key(*target))
                    .map(|(target, &value)| (source.clone(), target.clone(), value))
            }).collect()
        } else {
            Vec::new()
        };
        Ok(Roster { bounds: rows, ratios, disorders: self.disorders.clone() })
    }

    pub(super) fn size_gene_range(&self) -> Option<(f32, f32)> {
        let bounds = self.bounds.get("maxsize")?;
        (bounds.supported && bounds.forced && bounds.min > 0.0 && bounds.min <= bounds.max
            && bounds.max <= 1.0).then_some((bounds.min, bounds.max))
    }
}

fn dominance_threshold(value: f32) -> u32 {
    let distance = (value - 0.5).abs();
    [
        (0.45, 90),
        (0.4, 80),
        (0.3, 75),
        (0.2, 60),
        (0.15, 50),
        (0.1, 40),
    ]
    .into_iter()
    .find_map(|(cutoff, chance)| (f64::from(distance) > cutoff).then_some(chance))
    .unwrap_or(30)
}

fn unit(rng: &mut Rng) -> f32 {
    ((rng.next_u64() >> 40) as f32) * (1.0 / 16_777_216.0)
}

/// Fresh rows choose expression once. Loaded 42.23 rows already carry it.
pub(super) fn select_live_allele(gene: &AnimalGene, rng: &mut Rng) -> usize {
    if gene.alleles.iter().any(|a| a.used) {
        return usize::from(!gene.alleles[0].used);
    }
    match (gene.alleles[0].dominant, gene.alleles[1].dominant) {
        (true, false) => 0,
        (false, true) => 1,
        _ => rng.below(2) as usize,
    }
}

impl Bounds {
    fn allele(self, name: &str, rng: &mut Rng) -> AnimalAllele {
        let mut value = self.min + unit(rng) * (self.max - self.min);
        if !self.forced && rng.below(100) < 15 {
            value = unit(rng);
        }
        AnimalAllele {
            used: false,
            name: name.to_owned(),
            value,
            ratio: 0.0,
            dominant: rng.below(100) > dominance_threshold(value),
            disorder: String::new(),
        }
    }
}

pub(in crate::game::animals) fn next_gene_id(rng: &mut Rng, ids: &mut HashSet<i32>) -> i32 {
    loop {
        let id = rng.below(1_000_000) as i32;
        if ids.insert(id) {
            return id;
        }
    }
}

impl Roster {
    pub(in crate::game::animals) fn contains(&self, name: &str) -> bool {
        self.bounds.contains_key(name)
    }

    fn mutate(&self, allele: &mut AnimalAllele, rng: &mut Rng) {
        if rng.below(100) <= 10 {
            allele.value += if rng.below(2) == 0 { 0.05 } else { -0.05 };
        }
        if rng.below(100) <= 5 { allele.value += 0.2; }
        if rng.below(100) <= 5 { allele.dominant = !allele.dominant; }
        if allele.disorder.is_empty() && rng.below(100) <= 2 && !self.disorders.is_empty() {
            allele.disorder = self.disorders[rng.below(self.disorders.len() as u32) as usize].clone();
        }
        if rng.below(100) <= 2 { allele.disorder.clear(); }
        allele.value = allele.value.max(0.05);
    }

    pub(super) fn finish_child(&self, rows: &mut [AnimalGene], rng: &mut Rng) {
        // AnimalGene.initGenesFromParents selects expression before changing dominance.
        for gene in rows.iter_mut() {
            gene.alleles[0].used = false;
            gene.alleles[1].used = false;
            gene.set_expressed(select_live_allele(gene, rng));
        }
        for gene in rows.iter_mut() {
            for allele in &mut gene.alleles {
                allele.ratio = 0.;
                self.mutate(allele, rng);
            }
        }
        for (source, target, ratio) in &self.ratios {
            let Some(i) = rows.iter().position(|g| &g.name == source) else { continue };
            let delta = ratio - rows[i].expressed().value;
            if let Some(gene) = rows.iter_mut().find(|g| &g.name == target) {
                for allele in &mut gene.alleles {
                    allele.ratio = (allele.value + delta).max(0.01 + 0.04 * unit(rng));
                }
            }
        }
    }

    pub(super) fn generate(&self, seed: u64) -> Vec<Vec<u8>> {
        let mut rng = Rng::new(seed);
        let mut ids = HashSet::new();
        let mut genes: BTreeMap<_, _> = self.bounds
            .iter()
            .map(|(name, bounds)| {
                (name.as_str(), AnimalGene {
                    id: next_gene_id(&mut rng, &mut ids),
                    name: name.clone(),
                    alleles: [bounds.allele(name, &mut rng), bounds.allele(name, &mut rng)],
                })
            })
            .collect();
        for gene in genes.values_mut() {
            gene.set_expressed(select_live_allele(gene, &mut rng));
        }
        for (source, target, ratio) in &self.ratios {
            let gene = &genes[source.as_str()];
            let penalty = ratio - gene.expressed().value;
            if let Some(gene) = genes.get_mut(target.as_str()) {
                for allele in &mut gene.alleles {
                    allele.ratio = (allele.value + penalty).max(0.01 + 0.04 * unit(&mut rng));
                }
            }
        }
        genes.into_values().map(|gene| gene.encode()).collect()
    }
}

fn founder_seed(world: u64, record: &Record, species: &Species) -> u64 {
    let identity = record
        .kind
        .bytes()
        .chain([0])
        .chain(record.breed(species).bytes())
        .chain([0])
        .chain(record.spawn.bytes());
    let hash = identity.fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    let staff_id = if record.spawn.is_empty() {
        record.id as u64
    } else {
        0
    };
    world ^ 0x706f_756c_7472_7901 ^ hash ^ staff_id.rotate_left(32)
}

impl Game {
    pub(super) fn stage_poultry_founder_genome(&self, record: &mut Record) {
        if record.id <= 0
            || record.mother.is_some()
            || record.promoted
            || !record.genome.is_empty()
            || !record.health.is_finite()
            || record.health <= 0.0
            || !matches!(record.place, Place::Ground | Place::Hutch(_))
        {
            return;
        }
        let Some(species) = self.animals.species.get(&record.kind) else {
            return;
        };
        let Some(roster) = record.roster(species) else {
            return;
        };
        // The server sets zombie_seed from the same persisted world seed
        // used to initialize inventory and climate. This RNG is independent.
        record.genome = roster.generate(founder_seed(self.zombie_seed, record, species));
    }

    pub(super) fn known_ranch_founder(&self, record: &Record) -> bool {
        self.animals.founder_spawns.get(&record.spawn) == Some(&record.kind)
    }

    pub(super) fn migrate_poultry_founders(&mut self) -> Result<(), &'static str> {
        let updates: Vec<_> = self
            .animals
            .records
            .iter()
            .filter_map(|(&id, record)| {
                if !record.genome.is_empty() || !self.known_ranch_founder(record) {
                    return None;
                }
                let mut record = record.clone();
                self.stage_poultry_founder_genome(&mut record);
                (!record.genome.is_empty()).then_some((id, record))
            })
            .collect();
        for (id, record) in updates {
            self.commit_animal(id, record, &[], Vec::new())?;
        }
        Ok(())
    }
}

#[cfg(test)]
pub(super) fn possible_child(parent: &AnimalAllele, child: &AnimalAllele) -> bool {
    parent.name == child.name && [-0.05, 0., 0.05, 0.15, 0.2, 0.25].iter()
        .any(|delta| ((parent.value + delta).max(0.05) - child.value).abs() < 0.000001)
}

#[cfg(test)]
mod tests {
    #[test]
    fn live_allele_selection_matches_dominance_and_random_ties() {
        use nec_proto::animal::{AnimalAllele, AnimalGene};
        let allele = |dominant| AnimalAllele { used: false, name: "resistance".into(), value: 1.0, ratio: 0.0, dominant, disorder: String::new() };
        let mut gene = AnimalGene { id: 1, name: "resistance".into(), alleles: [allele(true), allele(false)] };
        let mut rng = nec_game::loot::Rng::new(42);
        assert_eq!(super::select_live_allele(&gene, &mut rng), 0);
        gene.alleles = [allele(false), allele(true)];
        assert_eq!(super::select_live_allele(&gene, &mut rng), 1);
        gene.alleles = [allele(true), allele(true)];
        let selections: std::collections::HashSet<_> = (0..100).map(|_| super::select_live_allele(&gene, &mut rng)).collect();
        assert_eq!(selections.len(), 2);
        gene.alleles = [allele(false), allele(false)];
        let selections: std::collections::HashSet<_> = (0..100).map(|_| super::select_live_allele(&gene, &mut rng)).collect();
        assert_eq!(selections.len(), 2);
    }
    use super::*;
    use crate::game::animals::{animal_chunk_at, populate_species, AnimalRules, STATE};
    use crate::game::Target;
    use nec_game::{fixtures::store_with_failure_injection, GameData};
    use nec_persist::SqliteStore;
    use nec_proto::animal::Location;
    use nec_proto::{PacketType, Reader};
    use std::path::PathBuf;

    #[test]
    fn breed_overrides_mutations_ratios_and_disorder_expression() {
        let animals = populate_species(&media());
        let cow = &animals["cow"];
        let mut a = Record::newborn(1, "cow".into(), (1,1,0), 0.);
        a.breed = Some("angus".into());
        let roster = a.roster(cow).expect("Angus roster");
        assert!(roster.disorders.contains(&"sterile".to_owned()));
        for kind in ["sow","boar","ewe","ram","cow","bull"] {
            for (name,breed) in &animals[kind].breeds {
                assert!(breed.roster.is_some(), "{kind} {name}");
            }
        }
        let parents = rows(&roster.generate(44));
        let mut observed = [false; 6];
        for seed in 0..1024 {
            let mut rng = Rng::new(seed);
            let mut gene = parents["meatratio"].clone();
            let base = &mut gene.alleles[0];
            base.value = 0.5;
            base.dominant = false;
            base.disorder.clear();
            roster.mutate(base,&mut rng);
            observed[0] |= base.value == 0.45;
            observed[1] |= base.value == 0.55;
            observed[2] |= base.value > 0.6;
            observed[3] |= base.dominant;
            observed[4] |= !base.disorder.is_empty();
            base.value = 0.;
            base.disorder = "skinny".into();
            roster.mutate(base,&mut rng);
            assert!(base.value >= 0.05);
            observed[5] |= base.disorder.is_empty();
        }
        assert_eq!(observed, [true;6]);
        let mut child: Vec<_> = parents.into_values().collect();
        roster.finish_child(&mut child,&mut Rng::new(1));
        let meat = child.iter().find(|r| r.name == "meatratio").unwrap();
        assert!(meat.alleles.iter().all(|a| a.ratio > 0.));
        let mut gene = meat.clone();
        gene.alleles[0].disorder = "skinny".into();
        gene.alleles[1].disorder.clear();
        a.genome = vec![gene.encode()];
        assert!(!crate::game::animals::needs::Needs::read(&a,true).unwrap().skinny);
        gene.alleles[1].disorder = "skinny".into();
        a.genome = vec![gene.encode()];
        assert!(crate::game::animals::needs::Needs::read(&a,true).unwrap().skinny);
    }

    fn media() -> PathBuf {
        nec_game::find_media_dir().expect("stock media fixtures")
    }

    fn rows(genome: &[Vec<u8>]) -> BTreeMap<String, AnimalGene> {
        genome
            .iter()
            .map(|bytes| {
                let mut read = Reader::new(bytes);
                let gene = AnimalGene::read(&mut read).unwrap();
                read.finish().unwrap();
                assert_eq!(gene.encode(), *bytes);
                (gene.name.clone(), gene)
            })
            .collect()
    }

    fn eligible_pair(game: &mut Game, first: i16, second: i16, at: (i32,i32,i32)) {
        let mut data = vec![1,1];
        data.extend(f64::from(first).to_be_bytes());
        for v in [at.0-5,at.1-5,0,10,10] { data.extend(v.to_be_bytes()); }
        nec_proto::services::put_utf(&mut data,"AnimalZone");
        nec_proto::services::put_utf(&mut data,"Flock");
        data.extend(0_i32.to_be_bytes());
        game.sync_pen(1,&data);
        for id in [first, second] {
            let a = game.animals.records.get_mut(&id).unwrap();
            a.born = a.born.min(game.world_age - 200. * 24.);
            game.animals.needs.entry(a.id).or_default().fertility = Some(1.);
        }
    }

    fn mating_age(id: i16, after: f64) -> f64 {
        (1..10_000)
            .map(|n| after + f64::from(n) / 10_000.0)
            .find(|sample| {
                ((u64::from(id as u16).wrapping_mul(0x9e37_79b1) ^ sample.to_bits())
                    .rotate_left(11))
                    % 311
                    == 0
            })
            .unwrap()
    }

    #[test]
    fn authored_rosters_use_valid_stock_bounds_and_deduplicate_normalized_names() {
        let media = media();
        let folder = media.join("lua/shared/Definitions/animal");
        let species = populate_species(&media);
        for (kind, count) in [
            ("hen", 13),
            ("cockerel", 13),
            ("turkeyhen", 14),
            ("gobblers", 14),
        ] {
            let roster = species[kind].founder_roster.as_ref().unwrap();
            assert_eq!(roster.bounds.len(), count);
            assert!(roster.contains("fertility"));
            assert_eq!(roster.contains("eggclutch"), count == 14);
            assert_eq!(
                (roster.bounds["fertility"].min, roster.bounds["fertility"].max),
                (0.75, 0.95)
            );
            assert_eq!((roster.bounds["stress"].min, roster.bounds["stress"].max), (0.2, 0.6));
            assert_eq!(rows(&roster.generate(41)), rows(&roster.generate(41)));
            assert_ne!(rows(&roster.generate(41)), rows(&roster.generate(42)));
            for seed in 0..16 {
                let rows = rows(&roster.generate(seed));
                assert_eq!(
                    rows.values()
                        .map(|gene| gene.id)
                        .collect::<HashSet<_>>()
                        .len(),
                    count
                );
                for gene in rows.values() {
                    assert!((0..1_000_000).contains(&gene.id));
                    for allele in &gene.alleles {
                        assert_eq!(allele.name, gene.name);
                        assert!(allele.disorder.is_empty());
                        assert_eq!(allele.ratio, 0.0);
                        assert!((0.0..=1.0).contains(&allele.value));
                        let bounds = roster.bounds[&gene.name];
                        if bounds.forced {
                            assert!((bounds.min..=bounds.max).contains(&allele.value));
                        }
                    }
                }
            }
        }
        for kind in ["chick", "turkeypoult", "cow", "sow"] {
            assert!(species[kind].founder_roster.is_none());
        }
        let input = std::fs::read_to_string(folder.join(FILE)).unwrap();
        let roster_source = std::fs::read_to_string(folder.join("ChickenDefinitions.lua")).unwrap();
        let defs = Definitions::parse(&input).unwrap();
        let normalized = format!("{roster_source}\nAnimalDefinitions.genome[\"chicken\"].genes[\"FERTILITY\"] = \"Fertility\";");
        assert_eq!(
            defs.roster(&normalized, "chicken", "rhodeisland", "hen")
                .unwrap()
                .bounds
                .len(),
            13
        );
        let override_source = format!("{roster_source}\nAnimalDefinitions.breeds[\"chicken\"].breeds[\"rhodeisland\"].forcedGenes = {{}};");
        assert!(defs
            .roster(&override_source, "chicken", "rhodeisland", "hen")
            .is_err());
        let malformed = input.replace(".minValue = 0.85", ".minValue = NaN");
        assert!(Definitions::parse(&malformed)
            .unwrap()
            .roster(&roster_source, "chicken", "rhodeisland", "hen")
            .is_err());
        assert!(Definitions::load(&folder.join("missing-test-folder")).is_none());
    }

    #[test]
    fn native_ranch_founders_mate_lay_and_transmit_saved_alleles_after_reopen() {
        use crate::game::animals::maturity::tests::{drop_onto_floor, hutch_argument, request};
        let media = media();
        let data = GameData::load(&media, "Muldraugh, KY").unwrap();
        let path =
            std::env::temp_dir().join(format!("necrod-stock-founders-{}.db", std::process::id()));
        let open = || {
            let (store, fail) =
                store_with_failure_injection(Box::new(SqliteStore::open(&path).unwrap()));
            let mut game = Game::new(data.inventory(store, 41));
            game.set_zombie_seed(41);
            game.set_world(data.world.clone());
            game.load_topology(Some(&media)).unwrap();
            let mut rules = AnimalRules::default();
            game.sandbox.animal_ranch_chance = 6;
            rules.tick_seasons = false;
            game.load_animals(Some(&media), &data.game_map, rules)
                .unwrap();
            (game, fail)
        };
        let (mut game, fail) = open();
        // This migration fixture deliberately exercises the historical pair keys.
        // Authored chickensmall profiles have no rooster and use a single batch.
        game.animals.ranches.clear();
        game.animals.spawns = super::super::zone_spawns(
            &media, &data.game_map, &mut Vec::new(), &mut std::collections::HashMap::new(),
        );
        let at = (10_718, 9_393, 0);
        let chunk = animal_chunk_at(at.0, at.1);
        game.prepare_character(1, "ranchhand", 0, &[], &[], &[])
            .unwrap();
        game.positions
            .insert(1, (at.0 as f32 + 0.5, at.1 as f32 + 0.5, 0.0));
        fail();
        game.animal_chunk(1, chunk.0, chunk.1);
        assert!(game.animals.records.values().all(|r| r.kind != "hen"));
        let next = game.animals.next;
        game.animal_chunk(1, chunk.0, chunk.1);
        assert_eq!(game.animals.next, next + 1);
        let sire_chunk = animal_chunk_at(at.0 + 2, at.1);
        game.animal_chunk(1, sire_chunk.0, sire_chunk.1);
        let by_kind = |game: &Game, kind: &str| {
            game.animals
                .records
                .iter()
                .find(|(_, record)| record.kind == kind)
                .map(|(&id, _)| id)
                .unwrap()
        };
        let hen_id = by_kind(&game, "hen");
        let sire_id = by_kind(&game, "cockerel");
        let mut hen = game.animals.records[&hen_id].clone();
        let sire = game.animals.records[&sire_id].clone();
        let hen_rows = rows(&hen.genome);
        let sire_rows = rows(&sire.genome);
        assert_eq!((hen_rows.len(), sire_rows.len()), (13, 13));
        assert_ne!(hen_rows, sire_rows);
        let age = game.world_age;
        let saved = hen
            .view(
                hen_id,
                &game.animals.species["hen"],
                Location::Ground,
                age,
                false,
            )
            .save();
        let mut read = Reader::new(&saved);
        read.take(32 + nec_proto::player::STAT_COUNT * 4).unwrap();
        for _ in 0..3 {
            read.utf().unwrap();
        }
        read.take(13).unwrap();
        assert_eq!(read.i32().unwrap(), 13);
        for gene in hen_rows.values() {
            assert_eq!(AnimalGene::read(&mut read).unwrap(), *gene);
        }
        game.tick_animals(0);
        assert!(game
            .outbox
            .iter()
            .any(|out| out.target == Target::Player(1)
                && out.kind == PacketType::AnimalUpdateReliable));

        // Existing authorization and add command generate both turkey adults.
        assert_eq!(
            game.console_command("adduser poultrystaff necrod-fixture"),
            "Account updated."
        );
        assert_eq!(
            game.console_command("setrole poultrystaff admin"),
            "Account updated."
        );
        let login = nec_proto::Login {
            username: "poultrystaff".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(2, std::net::Ipv4Addr::LOCALHOST.into(), &login)
            .unwrap();
        game.positions
            .insert(2, (at.0 as f32 + 0.5, at.1 as f32 + 0.5, 0.0));
        for kind in ["turkeyhen", "gobblers"] {
            use nec_proto::table::{Command, Value};
            game.on_animal_command(
                2,
                &Command {
                    slot: 0,
                    module: "animal".into(),
                    verb: "add".into(),
                    args: vec![
                        (Value::Text("type".into()), Value::Text(kind.into())),
                        (Value::Text("x".into()), Value::Number(f64::from(at.0))),
                        (Value::Text("y".into()), Value::Number(f64::from(at.1))),
                        (Value::Text("z".into()), Value::Number(0.0)),
                    ],
                },
            );
            assert_eq!(game.animals.records[&by_kind(&game, kind)].genome.len(), 14);
        }

        let sprite = data
            .world
            .tiles()
            .sprite_id("location_farm_accesories_01_50")
            .unwrap();
        game.build_animal_fixture(1, at, sprite, "ChickenHutch", 100, &[], Vec::new())
            .unwrap();
        let host = game.hutch_identity(at).unwrap();
        let wrong = mating_age(hen_id, age + 0.6);
        let right = mating_age(hen_id, wrong + 0.6);
        hen.place = Place::Hutch(at);
        hen.hutch_slot = Some(0);
        hen.yield_at = right;
        game.commit_animal(hen_id, hen, &[], Vec::new()).unwrap();
        let mut distant = sire.clone();
        distant.position[0] += 12.0;
        game.commit_animal(sire_id, distant, &[], Vec::new())
            .unwrap();
        game.world_age = wrong;
        game.tick_animals(800);
        assert!(game.animals.records[&hen_id].fertility.is_none());
        game.commit_animal(sire_id, sire.clone(), &[], Vec::new())
            .unwrap();
        eligible_pair(&mut game, hen_id, sire_id, at);
        game.world_age = right;
        game.tick_animals(1_400);
        if game.animals.records[&hen_id].nesting.is_some() {
            // A loaded layer must finish its nest visit before collection.
            game.world_age += 0.6;
            game.tick_animals(1_400 + 300);
        }
        let fertile = game.hutch_eggs(at).into_iter().flatten().next().unwrap();
        let genome = fertile.food().unwrap().fertilized.unwrap();
        let hen_data = serde_json::to_value(&game.animals.records[&hen_id]).unwrap();
        let paternal: Vec<Vec<u8>> =
            serde_json::from_value(hen_data["fertility"]["father_genome"].clone()).unwrap();
        assert_eq!(paternal, sire.genome);
        assert_eq!(
            (genome.mother_id, genome.time_to_hatch),
            (i32::from(hen_id), 504)
        );
        assert_eq!(
            (
                genome.animal_hatch.as_str(),
                genome.animal_hatch_breed.as_str()
            ),
            ("chick", "rhodeisland")
        );
        assert_eq!(genome.genome.len(), 13);
        let mut independent = false;
        for gene in &genome.genome {
            let mi = hen_rows[&gene.name]
                .alleles
                .iter()
                .position(|allele| possible_child(allele, &gene.alleles[0]))
                .unwrap();
            let fi = sire_rows[&gene.name]
                .alleles
                .iter()
                .position(|allele| possible_child(allele, &gene.alleles[1]))
                .unwrap();
            independent |= mi != fi;
        }
        assert!(independent);

        let turkey_at = (10_760, 9_423, 0);
        let turkey_sprite = data
            .world
            .tiles()
            .sprite_id("location_farm_accesories_01_66")
            .unwrap();
        game.build_animal_fixture(
            1,
            turkey_at,
            turkey_sprite,
            "TurkeyHutch",
            100,
            &[],
            Vec::new(),
        )
        .unwrap();
        let turkeyhen_id = by_kind(&game, "turkeyhen");
        let gobbler_id = by_kind(&game, "gobblers");
        let turkey_age = mating_age(turkeyhen_id, game.world_age + 0.6);
        let turkey_position = [turkey_at.0 as f32 + 0.5, turkey_at.1 as f32 + 0.5, 0.0];
        let mut turkeyhen = game.animals.records[&turkeyhen_id].clone();
        turkeyhen.position = turkey_position;
        turkeyhen.place = Place::Hutch(turkey_at);
        turkeyhen.hutch_slot = Some(0);
        turkeyhen.yield_at = turkey_age;
        game.commit_animal(turkeyhen_id, turkeyhen, &[], Vec::new())
            .unwrap();
        let mut gobbler = game.animals.records[&gobbler_id].clone();
        gobbler.position = turkey_position;
        game.commit_animal(gobbler_id, gobbler, &[], Vec::new())
            .unwrap();
        eligible_pair(&mut game, turkeyhen_id, gobbler_id, turkey_at);
        game.world_age = turkey_age;
        game.tick_animals(2_000);
        if game.animals.records[&turkeyhen_id].nesting.is_some() {
            // A loaded layer must finish its nest visit before collection.
            game.world_age += 0.6;
            game.tick_animals(2_000 + 300);
        }
        let turkey_egg = game
            .hutch_eggs(turkey_at)
            .into_iter()
            .flatten()
            .next()
            .unwrap();
        assert_eq!(
            Some(turkey_egg.registry_id()),
            game.inventory.catalog().lookup("Base.TurkeyEgg")
        );
        let turkey = turkey_egg.food().unwrap().fertilized.unwrap();
        assert_eq!(
            (turkey.mother_id, turkey.time_to_hatch),
            (i32::from(turkeyhen_id), 672)
        );
        assert_eq!(
            (
                turkey.animal_hatch.as_str(),
                turkey.animal_hatch_breed.as_str()
            ),
            ("turkeypoult", "meleagris")
        );
        assert_eq!(turkey.genome.len(), 14);
        assert!(turkey.genome.iter().any(|gene| gene.name == "eggclutch"));
        // A second daily yield uses the already-earned fertility. Restore
        // ordinary nutrition in the controlled clock jump fixture.
        let next_yield = right + 24.1;
        let mut laying = game.animals.records[&hen_id].clone();
        laying.hunger = 0.1;
        laying.thirst = 0.1;
        laying.updated = next_yield - 0.6;
        game.commit_animal(hen_id, laying, &[], Vec::new()).unwrap();
        game.world_age = next_yield;
        game.tick_animals(2_600);
        if game.animals.records[&hen_id].nesting.is_some() {
            // A loaded layer must finish its nest visit before collection.
            game.world_age += 0.6;
            game.tick_animals(2_600 + 300);
        }
        assert_eq!(game.hutch_eggs(at)[0].len(), 2);
        let fertile = game.hutch_eggs(at).into_iter().flatten().next().unwrap();
        let mut legacy = game.animals.records[&hen_id].clone();
        let expected = legacy.genome.clone();
        legacy.genome.clear();
        let mut ambiguous = legacy.clone();
        ambiguous.id = 149;
        ambiguous.spawn.clear();
        ambiguous.place = Place::Ground;
        let mut carried = legacy.clone();
        carried.id = 150;
        carried.spawn = game
            .animals
            .founder_spawns
            .iter()
            .find(|(key, kind)| kind.as_str() == "hen" && *key != &legacy.spawn)
            .unwrap()
            .0
            .clone();
        carried.place = Place::Item(99_152);
        let mut juvenile = carried.clone();
        juvenile.id = 151;
        juvenile.kind = "chick".into();
        juvenile.mother = Some(i32::from(hen_id));
        juvenile.place = Place::Ground;
        game.inventory
            .store_mut()
            .commit(&[
                legacy.write().unwrap(),
                ambiguous.write().unwrap(),
                carried.write().unwrap(),
                juvenile.write().unwrap(),
            ])
            .unwrap();
        game.save_world_age();
        drop(game);
        let (mut reopened, _) = open();
        assert_eq!(reopened.animals.records[&hen_id].genome, expected);
        assert_eq!(reopened.animals.records[&sire_id].genome, sire.genome);
        assert!([149, 150, 151]
            .into_iter()
            .all(|id| reopened.animals.records[&id].genome.is_empty()));
        assert_eq!(
            reopened
                .hutch_eggs(at)
                .into_iter()
                .flatten()
                .next()
                .unwrap(),
            fertile
        );
        let mut placed = reopened.animals.records[&150].clone();
        placed.place = Place::Ground;
        reopened
            .commit_animal(150, placed, &[], Vec::new())
            .unwrap();
        assert_eq!(reopened.animals.records[&150].genome.len(), 13);
        reopened
            .prepare_character(1, "ranchhand", 0, &[], &[], &[])
            .unwrap();
        reopened
            .positions
            .insert(1, (at.0 as f32 + 0.5, at.1 as f32 + 0.5, 0.0));
        reopened.collect_nest_egg(1, at, 0, host).unwrap();
        let stored = reopened
            .inventory
            .items_in(&nec_proto::inventory::ContainerId::PlayerInventory { player: 1 })
            .unwrap();
        assert_eq!(stored, [fertile.clone()]);
        let cursor = i16::from_be_bytes(
            reopened
                .inventory
                .store()
                .meta(STATE)
                .unwrap()
                .try_into()
                .unwrap(),
        );
        assert!(cursor >= sire_id);
        let floor_at = (10_764, 9_423, 0);
        let floor = nec_proto::inventory::ContainerId::Floor {
            x: floor_at.0,
            y: floor_at.1,
            z: 0,
            squares: Vec::new(),
        };
        reopened
            .inventory
            .apply(
                &[nec_game::inventory::Move {
                    source: nec_proto::inventory::ContainerId::PlayerInventory { player: 1 },
                    destination: floor,
                    item_id: fertile.id(),
                    offset: Some((0.5, 0.5, 0.0)),
                }],
                &[],
                true,
            )
            .unwrap();
        reopened.world_age += f64::from(genome.time_to_hatch);
        reopened.tick_floor_incubation();
        let child_id = reopened.animals.next;
        let child = &reopened.animals.records[&child_id];
        assert_eq!(
            (child.kind.as_str(), child.mother, child.at()),
            ("chick", Some(i32::from(hen_id)), floor_at)
        );
        let inherited: Vec<_> = genome.genome.iter().map(AnimalGene::encode).collect();
        assert_eq!(child.genome, inherited);
        assert_eq!((child.female, child.initial_age_days), (Some(true), 1));
        assert!(reopened.inventory.floor_items_at(floor_at).is_empty());
        let next_egg = reopened.hutch_eggs(at)[0][0]
            .food()
            .unwrap()
            .fertilized
            .unwrap();
        let nested_rows: Vec<_> = next_egg.genome.iter().map(AnimalGene::encode).collect();
        let hatch_age = reopened.world_age;
        reopened.tick_nest_incubation(hatch_age);
        let male_id = child_id + 1;
        let nested = &reopened.animals.records[&male_id];
        assert_eq!(
            (nested.kind.as_str(), nested.female, nested.initial_age_days),
            ("chick", Some(false), 1)
        );
        assert_eq!(nested.place, Place::Hutch(at));
        assert_eq!(nested.genome, nested_rows);
        assert_eq!(nested.mother, Some(i32::from(hen_id)));
        reopened.save_world_age();
        drop(reopened);
        let (mut restored, _) = open();
        assert_eq!(restored.animals.records[&child_id].genome, inherited);
        assert!(restored.inventory.floor_items_at(floor_at).is_empty());

        let due = |game: &Game, id| {
            let animal = &game.animals.records[&id];
            (1..200)
                .map(|day| animal.born + f64::from(day) * 24.0)
                .find(|&age| animal.due_maturity(&game.animals.species["chick"], age))
                .unwrap()
        };
        let mature_at = due(&restored, child_id).max(due(&restored, male_id));
        for id in [child_id, male_id] {
            let mut chick = restored.animals.records[&id].clone();
            chick.updated = mature_at - 0.6;
            restored.commit_animal(id, chick, &[], Vec::new()).unwrap();
        }
        restored.world_age = mature_at;
        restored.tick_animals(0);
        assert_eq!(restored.animals.records[&child_id].kind, "hen");
        // The active hutch processing advances its age without changing
        // the occupied slot or juvenile stage.
        let nested = &restored.animals.records[&male_id];
        assert_eq!(nested.kind, "chick");
        assert_eq!(nested.updated, mature_at);
        assert!(nested.due_maturity(&restored.animals.species["chick"], mature_at));
        let slot = i32::from(nested.hutch_slot.unwrap()).to_be_bytes();
        restored
            .prepare_character(1, "ranchhand", 0, &[], &[], &[])
            .unwrap();
        restored
            .positions
            .insert(1, (at.0 as f32 + 0.5, at.1 as f32 + 0.5, 0.0));
        let hutch = hutch_argument(&restored, at);
        let grab = restored
            .prepare_animal_action(
                1,
                &request(
                    "ISHutchGrabAnimal",
                    &[
                        ("character", 8, &[0, 1, 0]),
                        ("index", 0, &slot),
                        ("hutch", 7, &hutch),
                    ],
                ),
            )
            .unwrap();
        restored.finish_animal_action(1, grab).unwrap();
        let Place::Item(held) = restored.animals.records[&male_id].place else {
            panic!("hutch exit must carry the chick")
        };
        assert_eq!(restored.animals.records[&male_id].kind, "chick");
        let bag = nec_proto::inventory::ContainerId::PlayerInventory { player: 1 };
        let carried_record = restored.animals.records[&male_id].write().unwrap();
        let carried_item = restored
            .inventory
            .items_in(&bag)
            .unwrap()
            .into_iter()
            .find(|item| item.id() == held)
            .unwrap();
        restored.world_age += 1.0;
        restored.tick_animals(400);
        assert_eq!(
            restored.animals.records[&male_id].write().unwrap(),
            carried_record
        );
        assert_eq!(
            restored.inventory.items_in(&bag).unwrap(),
            [carried_item.clone()]
        );
        restored.save_world_age();
        drop(restored);
        let (mut restored, fail_placement) = open();
        restored
            .prepare_character(1, "ranchhand", 0, &[], &[], &[])
            .unwrap();
        assert_eq!(
            restored.animals.records[&male_id].write().unwrap(),
            carried_record
        );
        assert_eq!(
            restored.inventory.items_in(&bag).unwrap(),
            [carried_item.clone()]
        );
        restored
            .positions
            .insert(1, (floor_at.0 as f32 + 0.5, floor_at.1 as f32 + 0.5, 0.0));
        let floor_chunk = animal_chunk_at(floor_at.0, floor_at.1);
        restored.note_animal_chunk(1, floor_chunk.0, floor_chunk.1);
        let dropped = drop_onto_floor(&mut restored, 1, held, floor_at);
        assert_eq!(dropped, carried_item);
        fail_placement();
        assert!(!restored.place_dropped_animal(floor_at, &dropped));
        assert_eq!(
            restored.animals.records[&male_id].write().unwrap(),
            carried_record
        );
        assert_eq!(
            restored.inventory.floor_items_at(floor_at)[0].record,
            carried_item
        );
        restored.outbox.clear();
        let mut floor = restored
            .inventory
            .floor_items_in_chunk(floor_chunk.0, floor_chunk.1);
        restored.recover_dropped_animals(floor_chunk.0, floor_chunk.1, &mut floor);
        assert!(restored.inventory.floor_items_at(floor_at).is_empty());
        assert!(restored
            .outbox
            .iter()
            .any(|msg| msg.kind == PacketType::RemoveItemFromSquare
                && msg.target == Target::Player(1)));
        assert_eq!(restored.animals.records[&male_id].kind, "cockerel");
        assert_eq!(restored.animals.records[&male_id].genome, nested_rows);
        assert_eq!(restored.animals.records[&child_id].genome, inherited);

        // Set up an ordinary hutch and an isolated F1 mating neighborhood.
        // No synthetic adult, sire, fertility or egg is introduced.
        let f1_hutch = (10_764, 9_425, 0);
        restored
            .build_animal_fixture(1, f1_hutch, sprite, "ChickenHutch", 100, &[], Vec::new())
            .unwrap();
        restored
            .positions
            .insert(1, (floor_at.0 as f32 + 0.5, floor_at.1 as f32 + 0.5, 0.0));
        restored.hutch_change(1, f1_hutch, "door").unwrap();
        let pickup = restored
            .prepare_animal_action(
                1,
                &request("ISPickupAnimal", &[("animal", 17, &child_id.to_be_bytes())]),
            )
            .unwrap();
        restored.finish_animal_action(1, pickup).unwrap();
        let hutch = hutch_argument(&restored, f1_hutch);
        let house = restored
            .prepare_animal_action(1, &request("ISPutAnimalInHutch", &[("hutch", 7, &hutch)]))
            .unwrap();
        restored.finish_animal_action(1, house).unwrap();
        let age = mating_age(child_id, mature_at + 24.0);
        for id in [child_id, male_id] {
            let mut f1 = restored.animals.records[&id].clone();
            f1.hunger = 0.1;
            f1.thirst = 0.1;
            f1.updated = age - 0.6;
            restored.commit_animal(id, f1, &[], Vec::new()).unwrap();
        }
        eligible_pair(&mut restored, child_id, male_id, f1_hutch);
        restored.world_age = age;
        restored.tick_animals(800);
        if restored.animals.records[&child_id].nesting.is_some() {
            // A loaded layer must finish its nest visit before collection.
            restored.world_age += 0.6;
            restored.tick_animals(800 + 300);
        }
        let f2_egg = restored
            .hutch_eggs(f1_hutch)
            .into_iter()
            .flatten()
            .find(|item| item.food().unwrap().fertilized.is_some())
            .unwrap();
        let derived = f2_egg.food().unwrap().fertilized.unwrap();
        assert_eq!(derived.mother_id, i32::from(child_id));
        let adult_rows = rows(&inherited);
        let f1_sire_rows = rows(&nested_rows);
        let mut distinguishes_sire = false;
        for row in &derived.genome {
            assert!(adult_rows[&row.name].alleles.iter().any(|a| possible_child(a, &row.alleles[0])));
            assert!(f1_sire_rows[&row.name].alleles.iter().any(|a| possible_child(a, &row.alleles[1])));
            distinguishes_sire |= !sire_rows[&row.name].alleles.iter().any(|a| possible_child(a, &row.alleles[1]));
        }
        assert!(distinguishes_sire);
        let f1_host = restored.hutch_identity(f1_hutch).unwrap();
        restored.collect_nest_egg(1, f1_hutch, 0, f1_host).unwrap();
        drop_onto_floor(&mut restored, 1, f2_egg.id(), floor_at);
        restored.world_age += f64::from(derived.time_to_hatch);
        restored.tick_floor_incubation();
        let f2_id = restored.animals.next;
        let f2_rows: Vec<_> = derived.genome.iter().map(AnimalGene::encode).collect();
        assert_eq!(
            restored.animals.records[&f2_id].mother,
            Some(i32::from(child_id))
        );
        assert_eq!(restored.animals.records[&f2_id].genome, f2_rows);
        restored.save_world_age();
        drop(restored);
        let (final_game, _) = open();
        assert_eq!(final_game.animals.records[&child_id].kind, "hen");
        assert_eq!(final_game.animals.records[&child_id].genome, inherited);
        assert_eq!(final_game.animals.records[&male_id].kind, "cockerel");
        assert_eq!(final_game.animals.records[&male_id].genome, nested_rows);
        assert_eq!(final_game.animals.records[&f2_id].genome, f2_rows);
        assert!(final_game.inventory.floor_items_at(floor_at).is_empty());
        drop(final_game);
        std::fs::remove_file(path).unwrap();
    }
}
