use super::{ItemCatalog, ItemRecord, Rng};
use nec_proto::animal::{AnimalAllele, AnimalGene, SavedAnimalSize};

#[derive(Clone, Copy, Debug)]
pub struct CarriedAnimalDefinition {
    pub base_encumbrance: f32,
    pub min_size: f32,
    pub max_size: f32,
    pub juvenile: bool,
    pub size_gene_range: Option<(f32, f32)>,
}

impl CarriedAnimalDefinition {
    fn missing_size_gene(self, saved: &SavedAnimalSize) -> Option<AnimalGene> {
        let (min, max) = self.size_gene_range.filter(|_| saved.can_add_size_gene())?;
        let mut rng = Rng::new(u64::from(saved.durable_id as u32) ^ 0x3e1f_e769_8e80_686f);
        let id = rng.below(1_000_000) as i32;
        let selected = rng.below(2) as usize;
        let alleles = std::array::from_fn(|i| {
            let unit = (rng.next_u64() >> 40) as f32 * (1.0 / 16_777_216.0);
            AnimalAllele {
                used: i == selected,
                name: "maxsize".into(),
                value: min + (max - min) * unit,
                ratio: 0.0,
                dominant: true,
                disorder: String::new(),
            }
        });
        Some(AnimalGene {
            id,
            name: "maxsize".into(),
            alleles,
        })
    }

    fn encumbrance(self, saved: &SavedAnimalSize) -> Option<f32> {
        let (mut min, mut max) = (self.min_size, self.max_size);
        let allele = match (saved.size_allele, self.size_gene_range) {
            (None, Some(_)) => Some(self.missing_size_gene(saved)?.expressed().value),
            (allele, _) => allele,
        };
        if let Some(allele) = allele {
            if saved.dwarf {
                let divisor = if self.juvenile { 1.5 } else { 2.2 };
                min /= divisor;
                max /= divisor;
            }
            min *= allele;
            max *= allele;
        }
        if !min.is_finite() || !max.is_finite() || min > max {
            return None;
        }
        let weight = self.base_encumbrance * saved.size.clamp(min, max);
        weight.is_finite().then_some(weight.max(0.0))
    }
}

impl ItemCatalog {
    pub(super) fn animal_actual_weight(&self, item: &ItemRecord) -> Option<f32> {
        let saved = item.saved_animal_size()?;
        // initAnimalData installs the animal's custom name on its inventory item.
        if self
            .info(item.registry_id())
            .is_some_and(|info| info.full_type == saved.custom_name)
        {
            return Some(0.0);
        }
        self.carried_animal_definitions
            .get(&saved.kind)?
            .encumbrance(&saved)
    }

    pub(super) fn normalize_animal_size_gene(&self, item: &ItemRecord) -> Option<ItemRecord> {
        let saved = item.saved_animal_size()?;
        let definition = self.carried_animal_definitions.get(&saved.kind)?;
        // Stock fills absent genome rows from its local RNG at load. Supply
        // the size row for legacy carriers so the client uses the same bounds.
        item.with_animal_size_gene(definition.missing_size_gene(&saved)?)
    }
}
