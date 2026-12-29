//! Stock 42.22.2 NaturePlants and NatureBush species and flowering intervals.
use super::TownPlants;
use crate::erosion::{grass_fields, square_roll};
use nec_proto::map_object::{ObjectBody, PlantWall, SeasonalPlant};
use nec_world::{ChunkSquare, TileTable};

#[derive(Clone, Copy)]
pub(super) enum Source {
    Groundcover(u8),
    Plant(u8),
    Bush(u8),
    Foliage,
}

const PLANTS: [(&str, f32, f32); 24] = [
    ("Butterfly Weed", 0.05, 0.25),
    ("Butterfly Weed", 0.05, 0.25),
    ("Swamp Sunflower", 0.2, 0.45),
    ("Swamp Sunflower", 0.2, 0.45),
    ("Purple Coneflower", 0.1, 0.35),
    ("Purple Coneflower", 0.1, 0.35),
    ("Joe-Pye Weed", 0.8, 1.0),
    ("Blazing Star", 0.25, 0.65),
    ("Wild Bergamot", 0.45, 0.6),
    ("Wild Bergamot", 0.45, 0.6),
    ("White Beard-tongue", 0.2, 0.65),
    ("White Beard-tongue", 0.2, 0.65),
    ("Ironweed", 0.75, 0.85),
    ("White Baneberry", 0.4, 0.8),
    ("Wild Columbine", 0.85, 1.0),
    ("Wild Columbine", 0.85, 1.0),
    ("Jack-in-the-pulpit", 0.0, 0.0),
    ("Wild Ginger", 0.1, 0.9),
    ("Wild Ginger", 0.1, 0.9),
    ("Wild Geranium", 0.65, 0.9),
    ("Alumroot", 0.35, 0.75),
    ("Wild Blue Phlox", 0.15, 0.55),
    ("Polemonium Reptans", 0.4, 0.6),
    ("Foamflower", 0.45, 1.0),
];

const BUSHES: [(&str, f32, f32); 16] = [
    ("Spicebush", 0.0, 0.0),
    ("Ninebark", 0.65, 0.75),
    ("Ninebark", 0.65, 0.75),
    ("Blueberry", 0.4, 0.5),
    ("Blackberry", 0.4, 0.5),
    ("Piedmont azalea", 0.0, 0.15),
    ("Piedmont azalea", 0.0, 0.15),
    ("Arrowwood viburnum", 0.3, 0.8),
    ("Red chokeberry", 0.9, 1.0),
    ("Red chokeberry", 0.9, 1.0),
    ("Beautyberry", 0.7, 0.85),
    ("New jersey tea", 0.4, 0.8),
    ("New jersey tea", 0.4, 0.8),
    ("Wild hydrangea", 0.2, 0.35),
    ("Wild hydrangea", 0.2, 0.35),
    ("Shrubby St. John's wort", 0.35, 0.75),
];

// One-based indices from the native soil distribution.
const PLANT_SOIL: [&[u8]; 12] = [
    &[17, 17, 17, 17, 17, 17, 17, 17, 17, 1, 2, 8, 8],
    &[11, 12, 1, 2, 8, 1, 2, 8, 1, 2, 8, 1, 2, 8, 1, 2, 8],
    &[11, 12, 11, 12, 11, 12, 11, 12, 15, 16, 18, 19],
    &[22, 22, 22, 22, 22, 22, 22, 22, 22, 3, 4, 14],
    &[15, 16, 3, 4, 14, 3, 4, 14, 3, 4, 14, 3, 4, 14],
    &[11, 12, 15, 16, 15, 16, 15, 16, 15, 16, 21],
    &[13, 13, 13, 13, 13, 13, 13, 13, 13, 5, 6, 24],
    &[18, 19, 5, 6, 24, 5, 6, 24, 5, 6, 24, 5, 6, 24],
    &[18, 19, 18, 19, 18, 19, 18, 19, 20, 21],
    &[7, 7, 7, 7, 7, 7, 7, 7, 7, 9, 10, 23],
    &[19, 20, 9, 10, 23, 9, 10, 23, 9, 10, 23, 9, 10, 23],
    &[15, 16, 18, 19, 20, 19, 20, 19, 20],
];

const SOIL: [&[u8]; 12] = [
    &[11, 11, 12, 13],
    &[5, 5, 7, 8, 11, 11, 12, 13, 11, 11, 12, 13],
    &[5, 5, 7, 8, 5, 5, 7, 8, 11, 11, 12, 13],
    &[1, 1, 4, 5],
    &[5, 5, 7, 8, 1, 1, 4, 5, 1, 1, 4, 5],
    &[5, 5, 7, 8, 5, 5, 7, 8, 1, 1, 4, 5],
    &[9, 10, 14, 15],
    &[5, 5, 7, 8, 9, 10, 14, 15, 9, 10, 14, 15],
    &[5, 5, 7, 8, 5, 5, 7, 8, 9, 10, 14, 15],
    &[2, 3, 16, 16],
    &[5, 5, 7, 8, 2, 3, 16, 16, 2, 3, 16, 16],
    &[5, 5, 7, 8, 5, 5, 7, 8, 2, 3, 16, 16],
];

fn flowering(progress: f32, magic: f32, start: f32, end: f32) -> bool {
    let delay = magic * 0.5;
    let day = progress - delay;
    let span = 1.0 - delay;
    let half = span * (end - start) * 0.5;
    let first = span * start + half * magic;
    half > 0.0 && day >= first && day <= first + half
}

// None leaves an upper-wall continuation for native validation.
// Some(None) means validation ran and no category qualified.
fn wall_overlay(
    edges: [bool; 2],
    house: bool,
    value: u8,
    magic: f32,
    x: i32,
    y: i32,
    above: bool,
) -> Option<Option<PlantWall>> {
    let axis = match edges {
        [false, false] => None,
        [false, true] => Some(0),
        [true, false] => Some(1),
        [true, true] => Some(2),
    };
    if above && (value > 65 || (value < 35 && magic > 0.3)) {
        return None;
    }
    let overlay = if value >= 50 {
        axis.map(|axis| {
            PlantWall::Vine([
                axis * 2 + square_roll(x, y, 2) as u8,
                u8::from(value > 55) + u8::from(value > 60),
                100 - value,
            ])
        })
    } else if house {
        axis.map(|axis| PlantWall::Crack {
            variant: axis * 24 + square_roll(x, y, 24) as u8,
            start: value,
        })
    } else {
        None
    };
    Some(overlay)
}

impl TownPlants {
    /// A wall-mounted prop leaves more than two objects, excluding natural
    /// spawn candidates. Apply the server-cell edge mask before choosing
    /// WallVines or WallCracks. Preserve the existing trim and grime.
    pub fn boundary_wall(
        &self,
        tiles: &TileTable,
        sq: &ChunkSquare,
        (x, y): (i32, i32),
        soil: u8,
        neighbors: [bool; 2],
        above: bool,
    ) -> Option<ObjectBody> {
        if sq.stock_nature || sq.room.is_some() || sq.wall_vine.is_some() {
            return None;
        }
        let [floor, wall, props @ ..] = sq.sprites.as_slice() else {
            return None;
        };
        self.floors.get(floor)?;
        let edges = self.house_walls.get(wall)?;
        if props.is_empty() || !props.iter().all(|&id| tiles.is_wall_attachment(id)) {
            return None;
        }
        let available = [edges[0] && neighbors[0], edges[1] && neighbors[1]];
        let (noise, packed, value) = grass_fields(x, y);
        let magic = square_roll(x, y, 100) as f32 / 100.0;
        let overlay = wall_overlay(available, true, value, magic, x, y, above)?;
        Some(ObjectBody::ErosionWall {
            street: None,
            fields: [noise, soil, packed],
            overlay,
        })
    }

    /// Without an appended stock category, only the summer leaf sprite
    /// disambiguates the two species that share a bush trunk.
    fn imported_species(&self, sq: &ChunkSquare, index: usize) -> Option<(u8, Option<u8>)> {
        if !sq.stock_nature { return None; }
        if let Some(plant) = sq.stock_plant.as_ref().filter(|plant| plant.slot == index) {
            return Some((plant.species, plant.stage));
        }
        match *self.flowers.get(sq.sprites.get(index)?)? {
            Source::Plant(i @ (16..=23 | 32..=39 | 48..=55)) => {
                Some(((i / 16 - 1) * 8 + i % 8, None))
            }
            Source::Bush(trunk @ 0..=15) => {
                let (_, children) = sq.object_attachments.iter().find(|(slot, _)| *slot == index)?;
                let Source::Bush(leaf) = *self.flowers.get(children.first()?)? else { return None };
                let species = leaf.checked_sub(64 + (trunk / 8) * 32)?;
                (species < 16 && species % 8 == trunk % 8).then_some((species, Some(trunk / 8)))
            }
            _ => None,
        }
    }

    pub fn imported_name(&self, sq: &ChunkSquare, index: usize) -> Option<&'static str> {
        let (species, stage) = self.imported_species(sq, index)?;
        Some(if stage.is_some() { BUSHES[species as usize].0 } else { PLANTS[species as usize].0 })
    }

    /// Restore the saved active slot. Without a category record, infer
    /// only an isolated plant whose summer appearance identifies it.
    pub fn imported_category(
        &self, sq: &ChunkSquare, (x, y): (i32, i32), soil: u8, tick: i32,
    ) -> Option<ObjectBody> {
        if let Some(record) = &sq.stock_plant {
            let children = sq.object_attachments.iter().find(|(i, _)| *i == record.slot)
                .map(|(_, ids)| ids.clone()).unwrap_or_default();
            return Some(ObjectBody::Seasonal(SeasonalPlant {
                name: self.imported_name(sq, record.slot)?,
                children,
                fields: record.fields,
                species: record.species,
                bush_stage: record.stage,
                bush_maximum: record.maximum,
                spawn_time: record.spawn,
                bloom: record.bloom,
                // Dormant flowers use a stable summer sprite in the export.
                // Force the first native update to draw the empty base.
                season: if record.season == 0 && record.stage.is_none() { 255 } else { record.season },
                wall: None,
            }));
        }
        let [floor, sprite] = sq.sprites.as_slice() else { return None };
        self.floors.get(floor)?;
        let (species, bush_stage) = self.imported_species(sq, 1)?;
        let attached = sq.object_attachments.iter().find(|(slot, _)| *slot == 1)
            .map_or(&[][..], |(_, children)| children.as_slice());
        let flowers = &attached[usize::from(bush_stage.is_some())..];
        let bloom = match flowers {
            [] => false,
            [id] => match (self.flowers.get(sprite)?, self.flowers.get(id)?) {
                (Source::Bush(_), Source::Bush(i)) if *i == 80 + species + 32 * bush_stage? => true,
                (Source::Plant(i), Source::Plant(j)) if *j == *i + 8 => true,
                _ => return None,
            },
            _ => return None,
        };
        let (noise, magic, _) = grass_fields(x, y);
        Some(ObjectBody::Seasonal(SeasonalPlant {
            name: self.imported_name(sq, 1)?,
            children: attached.to_vec(),
            fields: [noise, soil, magic],
            species, bush_stage, bloom, season: 2, spawn_time: u16::from(tick == 0), bush_maximum: bush_stage, wall: None,
        }))
    }

    /// A floor and one wall can still select a nature category.
    /// Only write a wall-only record if no plant can ever spawn.
    pub fn wall_without_growth(x: i32, y: i32) -> bool {
        !tree_wins(grass_fields(x, y).2, square_roll(x, y, 101))
            && undergrowth(x, y, i32::MAX).is_none()
    }

    /// An empty natural square gets the first successful category, even if
    /// that category's spawn tick has not arrived yet.
    pub fn grown_undergrowth(
        &self, tiles: &TileTable, sq: &ChunkSquare, (x, y): (i32, i32), tick: i32,
    ) -> Option<i32> {
        let [floor] = sq.sprites.as_slice() else { return None };
        if !bare_floor(sq) || !self.floors.contains_key(floor)
        {
            return None;
        }
        let (sheet, tile) = undergrowth(x, y, tick)?;
        tiles.sprite_id(&format!("{sheet}_{tile}"))
    }

    /// Resolve placed summer flowers before the client initializes its calendar.
    /// Leave other seasons and stacked walls to the client's native category scan.
    pub fn placed_flower(
        &self,
        tiles: &TileTable,
        sq: &ChunkSquare,
        sprite: i32,
        (x, y): (i32, i32),
        soil: u8,
        (season, progress): (u8, f32),
        tick: i32,
        above: bool,
    ) -> Option<(i32, ObjectBody)> {
        let source = *self.flowers.get(&sprite)?;
        if sq.stock_nature || sq.room.is_some() || sq.wall_vine.is_some() || season != 2 {
            return None;
        }
        let [floor, between @ .., _] = sq.sprites.as_slice() else {
            return None;
        };
        self.floors.get(floor)?;
        let magic = square_roll(x, y, 100) as f32 / 100.0;
        if progress < magic / 2.0 {
            return None;
        }
        let (noise, packed, value) = grass_fields(x, y);
        // The plant can share the floor with furnishings, several fence
        // segments or a window. Only actual wall edges contribute overlays.
        let mut edges = [false; 2];
        let mut house = false;
        for id in between {
            let wall = self.house_walls.get(id);
            if let Some(side) = wall.or_else(|| self.fences.get(id)) {
                house |= wall.is_some();
                edges[0] |= side[0];
                edges[1] |= side[1];
            } else if value >= 50 {
                if let Some(nec_world::ObjectClass::Window(window)) = tiles.class_of(*id) {
                    edges[usize::from(!window.north)] = true;
                }
            }
        }
        let wall = if edges.contains(&true) {
            wall_overlay(edges, house, value, magic, x, y, above)?
        } else {
            None
        };
        let (species, bush_stage) = match source {
            Source::Groundcover(16 | 17) => (21, None),
            Source::Groundcover(_) => (square_roll(x, y, PLANTS.len() as u32) as u8, None),
            Source::Plant(i) => (
                i % 8
                    + if i < 32 {
                        0
                    } else if i < 48 {
                        8
                    } else {
                        16
                    },
                None,
            ),
            Source::Bush(i) => (i % 16, Some(1)),
            Source::Foliage => {
                let choices = SOIL.get(soil as usize)?;
                (
                    choices[square_roll(x, y, choices.len() as u32) as usize] - 1,
                    Some(value / 60),
                )
            }
        };
        let (name, start, end) = if bush_stage.is_some() {
            BUSHES[species as usize]
        } else {
            PLANTS[species as usize]
        };
        let bloom = flowering(progress, magic, start, end);
        let mut children = Vec::new();
        let base = if let Some(stage) = bush_stage {
            let bush = |tile| tiles.sprite_id(&format!("f_bushes_1_{tile}"));
            let leaves = 64 + species + stage * 32;
            children.push(bush(leaves)?);
            if bloom {
                children.push(bush(leaves + 16)?);
            }
            bush(species % 8 + 8 * stage)?
        } else {
            let plant = |tile| tiles.sprite_id(&format!("d_plants_1_{tile}"));
            let tile = 16 + species + (species / 8) * 8;
            if bloom {
                children.push(plant(tile + 8)?);
            }
            plant(tile)?
        };
        Some((
            base,
            ObjectBody::Seasonal(SeasonalPlant {
                name,
                children,
                fields: [noise, soil, packed],
                species,
                bush_stage,
                bloom,
                season,
                spawn_time: u16::from(tick == 0),
                bush_maximum: bush_stage,
                wall,
            }),
        ))
    }
}

pub(super) fn bare_floor(sq: &ChunkSquare) -> bool {
    // CellLoader folds floor overlays into attachments. Those missing
    // slots do not represent a removed plant or occupied ground.
    let overlays = sq.floor_overlays.as_ref().map_or(0, |(_, ids)| ids.len());
    sq.z == 0 && sq.room.is_none() && !sq.stock_nature
        && sq.sprites.len() == 1
        && (sq.forest_replacement || sq.removed_object_indices.len() <= overlays)
}

pub(super) fn tree_wins(v: u8, roll: u32) -> bool {
    if v < 50 { return false; }
    let t = f64::from(f32::from(v - 50) / 50.0);
    let f = (1.0 - (t * std::f64::consts::PI).cos()) as f32 / 2.0;
    roll < (90.0 * f) as u32
}

fn undergrowth(x: i32, y: i32, tick: i32) -> Option<(&'static str, u8)> {
    let v = grass_fields(x, y).2;
    let age = tick - (100 - i32::from(v));
    if age < 0 { return None; }
    let roll = square_roll(x, y, 101);
    let chance = |offset: u8, span: u8, start: f32, end: f32| {
        let t = f64::from(f32::from(v - offset) / f32::from(span));
        let f = (1.0 - (t * std::f64::consts::PI).cos()) as f32 / 2.0;
        (start * (1.0 - f) + end * f) as u32
    };
    if tree_wins(v, roll) { return None; }
    let bush = match v {
        45..=59 => chance(45, 15, 0.0, 20.0),
        60..=89 => chance(60, 30, 20.0, 0.0),
        _ => 0,
    };
    let species = |table: &[&[u8]; 12]| {
        let row = table[crate::erosion::soil(x.div_euclid(8), y.div_euclid(8)).2 as usize];
        row[square_roll(x, y, row.len() as u32) as usize] - 1
    };
    if roll < bush {
        let stage = u8::from(v >= 60 && age >= 30);
        return Some(("f_bushes_1", species(&SOIL) % 8 + 8 * stage));
    }
    let plant = match v {
        20..=49 => chance(20, 30, 0.0, 8.0),
        50..=79 => chance(50, 30, 8.0, 0.0),
        _ => 0,
    };
    (roll < plant).then(|| {
        let i = species(&PLANT_SOIL);
        ("d_plants_1", 16 + i + i / 8 * 8)
    })
}

#[test]
fn bare_plot_growth_matches_stock_and_respects_tree_priority() {
    assert_eq!(undergrowth(10741, 9406, 0), None);
    assert_eq!(undergrowth(10741, 9406, 162), Some(("f_bushes_1", 12)));
    assert_eq!(undergrowth(10740, 9403, 162), Some(("f_bushes_1", 6)));
    assert_eq!(undergrowth(10747, 9408, 162), Some(("d_plants_1", 38)));
    assert_eq!(undergrowth(10712, 9378, 162), None);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stock_summer_bloom_windows_vary_by_square() {
        for (x, y, (name, start, end), expected) in [
            (10723, 9378, PLANTS[6], false),
            (10744, 9417, PLANTS[5], true),
            (10720, 9396, BUSHES[7], true),
            (10722, 9396, BUSHES[15], true),
            (10774, 9391, BUSHES[9], false),
        ] {
            let magic = square_roll(x, y, 100) as f32 / 100.0;
            assert_eq!(
                flowering(86.0 / 142.0, magic, start, end),
                expected,
                "{name}"
            );
        }
        assert!(!flowering(0.0, 0.0, 0.0, 0.0));
    }
}
