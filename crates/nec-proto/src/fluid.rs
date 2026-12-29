//! FluidContainer.save for inventory item components.

use crate::{
    item::{Component, ItemRecord},
    write_utf,
    writer::{put_f32, put_i16},
    Reader,
};

pub(crate) const FLUID_COMPONENT: i16 = 2;
const INPUT_LOCKED: u16 = 32;

#[derive(Debug, Clone)]
pub struct FluidContainer {
    flags: u16,
    capacity: f32,
    fluids: Vec<Fluid>,
    settings: Vec<u8>,
}

#[derive(Debug, Clone)]
struct Fluid {
    /// Identity only: `[1, builtin id]` or `[2, utf name]`. The colour bit is not part of it.
    kind: Vec<u8>,
    amount: f32,
    /// Optional opaque colour saved by the FluidInstance (header bit 4), three compact bytes.
    color: Option<[u8; 3]>,
}

/// Stock packs each channel as `(byte)(channel * 255f - 128f)`: truncation toward zero.
pub fn pack_color_channel(channel: f32) -> u8 {
    ((channel * 255.0_f32 - 128.0_f32) as i32) as i8 as u8
}

impl FluidContainer {
    pub fn rain_collector(capacity: f32, amount: f32, tainted: bool, factor: f32) -> Option<Self> {
        let kind = if tainted { "TaintedWater" } else { "Water" };
        Some(Self::filled(capacity, "", kind, amount)?.with_collector_settings("Collector", factor))
    }

    /// Apply a simple world collector's settings while keeping its exact mixture.
    pub fn with_collector_settings(mut self, name: &str, factor: f32) -> Self {
        self.flags = (self.flags & 1) | 64 | 128;
        self.settings.clear();
        write_utf(&mut self.settings, name);
        self.with_default_rain_factor(factor)
    }

    /// The rain factor is the last field in the 42.23 FluidContainer block.
    pub fn with_default_rain_factor(mut self, factor: f32) -> Self {
        if self.flags & 512 == 0 && factor.is_finite() && factor > 0.0 {
            self.flags |= 512;
            put_f32(&mut self.settings, factor);
        }
        self
    }

    pub fn rain_factor(&self) -> f32 {
        if self.flags & 512 == 0 || self.settings.len() < 4 {
            return 0.0;
        }
        let bytes = &self.settings[self.settings.len() - 4..];
        let value = f32::from_be_bytes(bytes.try_into().unwrap());
        if value.is_finite() { value.max(0.0) } else { 0.0 }
    }

    pub fn water_catcher(capacity: f32, amount: f32, tainted: bool, rain: f32) -> Option<Self> {
        let kind = if tainted { "TaintedWater" } else { "Water" };
        let mut fluid = Self::filled(capacity, "", kind, amount)?;
        fluid.flags |= 8 | 512;
        fluid.settings.extend([
            1, // whitelist
            2,
            builtin_id("Water")?,
            builtin_id("TaintedWater")?,
            2, // FluidFilter.add(FluidType) records both the enum and its name.
        ]);
        write_utf(&mut fluid.settings, "Water");
        write_utf(&mut fluid.settings, "TaintedWater");
        fluid.settings.push(0); // fluid categories
        put_f32(&mut fluid.settings, rain);
        Some(fluid)
    }

    pub fn filled(capacity: f32, name: &str, fluid_type: &str, amount: f32) -> Option<Self> {
        if !capacity.is_finite() || capacity <= 0.0 || !amount.is_finite() {
            return None;
        }
        let mut kind = vec![1];
        if let Some(id) = builtin_id(fluid_type) {
            kind.push(id);
        } else {
            kind[0] = 2;
            write_utf(&mut kind, fluid_type);
        }
        let mut settings = Vec::new();
        if !name.is_empty() {
            write_utf(&mut settings, name);
        }
        Some(Self {
            // Stock initializes new scripted containers with canPlayerEmpty set.
            flags: 64 | u16::from(capacity != 1.0) | if name.is_empty() { 0 } else { 128 },
            capacity,
            fluids: if amount > 0.0 {
                vec![Fluid {
                    kind,
                    amount: amount.min(capacity),
                    color: None,
                }]
            } else {
                Vec::new()
            },
            settings,
        })
    }

    pub fn from_item(item: &ItemRecord) -> Option<Self> {
        let components = item.components()?;
        let component = components
            .iter()
            .find(|component| component.type_id == FLUID_COMPONENT)?;
        Self::decode(&component.body)
    }

    pub fn has_saved_component(item: &ItemRecord) -> bool {
        item.components().is_some_and(|components| {
            components.iter().any(|component| component.type_id == FLUID_COMPONENT)
        })
    }

    fn decode(payload: &[u8]) -> Option<Self> {
        let mut reader = Reader::new(payload);
        let flags = reader.i16().ok()? as u16;
        let capacity = if flags & 1 == 0 {
            1.0
        } else {
            reader.f32().ok()?
        };
        if !capacity.is_finite() || capacity <= 0.0 {
            return None;
        }
        let mut fluids = Vec::new();
        if flags & 2 != 0 {
            let count = if flags & 4 != 0 { 1 } else { reader.u8().ok()? };
            for _ in 0..count {
                let start = reader.consumed();
                let header = reader.u8().ok()?;
                match header & !4 {
                    1 => {
                        reader.u8().ok()?;
                    }
                    2 => {
                        reader.utf().ok()?;
                    }
                    _ => return None,
                }
                let mut kind = payload[start..reader.consumed()].to_vec();
                kind[0] = header & !4;
                let color = if header & 4 != 0 {
                    let rgb = reader.take(3).ok()?;
                    Some([rgb[0], rgb[1], rgb[2]])
                } else {
                    None
                };
                let amount = reader.f32().ok()?;
                if !amount.is_finite() || amount < 0.0 {
                    return None;
                }
                fluids.push(Fluid { kind, amount, color });
            }
        }
        Some(Self {
            flags: flags & !6,
            capacity,
            fluids,
            settings: reader.rest().to_vec(),
        })
    }

    /// Restore a saved fluid component, including its container settings.
    pub fn from_encoded(payload: &[u8]) -> Option<Self> {
        Self::decode(payload)
    }

    pub fn capacity(&self) -> f32 {
        self.capacity
    }

    /// Give a single scripted fluid its authored opaque colour (channel values in 0..1).
    pub fn with_script_color(mut self, rgb: [f32; 3]) -> Self {
        if let [fluid] = self.fluids.as_mut_slice() {
            fluid.color = Some(rgb.map(pack_color_channel));
        }
        self
    }

    /// The saved opaque colour of the only fluid, if it has one.
    pub fn color(&self) -> Option<[u8; 3]> {
        match self.fluids.as_slice() {
            [fluid] => fluid.color,
            _ => None,
        }
    }

    /// Stock `canPlayerEmpty` (header bit 64): clear while a script container is still sealed.
    pub fn can_player_empty(&self) -> bool {
        self.flags & 64 != 0
    }

    pub fn with_input_locked(mut self, locked: bool) -> Self {
        self.flags = (self.flags & !INPUT_LOCKED) | if locked { INPUT_LOCKED } else { 0 };
        self
    }

    /// Replace the contents during a fixture swap, keeping the destination's settings.
    pub fn with_contents_from(mut self, source: &Self) -> Option<Self> {
        if source.amount() > self.capacity {
            return None;
        }
        self.fluids.clone_from(&source.fluids);
        Some(self)
    }

    /// The same container with `canPlayerEmpty` set or cleared; contents and settings are untouched.
    pub fn with_can_player_empty(mut self, can_empty: bool) -> Self {
        if can_empty {
            self.flags |= 64;
        } else {
            self.flags &= !64;
        }
        self
    }

    pub fn add_pure(&mut self, name: &str, amount: f32) -> Option<()> {
        let kind = vec![1, builtin_id(name)?];
        if !amount.is_finite()
            || amount <= 0.0
            || self.amount() + amount > self.capacity + 0.0001
            || self.fluids.iter().any(|fluid| fluid.kind != kind)
        {
            return None;
        }
        if let Some(fluid) = self.fluids.first_mut() {
            fluid.amount = (fluid.amount + amount).min(self.capacity);
        } else {
            self.fluids.push(Fluid {
                kind,
                amount: amount.min(self.capacity),
                color: None,
            });
        }
        Some(())
    }

    pub fn amount(&self) -> f32 {
        self.fluids.iter().map(|f| f.amount).sum()
    }

    /// The cached amount exposed by stock FluidContainer.getAmount.
    pub fn reported_amount(&self) -> f32 {
        let amount = self.amount();
        if amount > 0.0 && self.capacity - amount < 0.001 {
            self.capacity
        } else {
            amount
        }
    }

    /// Remove up to the requested amount of one built-in fluid, leaving the rest of the mixture intact.
    pub fn remove_builtin(&mut self, name: &str, limit: f32) -> Option<f32> {
        if !limit.is_finite() || limit <= 0.0 {
            return None;
        }
        let kind = [1, builtin_id(name)?];
        let index = self.fluids.iter().position(|fluid| fluid.kind == kind)?;
        let amount = self.fluids[index].amount.min(limit);
        self.fluids[index].amount -= amount;
        if self.fluids[index].amount.abs() < 0.0001 {
            self.fluids.remove(index);
        }
        Some(amount)
    }

    /// A mixture's component names and amounts. Unknown IDs remain unresolved.
    pub fn ingredients(&self) -> impl Iterator<Item = (Option<&str>, f32)> + '_ {
        self.fluids.iter().map(|fluid| {
            let name = match fluid.kind.as_slice() {
                [1, id] => BUILTIN_FLUIDS
                    .iter()
                    .find(|(_, value)| value == id)
                    .map(|(name, _)| *name),
                [2, _, _, name @ ..] => std::str::from_utf8(name).ok(),
                _ => None,
            };
            (name, fluid.amount)
        })
    }

    pub fn water_source(&self) -> bool {
        self.amount() > 0.0 && self.fluids.iter().all(|fluid| is_water(&fluid.kind))
    }

    /// Add the water in an already measured sample without changing the source.
    pub fn add_water_sample(&mut self, sample: &Self) -> Option<()> {
        if !sample.water_source()
            || self.flags & (32 | 64) != 64
            || self.amount() + sample.amount() > self.capacity + 0.0001
            || !self.fluids.iter().all(|fluid| is_water(&fluid.kind))
        {
            return None;
        }
        for incoming in &sample.fluids {
            let mut settings = Reader::new(&self.settings);
            for flag in [8, 16] {
                if self.flags & flag != 0 && !water_filter_allows(&mut settings, incoming.kind[1])?
                {
                    return None;
                }
            }
        }
        for incoming in &sample.fluids {
            if let Some(existing) = self
                .fluids
                .iter_mut()
                .find(|fluid| fluid.kind == incoming.kind)
            {
                existing.amount += incoming.amount;
            } else {
                self.fluids.push(incoming.clone());
            }
        }
        Some(())
    }

    /// Sample a proportionate amount from a water source, as stock transfers it.
    pub fn sample_water(&self, amount: f32) -> Option<Self> {
        if !self.water_source() || !amount.is_finite() || amount <= 0.0 || amount > self.amount() {
            return None;
        }
        let mut sample = Self::filled(amount, "", "Water", 0.0)?;
        let fraction = amount / self.amount();
        sample.fluids.extend(self.fluids.iter().map(|fluid| Fluid {
            kind: fluid.kind.clone(),
            amount: fluid.amount * fraction,
            color: fluid.color,
        }));
        Some(sample)
    }

    /// Transfer a single pure fluid into an unrestricted compatible container.
    pub fn transfer_same_fluid(&mut self, target: &mut Self, amount: f32) -> Option<()> {
        if self.fluids.len() != 1
            || target.flags & (8 | 16 | INPUT_LOCKED | 64) != 64
            || !amount.is_finite()
            || amount <= 0.0
            || amount > self.amount()
            || target.amount() + amount > target.capacity + 0.0001
            || target
                .fluids
                .iter()
                .any(|fluid| fluid.kind != self.fluids[0].kind)
        {
            return None;
        }
        let incoming = self.fluids[0].clone();
        if let Some(existing) = target.fluids.first_mut() {
            existing.amount += amount;
        } else {
            target.fluids.push(Fluid {
                kind: incoming.kind,
                amount,
                color: incoming.color,
            });
        }
        self.consume(amount)
    }

    /// Transfer every ingredient proportionally into an unrestricted container.
    pub fn transfer_mixture(&mut self, target: &mut Self, amount: f32) -> Option<()> {
        self.transfer_mixture_with_categories(target, amount, |_, _| false)
    }

    /// Transfer into a filtered container, resolving category membership from game data.
    pub fn transfer_mixture_with_categories<F>(
        &mut self,
        target: &mut Self,
        amount: f32,
        mut category_matches: F,
    ) -> Option<()>
    where
        F: FnMut(Option<&str>, u8) -> bool,
    {
        let total = self.amount();
        if target.flags & (INPUT_LOCKED | 64) != 64
            || !amount.is_finite()
            || amount <= 0.0
            || amount > total
            || target.amount() + amount > target.capacity + 0.0001
            || target.fluids.len()
                + self
                    .fluids
                    .iter()
                    .filter(|incoming| {
                        !target
                            .fluids
                            .iter()
                            .any(|fluid| fluid.kind == incoming.kind)
                    })
                    .count()
                > 8
        {
            return None;
        }
        for incoming in &self.fluids {
            let mut reader = Reader::new(&target.settings);
            for flag in [8, 16] {
                if target.flags & flag != 0
                    && !fluid_filter_allows(&mut reader, &incoming.kind, &mut category_matches)?
                {
                    return None;
                }
            }
        }
        let fraction = amount / total;
        for incoming in &self.fluids {
            let portion = incoming.amount * fraction;
            if let Some(existing) = target
                .fluids
                .iter_mut()
                .find(|fluid| fluid.kind == incoming.kind)
            {
                existing.amount += portion;
            } else {
                target.fluids.push(Fluid {
                    kind: incoming.kind.clone(),
                    amount: portion,
                    color: incoming.color,
                });
            }
        }
        self.consume(amount)
    }

    pub fn rubbing_alcohol(&self) -> bool {
        self.amount() > 0.0 && self.fluids.iter().all(|f| f.kind == [1, 3])
    }

    pub fn consume(&mut self, amount: f32) -> Option<()> {
        let total = self.amount();
        if !amount.is_finite() || amount <= 0.0 || amount > total || total <= 0.0 {
            return None;
        }
        let remaining = 1.0 - amount / total;
        for fluid in &mut self.fluids {
            fluid.amount *= remaining;
        }
        self.fluids.retain(|fluid| fluid.amount >= 1e-4);
        Some(())
    }

    /// Reproduce stock `adjustAmount(float)`, including its per-ingredient cleanup.
    pub fn adjust_amount(&mut self, amount: f32) -> Option<()> {
        let total = self.reported_amount();
        if !amount.is_finite() || !total.is_finite() {
            return None;
        }
        if total > 0.0 {
            let ratio = amount.clamp(0.0, self.capacity) / total;
            for fluid in &mut self.fluids {
                fluid.amount *= ratio;
            }
            self.fluids.retain(|fluid| fluid.amount >= 1e-4);
        }
        Some(())
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let flags = self.flags
            | match self.fluids.len() {
                0 => 0,
                1 => 6,
                _ => 2,
            };
        put_i16(&mut out, flags as i16);
        if flags & 1 != 0 {
            put_f32(&mut out, self.capacity);
        }
        if self.fluids.len() > 1 {
            out.push(self.fluids.len() as u8);
        }
        for fluid in &self.fluids {
            let (first, rest) = fluid.kind.split_first().expect("a fluid kind has a header byte");
            out.push(first | if fluid.color.is_some() { 4 } else { 0 });
            out.extend(rest);
            if let Some(color) = fluid.color {
                out.extend(color);
            }
            put_f32(&mut out, fluid.amount);
        }
        out.extend(&self.settings);
        out
    }

    pub fn write_item(&self, item: &ItemRecord) -> Option<ItemRecord> {
        let mut components = item.components().unwrap_or_default();
        let next = Component {
            type_id: FLUID_COMPONENT,
            body: self.encode(),
        };
        if let Some(index) = components
            .iter()
            .position(|component| component.type_id == FLUID_COMPONENT)
        {
            components[index] = next;
        } else {
            components.push(next);
        }
        item.with_components(&components)
    }
}

fn is_water(kind: &[u8]) -> bool {
    matches!(kind, [1, 1 | 4 | 19])
}

fn water_filter_allows(reader: &mut Reader<'_>, id: u8) -> Option<bool> {
    fluid_filter_allows(reader, &[1, id], &mut |_, category| {
        matches!(category, 1 | 12) || (category == 3 && id == 4)
    })
}

fn fluid_filter_allows<F>(
    reader: &mut Reader<'_>,
    kind: &[u8],
    category_matches: &mut F,
) -> Option<bool>
where
    F: FnMut(Option<&str>, u8) -> bool,
{
    let whitelist = reader.bool().ok()?;
    let types = reader.u8().ok()? as usize;
    let ids = reader.take(types).ok()?;
    let type_match = matches!(kind, [1, id] if ids.contains(id));
    let custom = reader.u8().ok()?;
    let name = match kind {
        [1, id] => BUILTIN_FLUIDS
            .iter()
            .find(|(_, value)| value == id)
            .map(|(name, _)| *name),
        [2, _, _, bytes @ ..] => std::str::from_utf8(bytes).ok(),
        _ => None,
    };
    let mut custom_match = false;
    for _ in 0..custom {
        let value = reader.utf().ok()?;
        custom_match |= matches!(kind, [2, ..]) && name.is_some_and(|name| name == value);
    }
    let categories = reader.u8().ok()? as usize;
    let category_match = reader
        .take(categories)
        .ok()?
        .iter()
        .any(|&category| category_matches(name, category));
    let matches = (type_match || custom_match || (types == 0 && custom == 0))
        && (category_match || categories == 0);
    Some(whitelist == matches)
}

const BUILTIN_FLUIDS: &[(&str, u8)] = &[
    ("Water", 1),
    ("Petrol", 2),
    ("RubbingAlcohol", 3),
    ("TaintedWater", 4),
    ("Beer", 5),
    ("Whiskey", 6),
    ("SodaPop", 7),
    ("Coffee", 8),
    ("Tea", 9),
    ("Wine", 10),
    ("Bleach", 11),
    ("Blood", 12),
    ("Honey", 14),
    ("Mead", 15),
    ("Acid", 16),
    ("SpiffoJuice", 17),
    ("SecretFlavoring", 18),
    ("CarbonatedWater", 19),
    ("CowMilk", 20),
    ("SheepMilk", 21),
    ("CleaningLiquid", 22),
    ("AnimalBlood", 23),
    ("AnimalGrease", 24),
    ("Dye", 64),
    ("HairDye", 65),
    ("Paint", 66),
    ("PoisonWeak", 70),
    ("PoisonNormal", 71),
    ("PoisonStrong", 72),
    ("PoisonPotent", 73),
    ("AnimalMilk", 74),
];

fn builtin_id(name: &str) -> Option<u8> {
    BUILTIN_FLUIDS
        .iter()
        .find(|(value, _)| value.eq_ignore_ascii_case(name))
        .map(|(_, id)| *id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trough_water_filter_matches_the_stock_component() {
        // Dedicated 42.23.0, stock-4223-tfill frame 1330, SyncIsoObject.
        let expected = b"\x02OBH\0\0\x01\x01>\x80\0\0\x01\x02\x01\x04\x02\0\x05Water\0\x0cTaintedWater\0?\x0c\xcc\xcd";
        let fluid = FluidContainer::water_catcher(50., 0.25, false, 0.55).unwrap();
        assert_eq!(fluid.encode(), expected);
        assert_eq!(FluidContainer::from_encoded(expected).unwrap().encode(), expected);
    }

    #[test]
    fn dispenser_swap_preserves_contents_and_destination_settings() {
        let mut bottle = FluidContainer::filled(15.0, "BottleDispenser", "Water", 4.0).unwrap();
        FluidContainer::filled(1.0, "", "TaintedWater", 0.75).unwrap()
            .transfer_mixture(&mut bottle, 0.75).unwrap();
        let fixture = FluidContainer::filled(15.0, "Dispenser", "Water", 0.0).unwrap()
            .with_input_locked(true);
        let mut installed = fixture.with_contents_from(&bottle).unwrap();
        assert_eq!(installed.flags & INPUT_LOCKED, INPUT_LOCKED);
        assert_eq!(bottle.clone().transfer_mixture(&mut installed, 0.5), None);
        let saved = FluidContainer::from_encoded(&installed.encode()).unwrap();
        let detached = FluidContainer::filled(15.0, "BottleDispenser", "Water", 0.0).unwrap()
            .with_contents_from(&saved).unwrap();
        assert_eq!(detached.encode(), bottle.encode());
        let mut cup = FluidContainer::filled(1.0, "", "Water", 0.0).unwrap();
        assert_eq!(installed.transfer_mixture(&mut cup, 0.5), Some(()));
        assert_eq!(cup.amount(), 0.5);
    }

    #[test]
    fn channels_pack_with_truncation_toward_zero() {
        assert_eq!(pack_color_channel(0.65), 37);
        assert_eq!(pack_color_channel(0.8), 76);
        assert_eq!(pack_color_channel(0.0), 0x80);
        assert_eq!(pack_color_channel(1.0), 127);
        // -128 + 0.5 truncates to -127, not -128.
        assert_eq!(pack_color_channel(0.5 / 255.0), 0x81);
    }

    #[test]
    fn coloured_fluids_roundtrip_and_keep_their_type_identity() {
        let wine = FluidContainer::filled(1.0, "", "Wine", 1.0).unwrap().with_script_color([0.65, 0.8, 0.65]);
        let bytes = wine.encode();
        assert_eq!(&bytes[2..7], [5, 10, 37, 76, 37]);
        let read = FluidContainer::from_encoded(&bytes).unwrap();
        assert_eq!(read.encode(), bytes);
        assert_eq!(read.color(), Some([37, 76, 37]));
        assert_eq!(read.ingredients().collect::<Vec<_>>(), [(Some("Wine"), 1.0)]);
        // Same type, no colour: identical identity, so it transfers and merges into a coloured one.
        let mut plain = FluidContainer::filled(2.0, "", "Wine", 0.0).unwrap();
        let mut source = read.clone();
        source.transfer_same_fluid(&mut plain, 0.5).unwrap();
        assert_eq!(plain.color(), Some([37, 76, 37]), "a new entry keeps the opaque colour");
        let mut merged = FluidContainer::filled(2.0, "", "Wine", 0.25).unwrap();
        read.clone().transfer_mixture(&mut merged, 0.5).unwrap();
        assert_eq!(merged.ingredients().collect::<Vec<_>>(), [(Some("Wine"), 0.75)]);
        assert_eq!(merged.color(), None, "an existing entry keeps its own colour");
        // The sealed flag is the only difference an unseal makes.
        let sealed = wine.clone().with_can_player_empty(false);
        assert_eq!(sealed.encode()[1] ^ bytes[1], 64);
        assert_eq!(sealed.clone().with_can_player_empty(true).encode(), bytes);
    }
}
