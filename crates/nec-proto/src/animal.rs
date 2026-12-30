use crate::services::{put_f32, put_i16, put_i32, put_i64, put_utf};
use crate::table::{self, Table};
use crate::{DecodeError, Reader};

pub const MAX_ANIMAL_GENES: usize = 100;

/// Size inputs from the IsoAnimal body inside an AnimalInventoryItem.
pub struct SavedAnimalSize {
    pub kind: String,
    pub custom_name: String,
    pub durable_id: i32,
    pub size: f32,
    pub size_allele: Option<f32>,
    pub dwarf: bool,
    gene_count: i32,
    gene_count_at: usize,
    genes_end: usize,
    gene_ids: Vec<i32>,
}

impl SavedAnimalSize {
    pub(crate) fn read(body: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(body);
        reader.take(16 + 3 * 4 + 4 + crate::player::STAT_COUNT * 4)?;
        let kind = reader.utf()?;
        reader.utf()?; // breed
        let custom_name = reader.utf()?;
        crate::classes::LuaTable::read(&mut reader, 0)?;
        reader.take(4 + 1)?; // item id and sex
        let durable_id = reader.i32()?;
        let gene_count_at = body.len() - reader.remaining();
        let genes = reader.i32()?;
        if !(0..=MAX_ANIMAL_GENES as i32).contains(&genes) {
            return Err(DecodeError::BadItem("animal gene count"));
        }
        let mut size_allele = None;
        let mut dwarf = false;
        let mut gene_ids = Vec::with_capacity(genes as usize);
        for _ in 0..genes {
            let gene = AnimalGene::read(&mut reader)?;
            gene_ids.push(gene.id);
            let [first, second] = &gene.alleles;
            dwarf |= first.disorder == "dwarf" && second.disorder == "dwarf";
            if gene.name == "maxsize" {
                size_allele = Some(gene.expressed().value);
            }
        }
        let genes_end = body.len() - reader.remaining();
        if reader.bool()? {
            reader.take(2 * 4)?; // tether coordinates
        }
        reader.take(4 + 8 + 8)?; // age, hours survived, update time
        let size = reader.f32()?;
        if !size.is_finite()
            || size_allele.is_some_and(|allele| !allele.is_finite() || allele <= 0.0)
        {
            return Err(DecodeError::BadItem("invalid animal size"));
        }
        Ok(Self {
            kind,
            custom_name,
            durable_id,
            size,
            size_allele,
            dwarf,
            gene_count: genes,
            gene_count_at,
            genes_end,
            gene_ids,
        })
    }

    pub fn can_add_size_gene(&self) -> bool {
        self.size_allele.is_none() && self.gene_count < MAX_ANIMAL_GENES as i32
    }

    pub(crate) fn write_size_gene(
        &self,
        body: &[u8],
        mut gene: AnimalGene,
        out: &mut Vec<u8>,
    ) -> Option<()> {
        if !self.can_add_size_gene() || gene.name != "maxsize" {
            return None;
        }
        gene.id = gene.id.rem_euclid(1_000_000);
        while self.gene_ids.contains(&gene.id) {
            gene.id = (gene.id + 1) % 1_000_000;
        }
        out.extend_from_slice(body.get(..self.gene_count_at)?);
        put_i32(out, self.gene_count + 1);
        out.extend_from_slice(body.get(self.gene_count_at + 4..self.genes_end)?);
        gene.write(out);
        out.extend_from_slice(body.get(self.genes_end..)?);
        Some(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AnimalAllele {
    pub name: String,
    pub value: f32,
    pub ratio: f32,
    pub dominant: bool,
    pub used: bool,
    pub disorder: String,
}

impl AnimalAllele {
    fn read(reader: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let name = reader.utf()?;
        let value = reader.f32()?;
        let ratio = reader.f32()?;
        let flags = reader.u8()?;
        Ok(Self {
            name,
            value,
            ratio,
            dominant: flags & 1 != 0,
            used: flags & 2 != 0,
            disorder: reader.utf()?,
        })
    }

    fn write(&self, out: &mut Vec<u8>) {
        put_utf(out, &self.name);
        put_f32(out, self.value);
        put_f32(out, self.ratio);
        out.push(u8::from(self.dominant) | (u8::from(self.used) << 1));
        put_utf(out, &self.disorder);
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AnimalGene {
    pub id: i32,
    pub name: String,
    pub alleles: [AnimalAllele; 2],
}

impl AnimalGene {
    /// IsoAnimal.getUsedGene prefers allele one when marked. Legacy bytes
    /// contain no expression bit and therefore fall back to allele two.
    pub fn expressed(&self) -> &AnimalAllele {
        &self.alleles[usize::from(!self.alleles[0].used)]
    }

    pub fn set_expressed(&mut self, index: usize) {
        self.alleles[0].used = index == 0;
        self.alleles[1].used = index == 1;
    }

    pub fn read(reader: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            id: reader.i32()?,
            name: reader.utf()?,
            alleles: [AnimalAllele::read(reader)?, AnimalAllele::read(reader)?],
        })
    }

    pub fn write(&self, out: &mut Vec<u8>) {
        put_i32(out, self.id);
        put_utf(out, &self.name);
        self.alleles[0].write(out);
        self.alleles[1].write(out);
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.write(&mut out);
        out
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Location {
    Ground,
    Hutch(u8, u8),
    Trailer(i16),
    Carried,
    Hidden,
}

pub struct Animal<'a> {
    pub online_id: i16,
    /// NetworkPlayerAI sends the receiving player's acceptance, never another
    /// player's value. This is separate from the serialized animal body.
    pub acceptance: Option<u8>,
    pub durable_id: i32,
    pub kind: &'a str,
    pub breed: &'a str,
    pub name: &'a str,
    pub female: bool,
    pub wild: bool,
    pub position: [f32; 3],
    pub direction: u8,
    pub moving: bool,
    pub sitting: bool,
    pub eating: bool,
    pub age_days: i32,
    pub age_hours: f64,
    pub weight: f32,
    pub size: f32,
    pub hungry: f32,
    pub thirsty: f32,
    pub stress: f32,
    pub pet_timer: f32,
    pub health: f32,
    pub wool: Option<f32>,
    pub producing_milk: bool,
    pub milk: f32,
    pub milk_removed: i32,
    pub last_milk_millis: i64,
    pub max_milk: f32,
    pub show_milk_capacity: bool,
    pub eggs: Option<i32>,
    /// Elapsed days. Some(0) means the animal is newly pregnant.
    pub pregnant_days: Option<i32>,
    pub mother_id: Option<i32>,
    /// NetworkPlayerAI resolves this short against the live AnimalInstanceManager.
    pub mother_online_id: Option<i16>,
    /// The editor can start at zero, natural fertilization starts at one.
    pub fertilized_hours: Option<i32>,
    pub inactive_fertility_hours: i32,
    /// Only the update flags depend on the receiver. The saved body uses
    /// the actual state, including elapsed hours after deactivation.
    pub show_breeding: bool,
    pub sire_hours: Option<u8>,
    pub item_id: i32,
    pub world_millis: i64,
    pub location: Location,
    pub tied: Option<(i32, i32)>,
    pub migration: &'a str,
    pub genome: &'a [Vec<u8>],
}

impl Animal<'_> {
    pub fn network(&self, full: bool, out: &mut Vec<u8>) {
        self.network_action(full, false, out);
    }

    pub fn network_action(&self, full: bool, attacking: bool, out: &mut Vec<u8>) {
        self.network_with_idle(full, attacking, None, out);
    }

    /// NetworkPlayerAI transmits idleAction only while it is nonempty.
    /// A missing bit clears the last animation on the receiver.
    pub fn network_with_idle(&self, full: bool, attacking: bool, action: Option<&str>, out: &mut Vec<u8>) {
        let idle = action.or(if self.eating { Some("eat") } else if self.sitting { Some("sit") } else { None });
        let mut flags = if full { 5 } else { 1 };
        if idle.is_some() { flags |= 2; }
        if self.producing_milk {
            flags |= 32;
        }
        if self.show_milk_capacity && self.location != Location::Hidden {
            flags |= 1024;
        }
        if self.wool.is_some() {
            flags |= 64;
        }
        if self.acceptance.is_some() && self.location != Location::Hidden {
            flags |= 128;
        }
        if self.show_breeding && self.pregnant_days.is_some() {
            flags |= 16;
        }
        if self.show_breeding && self.fertilized_hours.is_some() {
            flags |= 2048;
        }
        if self.sire_hours.is_some() {
            flags |= 4096;
        }
        if !self.name.is_empty() {
            flags |= 256;
        }
        if self.mother_online_id.is_some() && self.location != Location::Hidden {
            flags |= 512;
        }
        put_i16(out, flags);
        out.push(if self.health <= 0.0 { 3 } else { u8::from(attacking) * 8 });
        out.push(match self.location {
            Location::Hutch(..) => 34,
            Location::Trailer(..) => 35,
            _ if self.moving => 36,
            _ => 0,
        });
        match self.location {
            Location::Ground => out.push(0),
            Location::Hutch(nest, index) => out.extend_from_slice(&[1, nest, index]),
            Location::Trailer(vehicle) => {
                out.push(2);
                put_i16(out, vehicle);
            }
            Location::Carried => out.push(3),
            Location::Hidden => out.push(4),
        }
        out.push(u8::from(self.moving)); // Prediction static/moving
        for value in self.position {
            put_f32(out, value);
        }
        let angle = f32::from(self.direction) * std::f32::consts::FRAC_PI_4;
        put_f32(out, angle);
        put_f32(out, angle);
        put_f32(out, if self.moving { 0.025 } else { 0.0 });
        out.push(0);
        if let Some(action) = idle {
            put_utf(out, action);
        }
        if full {
            put_utf(out, self.kind);
            put_utf(out, self.breed);
        }
        // AnimalPacket.parse takes the square only for idle and init.
        // A regular update derives it from prediction.
        if flags & 6 != 0 {
            put_i32(out, self.position[0].floor() as i32);
            put_i32(out, self.position[1].floor() as i32);
            out.push(self.position[2].floor() as i8 as u8);
        }
        if self.location == Location::Hidden {
            return;
        }
        if self.producing_milk {
            put_f32(out, self.milk);
            put_i64(out, self.last_milk_millis);
        }
        if let Some(wool) = self.wool {
            put_f32(out, wool);
        }
        if let Some(value) = self.acceptance {
            out.push(value);
        }
        if let Some(pregnant) = self.pregnant_days.filter(|_| self.show_breeding) {
            put_i32(out, pregnant);
        }
        if !self.name.is_empty() {
            put_utf(out, self.name);
        }
        if let Some(id) = self.mother_online_id {
            put_i16(out, id);
        }
        if self.show_milk_capacity {
            put_f32(out, self.max_milk);
        }
        if let Some(hours) = self.fertilized_hours.filter(|_| self.show_breeding) {
            put_i32(out, hours);
        }
        if let Some(hours) = self.sire_hours {
            out.push(hours);
        }
        put_i32(out, self.age_days);
        put_f32(out, self.weight);
        for value in [self.stress, self.thirsty, self.hungry] {
            out.push((value.clamp(0.0, 1.0) * 100.0) as u8);
        }
        // NetworkPlayerAI.set(AnimalPacket) truncates to a signed byte.
        // Dead trailer occupants can have negative health until unloaded.
        out.push((self.health * 100.0) as i32 as u8);
    }

    /// IsoAnimal.save at world version 251 with serialize=false and the gameplay
    /// state body used by both AnimalUpdate and AnimalInventoryItem.
    pub fn save(&self) -> Vec<u8> {
        self.save_with_hook(None)
    }

    fn save_with_hook(&self, hook: Option<((i32, i32, i32), &Table)>) -> Vec<u8> {
        let mut out = vec![0; 16]; // no serialized AnimalZone UUID
        for value in self.position {
            put_f32(&mut out, value);
        }
        put_i32(&mut out, i32::from(self.direction));
        let mut stats = [0.0; crate::player::STAT_COUNT];
        stats[crate::health::HUNGER] = self.hungry;
        stats[crate::health::THIRST] = self.thirsty;
        for value in stats {
            put_f32(&mut out, value);
        }
        for value in [self.kind, self.breed, self.name] {
            put_utf(&mut out, value);
        }
        if let Some((_, data)) = hook {
            table::write_save(data, &mut out);
        } else {
            put_i32(&mut out, 0);
        }
        put_i32(&mut out, self.item_id);
        out.push(self.female.into());
        put_i32(&mut out, self.durable_id);
        put_i32(&mut out, self.genome.len() as i32);
        for gene in self.genome {
            out.extend(gene);
        }
        out.push(self.tied.is_some().into());
        if let Some((x, y)) = self.tied {
            put_i32(&mut out, x);
            put_i32(&mut out, y);
        }
        put_i32(&mut out, self.age_days);
        out.extend_from_slice(&self.age_hours.to_be_bytes());
        put_i64(&mut out, self.world_millis);
        put_f32(&mut out, self.size);
        put_i32(&mut out, self.mother_id.unwrap_or(-1));
        out.push(0);
        out.push(self.pregnant_days.is_some().into());
        if let Some(pregnant) = self.pregnant_days {
            put_i32(&mut out, pregnant);
        }
        out.push(self.producing_milk.into());
        // IsoAnimal.save always includes residual milk even after production stops.
        put_f32(&mut out, self.milk);
        put_f32(&mut out, self.max_milk);
        put_i32(&mut out, self.milk_removed);
        out.push(0);
        if let Some(wool) = self.wool {
            put_f32(&mut out, wool);
        }
        put_i32(&mut out, self.fertilized_hours.unwrap_or(self.inactive_fertility_hours));
        out.push(self.fertilized_hours.is_some().into());
        if let Some(eggs) = self.eggs {
            put_i32(&mut out, eggs);
        }
        // IsoAnimal.save stores stressLevel in points, including Base.Animal.
        put_f32(&mut out, self.stress.clamp(0.0, 1.0) * 100.0);
        put_i32(&mut out, 0); // player acceptance rows
        put_f32(&mut out, self.weight);
        put_i64(&mut out, 0); // last pregnancy
        put_i64(&mut out, self.last_milk_millis);
        put_i32(&mut out, 0); // last insemination
        put_f32(&mut out, self.health);
        out.extend_from_slice(&f64::from(self.durable_id).to_be_bytes()); // virtualId
        put_utf(&mut out, self.migration);
        put_i32(&mut out, 0); // clutch
        out.push(u8::from(hook.is_some()));
        if let Some(((x, y, z), _)) = hook {
            for coordinate in [x, y, z] {
                put_i32(&mut out, coordinate);
            }
        }
        put_f32(&mut out, self.pet_timer);
        out.push(self.wild.into());
        put_i16(&mut out, self.online_id);
        out
    }

    pub fn baseline(&self, out: &mut Vec<u8>) {
        self.write_baseline(self.save(), out);
    }

    pub fn hook_baseline(&self, at: (i32, i32, i32), data: &Table, out: &mut Vec<u8>) {
        self.write_baseline(self.save_with_hook(Some((at, data))), out);
    }

    fn write_baseline(&self, saved: Vec<u8>, out: &mut Vec<u8>) {
        put_i16(out, self.online_id);
        put_i32(out, saved.len() as i32);
        self.network(true, out);
        out.extend_from_slice(&saved);
    }
}

pub fn animal_requests(bytes: &[u8]) -> Result<Vec<i16>, DecodeError> {
    let mut r = Reader::new(bytes);
    let array = |r: &mut Reader<'_>| -> Result<Vec<i16>, DecodeError> {
        let count = r.i32()?;
        if !(0..=8192).contains(&count) || count as usize > r.remaining() / 2 {
            return Err(DecodeError::BadItem("animal request count"));
        }
        (0..count).map(|_| r.i16()).collect()
    };
    array(&mut r)?; // client removals never own the registry
    let requests = array(&mut r)?;
    r.finish()?;
    Ok(requests)
}

pub fn ownership_deleted(ids: &[i16]) -> Vec<u8> {
    let mut out = vec![0; 4];
    put_i32(&mut out, ids.len() as i32);
    for &id in ids {
        put_i16(&mut out, id);
    }
    out
}

/// AnimalUpdate deletion lane, followed by empty baseline and delta lanes.
pub fn update_deleted(ids: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + ids.len() * 2);
    put_i32(&mut out, ids.len() as i32);
    for &id in ids {
        put_i16(&mut out, id);
    }
    put_i32(&mut out, 0);
    put_i32(&mut out, 0);
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrailerRemoval {
    GroundAtEntry,
    Unlink,
}

/// Stock AnimalCommand 58 trailer departure. A cached stock packet retains
/// its last item when reading the absent marker, so all Necrod commands use
/// the item-free lane. The committed inventory packet carries the real item.
pub fn trailer_removal(removal: TrailerRemoval, animal: i16, player: i16, vehicle: i16) -> Vec<u8> {
    let subtype = match removal {
        TrailerRemoval::GroundAtEntry => 3,
        TrailerRemoval::Unlink => 4,
    };
    itemless_command(subtype, 0, animal, player, vehicle)
}

/// AnimalCommandPacket.Type.AttachAnimalToPlayer uses bit 0 for release.
pub fn player_lead(animal: i16, player: i16, remove: bool) -> Vec<u8> {
    itemless_command(5, u8::from(remove), animal, player, 0)
}

/// AttachAnimalToTree carries the live NetObject on attach and null on release.
pub fn tree_lead(animal: i16, player: i16, tree: Option<crate::timed_action::ObjectRef>) -> Vec<u8> {
    let mut out = itemless_command(6, u8::from(tree.is_none()), animal, player, 0);
    if let Some(tree) = tree {
        let tail = out.split_off(9);
        out[8] = 1;
        put_i16(&mut out, tree.index);
        put_i32(&mut out, tree.x);
        put_i32(&mut out, tree.y);
        out.push(tree.z as u8);
        out.extend(tail);
    }
    out
}

fn itemless_command(subtype: u8, flags: u8, animal: i16, player: i16, vehicle: i16) -> Vec<u8> {
    let mut out = Vec::with_capacity(28);
    out.extend([subtype, flags]);
    put_i16(&mut out, animal);
    put_i16(&mut out, player);
    put_i16(&mut out, vehicle);
    out.push(0); // no NetObject
    put_i16(&mut out, -1);
    out.push(crate::lifecycle::DEAD_BODY_TYPE);
    out.extend([0; 12]); // unused coordinates
    put_i32(&mut out, -1); // no item body
    out
}

/// Update the fixed prefix of AnimalInventoryItem's IsoAnimal save without
/// replacing the inventory header, AnimalZone UUID, genes or condition.
pub fn with_carried_needs(
    held: &crate::item::ItemRecord,
    hunger: f32,
    thirst: f32,
) -> Option<crate::item::ItemRecord> {
    let stats = held.tail_offset()? + 16 + 12 + 4; // UUID, position, direction
    let mut bytes = held.as_bytes().to_vec();
    for (stat, value) in [(crate::health::HUNGER, hunger), (crate::health::THIRST, thirst)] {
        let start = stats + stat * 4;
        bytes.get_mut(start..start + 4)?.copy_from_slice(&value.to_be_bytes());
    }
    crate::item::ItemRecord::from_bytes(bytes).ok()
}

/// AnimalCommandPacket.Type.FeedAnimalFromHand includes the remaining item.
pub fn hand_feed(animal: i16, player: i16, item: &crate::item::ItemRecord) -> Vec<u8> {
    item_command(9, animal, player, (0, 0, 0), item)
}

/// Stock AnimalCommand pickup registers the serialized animal and its inventory item together.
pub fn trap_pickup(animal: i16, player: i16, item: &crate::item::ItemRecord) -> Vec<u8> {
    item_command(15, animal, player, (0, 0, 0), item)
}

pub fn trap_drop(animal: i16, player: i16, at: (i32, i32, i32), item: &crate::item::ItemRecord) -> Vec<u8> {
    item_command(12, animal, player, at, item)
}

fn item_command(kind: u8, animal: i16, player: i16, at: (i32, i32, i32), item: &crate::item::ItemRecord) -> Vec<u8> {
    let mut out = vec![kind, 0];
    put_i16(&mut out, animal);
    put_i16(&mut out, player);
    put_i16(&mut out, 0); // default unused vehicle field
    out.push(0); // no NetObject
    put_i16(&mut out, -1);
    out.push(crate::lifecycle::DEAD_BODY_TYPE);
    for coord in [at.0, at.1, at.2] { put_i32(&mut out, coord); }
    put_i32(&mut out, item.id());
    put_i32(&mut out, item.as_bytes().len() as i32);
    out.extend(item.as_bytes());
    out
}

pub fn death(position: [f32; 3], corpse: i16, animal: i16, killer: i16, index: i16) -> Vec<u8> {
    let mut out = Vec::new();
    for coordinate in position {
        put_f32(&mut out, coordinate);
    }
    put_i16(&mut out, corpse);
    out.push(crate::lifecycle::DEAD_BODY_TYPE);
    put_i16(&mut out, animal);
    out.push(3);
    put_i16(&mut out, killer);
    out.push(u8::from(killer >= 0));
    put_f32(&mut out, 0.0);
    out.push(1);
    put_f32(&mut out, -1.0);
    put_i16(&mut out, index);
    out
}

#[derive(Clone, Debug, Default)]
pub struct CorpseTextures {
    pub icon: String,
    pub rotten: String,
    pub skeleton: String,
}

pub fn corpse_appearance(
    view: &Animal<'_>,
    skin: &str,
    textures: &CorpseTextures,
    corpse: i16,
    container: i32,
    death_hours: f32,
    baseline: u8,
    mod_data: &Table,
) -> Vec<u8> {
    let mut head = vec![1, 11];
    for coord in [
        0.0,
        0.0,
        view.position[0],
        view.position[1],
        view.position[2],
    ] {
        put_f32(&mut head, coord);
    }
    put_i32(&mut head, i32::from(view.direction));
    head.push(u8::from(!mod_data.is_empty()));
    if !mod_data.is_empty() {
        table::write_save(mod_data, &mut head);
    }
    head.extend_from_slice(&[view.female.into(), 0, 1]); // female, zombie, animal
    put_utf(&mut head, view.kind);
    put_f32(&mut head, view.size);
    let genes = &view.genome[..view.genome.len().min(u8::MAX as usize)];
    head.push(genes.len() as u8);
    for gene in genes {
        head.extend(gene);
    }
    head.push(0); // explicit genetic disorder rows; the alleles also carry disorder identifiers
    put_utf(&mut head, view.name);
    put_utf(&mut head, "Base.CorpseAnimal");
    put_f32(&mut head, view.weight);
    put_utf(&mut head, if textures.icon.is_empty() { "Item_CorpseAnimal" } else { &textures.icon });
    for scale in [0.75, 0.75, 1.0] {
        put_f32(&mut head, scale);
    }
    put_i16(&mut head, corpse);
    head.extend_from_slice(&[crate::lifecycle::DEAD_BODY_TYPE, 1]);
    put_i32(&mut head, 0); // no human outfit
    head.extend_from_slice(&[0, 1]); // no descriptor, AnimalVisual
    put_utf(&mut head, skin);
    let stage = table::Value::get(mod_data, "animalRotStage")
        .and_then(table::Value::as_i32)
        .unwrap_or(i32::from(baseline))
        .clamp(0, 4) as u8;
    head.extend_from_slice(&[stage, 1]); // AnimalVisual, inventory present
    put_i32(&mut head, container);
    let mut appearance = Vec::new();
    put_i32(&mut appearance, head.len() as i32);
    appearance.extend(head);
    appearance.extend_from_slice(&[0, 0]); // worn / attached links
    put_f32(&mut appearance, death_hours);
    put_f32(&mut appearance, -1.0);
    appearance.extend_from_slice(&[1, 0]); // fell front, no skeleton
    put_f32(&mut appearance, 0.0);
    appearance.extend_from_slice(&[0, baseline]); // zombie and animal stages at death
    put_utf(&mut appearance, &textures.rotten);
    put_utf(&mut appearance, &textures.skeleton);
    appearance.extend_from_slice(&[0, 0, 0]);
    appearance
}
