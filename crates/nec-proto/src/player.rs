//! `IsoPlayer.save` — the character payload the server appends to
//! `CreatePlayer` (packet 5, `GameServer.server` branch).
//!
//! Field order and conditions come from `necrod/docs/codec-spec.csv`, codec
//! `IsoPlayer`, method `save` (**98** rows), plus the nested codecs it calls:
//! `SurvivorDesc` (16 rows), `HumanVisual` (26), `ItemContainer` (5, with
//! `CompressIdenticalItems`), `Stats` (a fixed run of floats), `BodyDamage`
//! (53), `Thermoregulator` (20), `XP` (15), `CharacterTraits` (2),
//! `PlayerCheats` (2), `Nutrition` (5), `Fitness` (14) and
//! `PlayerCraftHistory` (5).
//!
//! The per-codec blocks below are compared
//! byte for byte with the same blocks in the official server's `CreatePlayer`
//! reply (reference frame 1004), and the whole record
//! has the 98 rows in order.
//!
//! Three sizes are not in the spec and are taken from that reply, where they
//! line up exactly with the surrounding fields: `Stats` is
//! [`STAT_COUNT`] floats (`CharacterStat.ORDERED_STATS` has a fixed length, no
//! count is written), `BodyDamage` has [`BODY_PART_COUNT`] part records and
//! `Thermoregulator` has [`BODY_PART_COUNT`] nodes. No count is written for any
//! of them.
//!
//! Rows written under a condition such as `this.descriptor == null` and its
//! `(else branch)` partner are a single if/else: exactly one side is emitted,
//! and the `else` side carries both the flag and the optional body.

use crate::writer::{put_f32, put_f64, put_i16, put_i32, put_i64};
use crate::{health::Condition, write_utf};

/// World version the payload is encoded for (`IsoWorld.getWorldVersion`).
pub use crate::WORLD_VERSION;

/// `IsoObject.factoryGetClassID("Player")` — `docs/game-data.md`, class id table.
const PLAYER_CLASS_ID: u8 = 1;

/// `IsoDirections.S` — `docs/enums.md`, `zombie.iso.IsoDirections`.
const DIRECTION_SOUTH: i32 = 4;

/// `ItemContainer.capacity` of a character's main inventory in the capture.
const INVENTORY_CAPACITY: i32 = 50;

/// Number of floats `Stats.save` writes: `CharacterStat.ORDERED_STATS.length`.
pub const STAT_COUNT: usize = 24;

/// Body parts per `BodyDamage.save` / `Thermoregulator.save`
/// (`getBodyParts().size()`, `nodes.length`).
pub const BODY_PART_COUNT: usize = 17;

/// A fresh character's 24 stats, in `ORDERED_STATS` order. The order and names
/// are not documented; these are the values the official server sent for a new
/// character (three at `1.0`, one at `37.0`, the rest `0.0`).
pub(crate) const FRESH_STATS: [f32; STAT_COUNT] = [
    0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 37.0,
    0.0, 0.0, 0.0, 0.0, 0.0,
];

/// `HumanVisual.save` blood/dirt/hole arrays have this many entries
/// (`BloodBodyPartType.MAX`): the capture shows `0x12` for each.
const VISUAL_BODY_PARTS: usize = 18;

/// Everything the server needs in order to emit a default `IsoPlayer.save`.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerCharacter {
    pub position: (f32, f32, f32),
    pub display_name: String,
    /// Validated player display preferences in IsoMovingObject's Lua table.
    pub preferences: crate::table::Table,
    /// Raw `SurvivorDesc.save` bytes. Echoed back from the client's own
    /// `CreatePlayer` when available, otherwise [`default_survivor_desc`].
    pub descriptor: Vec<u8>,
    /// `HumanVisual.save` bytes. Defaults to [`default_human_visual`]; the
    /// client's own choice of hair and skin is not read out of its
    /// `CreatePlayer` yet.
    pub visual: Vec<u8>,
    /// `ItemContainer.save` of the main inventory, when the player has one saved.
    /// `None` is the empty container the capture shows for a new character.
    pub inventory: Option<Vec<u8>>,
    /// The worn list (rows 68-70): body location and the index of the item in the
    /// inventory **as saved** (`item::saved_order`). An index with no item is dropped
    /// silently by the client, so every entry must name an item of `inventory`.
    pub worn: Vec<(String, i16)>,
    hand_indices: (i16, i16),
    known_recipes: Vec<String>,
    pub craft_history: std::collections::BTreeMap<String, (i32, f64)>,
    read_book_ids: Vec<i16>,
    /// IsoGameCharacter stores the night each title was read, independent of skill pages.
    pub read_literature: std::collections::BTreeMap<String, i32>,
    pub condition: Condition,
    pub on_fire: bool,
    pub self_cheats: crate::join::PlayerCheats,
    pub extra_info_flags: crate::join::PlayerCheats,
}

impl PlayerCharacter {
    pub fn new(position: (f32, f32, f32), display_name: &str, descriptor: Vec<u8>) -> Self {
        Self {
            position,
            display_name: display_name.to_owned(),
            preferences: Vec::new(),
            descriptor,
            visual: default_human_visual(),
            inventory: None,
            worn: Vec::new(),
            hand_indices: (-1, -1),
            known_recipes: Vec::new(),
            craft_history: Default::default(),
            read_book_ids: Vec::new(),
            read_literature: Default::default(),
            condition: Condition::default(),
            on_fire: false,
            self_cheats: Default::default(),
            extra_info_flags: Default::default(),
        }
    }

    /// Wear these (location, inventory index) pairs.
    pub fn with_worn(mut self, worn: Vec<(String, i16)>) -> Self {
        self.worn = worn;
        self
    }

    /// Resolve held item IDs against the stock save order of the container.
    pub fn with_hands(
        mut self,
        container: &crate::item::ItemContainerData,
        (primary, secondary): (i32, i32),
    ) -> Self {
        let items = crate::item::saved_order(&container.items);
        let index = |id| {
            items
                .iter()
                .position(|item| item.id() == id)
                .and_then(|i| i16::try_from(i).ok())
                .unwrap_or(-1)
        };
        self.hand_indices = (index(primary), index(secondary));
        self
    }

    /// Use the player's saved visual.
    pub fn with_visual(mut self, visual: Vec<u8>) -> Self {
        self.visual = visual;
        self
    }

    /// Start with these items instead of an empty inventory.
    pub fn with_inventory(mut self, container: &crate::item::ItemContainerData) -> Self {
        self.inventory = Some(container.encode());
        self
    }

    pub fn with_recipe_book(mut self, recipe: &str, registry_id: i16) -> Self {
        self.add_recipe_knowledge(std::iter::once(recipe.to_owned()), std::iter::once(registry_id));
        self
    }

    pub fn add_recipe_knowledge(
        &mut self,
        recipes: impl IntoIterator<Item = String>,
        books: impl IntoIterator<Item = i16>,
    ) {
        for recipe in recipes {
            if !self.known_recipes.contains(&recipe) {
                self.known_recipes.push(recipe);
            }
        }
        for book in books {
            if !self.read_book_ids.contains(&book) {
                self.read_book_ids.push(book);
            }
        }
    }

    /// `IsoPlayer.save` in `codec-spec.csv` row order (rows 1-98).
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(4_200);

        // 1  this.Serialize() ? 1 : 0
        out.push(1);
        // 2  IsoObject.factoryGetClassID(this.getObjectName()) — "Player"
        out.push(PLAYER_CLASS_ID);
        // 3-4  offsetX / offsetY
        put_f32(&mut out, 0.0);
        put_f32(&mut out, 0.0);
        // 5-7  getX / getY / getZ
        put_f32(&mut out, self.position.0);
        put_f32(&mut out, self.position.1);
        put_f32(&mut out, self.position.2);
        // 8  getForwardIsoDirection().ordinal()
        put_i32(&mut out, DIRECTION_SOUTH);
        // 9/10  IsoMovingObject.save writes the table only when nonempty.
        out.push(u8::from(!self.preferences.is_empty()));
        if !self.preferences.is_empty() {
            crate::table::write_save(&self.preferences, &mut out);
        }
        // 11/12/13  if (descriptor == null) 0 else { 1; descriptor.save(output) }
        out.push(1);
        out.extend_from_slice(&self.descriptor);
        // 14  this.getVisual() — HumanVisual.save
        out.extend_from_slice(&self.visual);
        // 15  this.inventory — ItemContainer.save
        match &self.inventory {
            Some(saved) => out.extend_from_slice(saved),
            None => encode_item_container(&mut out),
        }
        // 16  asleep
        out.push(u8::from(self.condition.asleep));
        // 17  forceWakeUpTime (-1.0 on a fresh character in the capture)
        put_f32(&mut out, -1.0);
        // 18  this.stats — Stats.save
        self.condition.write_stats(&mut out);
        // 19  this.getBodyDamage() — BodyDamage.save
        self.condition.body.write_save(&mut out);
        // 20  this.xp — XP.save
        self.condition.write_xp(&mut out);
        // 21-24  !isZombie(): primary / secondary hand item index, -1 when empty
        put_i32(&mut out, i32::from(self.hand_indices.0));
        put_i32(&mut out, i32::from(self.hand_indices.1));
        // 25  onFire
        out.push(u8::from(self.on_fire));
        // 26-33  depressEffect, depressFirstTakeTime, betaEffect, betaDelta,
        //        painEffect, painDelta, sleepingTabletEffect, sleepingTabletDelta
        let [sleep, beta, depress, pain] = self.condition.medication;
        for value in [
            depress[0],
            self.condition.antidepressant_delay,
            beta[0],
            beta[1],
            pain[0],
            pain[1],
            sleep[0],
            sleep[1],
        ] {
            put_f32(&mut out, value);
        }
        // 34 (35,36 repeated)  readBooks
        self.condition.write_books(&mut out);
        // 37  reduceInfectionPower
        put_f32(&mut out, self.condition.reduce_infection_power);
        // 38 (39 repeated)  knownRecipes
        put_i32(&mut out, self.known_recipes.len() as i32);
        for recipe in &self.known_recipes {
            write_utf(&mut out, recipe);
        }
        // 40  lastHourSleeped
        put_i32(&mut out, 0);
        // 41-43  timeSinceLastSmoke / beardGrowTiming / hairGrowTiming
        put_f32(&mut out, self.condition.smoke_timer);
        put_f32(&mut out, -1.0);
        put_f32(&mut out, -1.0);
        // 44-58  isUnlimitedCarry, isBuildCheat, isHealthCheat, isMechanicsCheat,
        //        isMovablesCheat, isFarmingCheat, isFishingCheat,
        //        isCanUseBrushTool, isFastMoveCheat, isTimedActionInstantCheat,
        //        isUnlimitedEndurance, isUnlimitedAmmo, isKnowAllRecipes,
        //        isSneaking, isDeathDragDown. Stock writes these legacy
        //        fields alongside the full CheatType set in row 65.
        out.extend([5, 6, 9, 10, 12, 7, 8, 14, 11, 13, 2, 3, 4]
            .map(|ordinal| u8::from(self.self_cheats.0[ordinal])));
        out.extend_from_slice(&[0, 0]);
        // 59 (60,61 repeated)  readLiterature
        put_i32(&mut out, self.read_literature.len() as i32);
        for (title, day) in &self.read_literature {
            write_utf(&mut out, title);
            put_i32(&mut out, *day);
        }
        // 62 (63 repeated)  readPrintMedia — none
        put_i32(&mut out, 0);
        // 64  lastAnimalPet
        put_i64(&mut out, 0);
        // 65  this.getCheats() — PlayerCheats.save: i32 count, then count x i8
        self.self_cheats.write(&mut out);
        // 66  getHoursSurvived
        put_f64(&mut out, self.condition.hours_survived);
        // 67  getZombieKills
        put_i32(&mut out, self.condition.zombie_kills);
        // 68 (69,70 repeated)  wornItems: i8 count, then utf16 location + i16 index
        out.push(self.worn.len() as u8);
        for (location, index) in &self.worn {
            write_utf(&mut out, location);
            put_i16(&mut out, *index);
        }
        // 71/72  savedInventoryItems index of primary/secondary hand item.
        put_i16(&mut out, self.hand_indices.0);
        put_i16(&mut out, self.hand_indices.1);
        // 73  getSurvivorKills
        put_i32(&mut out, 0);
        // 74  this.nutrition — Nutrition.save
        self.condition.write_nutrition(&mut out);
        // 75  isAllChatMuted
        out.push(0);
        // 76  tagPrefix
        write_utf(&mut out, "");
        // 77-79  getTagColor() r/g/b
        put_f32(&mut out, 1.0);
        put_f32(&mut out, 1.0);
        put_f32(&mut out, 1.0);
        // 80  displayName
        write_utf(&mut out, &self.display_name);
        // 81  showTag (1 in the capture)
        out.push(1);
        // 82  factionPvp
        out.push(0);
        // 83  getAutoDrink (1 in the capture)
        out.push(1);
        // World 253 replaces the packed byte with PlayerCheats.save.
        self.extra_info_flags.write(&mut out);
        // 85-90  if (vehicle != null) { 1; x; y; seat; running } else 0
        out.push(0);
        // 91 (92,93 repeated)  mechanicsItem — none
        put_i32(&mut out, 0);
        // 94  this.fitness — Fitness.save
        encode_fitness(&mut out);
        // 95 (96 repeated)  alreadyReadBook
        put_i16(&mut out, self.read_book_ids.len() as i16);
        for registry_id in &self.read_book_ids {
            put_i16(&mut out, *registry_id);
        }
        // IsoGameCharacter.saveKnownMediaLines writes a short count before voice type.
        put_i16(&mut out, 0);
        // 97  getVoiceType
        out.push(0);
        // 98  this.craftHistory — PlayerCraftHistory.save
        put_i32(&mut out, self.craft_history.len() as i32);
        for (name, (count, time)) in &self.craft_history {
            put_i32(&mut out, name.encode_utf16().count() as i32);
            for unit in name.encode_utf16() {
                out.extend(unit.to_be_bytes());
            }
            put_i32(&mut out, *count);
            out.extend(time.to_be_bytes());
        }

        out
    }
}

/// `ItemContainer.save` (5 rows); row 3 is `CompressIdenticalItems.save`.
fn encode_item_container(out: &mut Vec<u8>) {
    // 1  type
    write_utf(out, "none");
    // 2  explored
    out.push(0);
    // 3  CompressIdenticalItems.save — the leading i16 placeholder is rewritten
    //    with the final item count, so an empty container is exactly `0i16`.
    put_i16(out, 0);
    // 4  isHasBeenLooted
    out.push(0);
    // 5  capacity
    put_i32(out, INVENTORY_CAPACITY);
}

/// `Fitness.save` (14 rows): five maps/lists, each an `i32` size then entries.
fn encode_fitness(out: &mut Vec<u8>) {
    for _ in 0..5 {
        put_i32(out, 0);
    }
}

/// `HumanVisual.save` (26 rows) in the one shape the capture shows.
///
/// `flags1` and `flags2` say which of the optional colour and string rows are
/// present, but the spec gives only the rows, not the bit assignments, so the
/// observed combination is kept as a unit: `flags1 = 0x2c` with the hair colour
/// (rows 2-4), skin colour (rows 8-10) and hair model (row 16) written, and
/// `flags2 = 0x06` with both natural colours (rows 27-32) written. The values
/// are the capture's (auburn hair, white skin, `PonyTailBraids`).
pub fn default_human_visual() -> Vec<u8> {
    let mut out = Vec::with_capacity(93);
    // 1  flags1
    out.push(0x2c);
    // 2-4  hairColor r, g, b
    out.extend_from_slice(&[149, 64, 64]);
    // 8-10  skinColor r, g, b
    out.extend_from_slice(&[255, 255, 255]);
    // 11-13  bodyHair, skinTexture, zombieRotStage
    out.extend_from_slice(&[0xff, 2, 0xff]);
    // 16  hairModel
    write_utf(&mut out, "PonyTailBraids");
    // 17-22  blood, dirt, holes: length byte then that many bytes, all clean
    for _ in 0..3 {
        out.push(VISUAL_BODY_PARTS as u8);
        out.extend_from_slice(&[0u8; VISUAL_BODY_PARTS]);
    }
    // 23  bodyVisuals.size() (24 repeated)
    out.push(0);
    // 25  getNonAttachedHair
    write_utf(&mut out, "");
    // 26  flags2
    out.push(0x06);
    // 27-32  naturalHairColor, naturalBeardColor
    out.extend_from_slice(&[149, 64, 64, 149, 64, 64]);
    out
}

/// `SurvivorDesc.save` (16 rows) for a fresh character.
///
/// Used only when the client's own descriptor is unavailable; the normal path
/// echoes the bytes the client sent in its `CreatePlayer`.
pub fn default_survivor_desc(forename: &str, surname: &str) -> Vec<u8> {
    let mut out = Vec::new();
    // 1  id
    put_i32(&mut out, 0);
    // 2-3  forename / surname
    write_utf(&mut out, forename);
    write_utf(&mut out, surname);
    // 4  torso
    write_utf(&mut out, "");
    // 5  characterGender == FEMALE ? 1 : 0
    put_i32(&mut out, 0);
    // 6  profession resource location
    write_utf(&mut out, "unemployed");
    // 7-10  if (!extra.isEmpty()) { 1; size; entries } else 0
    put_i32(&mut out, 0);
    // 11 (12,13 repeated)  getXPBoostMap — none
    put_i32(&mut out, 0);
    // 14-16  voicePrefix / voicePitch / voiceType
    write_utf(&mut out, "");
    put_f32(&mut out, 1.0);
    put_i32(&mut out, 0);
    out
}

/// Length in bytes of the `SurvivorDesc.save` record at the front of `bytes`.
///
/// Lets the server lift the client's own descriptor out of its `CreatePlayer`
/// (packet 5, `GameClient.client` branch rows 3) and echo it back verbatim,
/// instead of inventing content ids the client may not resolve.
pub fn survivor_desc_length(bytes: &[u8]) -> Option<usize> {
    let (_, mut cursor) = survivor_desc_boost_range(bytes)?;
    skip_utf(bytes, &mut cursor)?; // 14 voicePrefix
    skip(bytes, &mut cursor, 4)?; // 15 voicePitch
    skip(bytes, &mut cursor, 4)?; // 16 voiceType
    Some(cursor)
}

fn survivor_desc_boost_range(bytes: &[u8]) -> Option<(usize, usize)> {
    let mut cursor = 0usize;
    skip(bytes, &mut cursor, 4)?; // 1  id
    skip_utf(bytes, &mut cursor)?; // 2  forename
    skip_utf(bytes, &mut cursor)?; // 3  surname
    skip_utf(bytes, &mut cursor)?; // 4  torso
    skip(bytes, &mut cursor, 4)?; // 5  characterGender
    skip_utf(bytes, &mut cursor)?; // 6  profession
                                   // 7-10  extra: the flag is 1 only when a size and that many strings follow.
    let has_extra = read_i32(bytes, &mut cursor)?;
    if has_extra == 1 {
        let count = read_i32(bytes, &mut cursor)?;
        for _ in 0..count.max(0) {
            skip_utf(bytes, &mut cursor)?;
        }
    }
    // 11-13  XP boost map: utf perk id + i32 level per entry.
    let start = cursor;
    let boosts = read_i32(bytes, &mut cursor)?;
    for _ in 0..boosts.max(0) {
        skip_utf(bytes, &mut cursor)?;
        skip(bytes, &mut cursor, 4)?;
    }
    Some((start, cursor))
}

/// Read the resolved perk ranks, including those restored from a saved character.
pub fn survivor_desc_skill_boosts(bytes: &[u8]) -> Option<std::collections::BTreeMap<String, i32>> {
    let (start, end) = survivor_desc_boost_range(bytes)?;
    let mut reader = crate::Reader::new(&bytes[start..end]);
    let mut levels = std::collections::BTreeMap::new();
    for _ in 0..reader.i32().ok()? {
        levels.insert(reader.utf().ok()?, reader.i32().ok()?);
    }
    Some(levels)
}

/// Encode stock's resolved character-creation boost map while keeping its
/// name, appearance fields, profession and voice unchanged.
pub fn survivor_desc_with_skill_boosts(
    bytes: &[u8],
    levels: &std::collections::BTreeMap<String, i32>,
) -> Option<Vec<u8>> {
    let (start, end) = survivor_desc_boost_range(bytes)?;
    let mut result = bytes[..start].to_vec();
    put_i32(&mut result, levels.len() as i32);
    for (skill, level) in levels {
        write_utf(&mut result, skill);
        put_i32(&mut result, (*level).min(3));
    }
    result.extend_from_slice(&bytes[end..]);
    Some(result)
}

/// The profession of a `SurvivorDesc.save` record (row 6), without its namespace:
/// `base:constructionworker` is `constructionworker`, the key of a spawn point list.
pub fn survivor_desc_profession(bytes: &[u8]) -> Option<String> {
    let mut cursor = 0usize;
    skip(bytes, &mut cursor, 4)?;
    for _ in 0..3 {
        skip_utf(bytes, &mut cursor)?;
    }
    skip(bytes, &mut cursor, 4)?;
    let length = i16::from_be_bytes(bytes.get(cursor..cursor + 2)?.try_into().ok()?);
    let text = bytes.get(cursor + 2..cursor + 2 + usize::try_from(length).ok()?)?;
    let text = std::str::from_utf8(text).ok()?;
    Some(text.rsplit(':').next().unwrap_or(text).to_owned())
}

/// The character name used by stock's item attribution.
pub fn survivor_desc_full_name(bytes: &[u8]) -> Option<String> {
    let mut reader = crate::Reader::new(bytes);
    reader.i32().ok()?;
    Some(format!("{} {}", reader.utf().ok()?, reader.utf().ok()?))
}

/// Whether row 5 (`characterGender`) says female.
pub fn survivor_desc_is_female(bytes: &[u8]) -> Option<bool> {
    let mut cursor = 4usize;
    for _ in 0..3 {
        skip_utf(bytes, &mut cursor)?;
    }
    Some(read_i32(bytes, &mut cursor)? == 1)
}

fn skip(bytes: &[u8], cursor: &mut usize, count: usize) -> Option<()> {
    let end = cursor.checked_add(count)?;
    if end > bytes.len() {
        return None;
    }
    *cursor = end;
    Some(())
}

fn skip_utf(bytes: &[u8], cursor: &mut usize) -> Option<()> {
    let length = i16::from_be_bytes(bytes.get(*cursor..*cursor + 2)?.try_into().ok()?);
    if length < 0 {
        return None;
    }
    *cursor += 2;
    skip(bytes, cursor, length as usize)
}

fn read_i32(bytes: &[u8], cursor: &mut usize) -> Option<i32> {
    let value = i32::from_be_bytes(bytes.get(*cursor..*cursor + 4)?.try_into().ok()?);
    *cursor += 4;
    Some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(value: &str) -> Vec<u8> {
        (0..value.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&value[index..index + 2], 16).unwrap())
            .collect()
    }

    // Blocks copied from the official server's CreatePlayer reply (capture
    // frame 1004). Only the fresh-character parts are compared.
    const CAPTURED_STATS: &str = "0000000000000000000000003f8000000000000000000000000000000000000000000000000000003f800000000000000000000000000000000000003f8000000000000000000000421400000000000000000000000000000000000000000000";
    const CAPTURED_BODY_PART: &str = "000000000000000042c80000000000000000000000000000000000000000000000000000000000000000010000000000010100000000000000000000000000000000000000000000000000000000000000000000000000000000000000";
    const CAPTURED_BODY_TRAILER: &str =
        "000000000000000000ffffffff00000000000000000000000000bf800000bf8000000000000001";
    const CAPTURED_THERMO_HEADER: &str =
        "421400003fc000003fc000003fc00000000000000000000000000000000000000000000000000011";
    const CAPTURED_THERMO_NODE_0: &str =
        "00000000421400004204000000000000000000000000000000000000000000000000000000000000";
    const CAPTURED_HUMAN_VISUAL: &str = "2c954040ffffffff02ff000e506f6e795461696c42726169647312000000000000000000000000000000000000120000000000000000000000000000000000001200000000000000000000000000000000000000000006954040954040";
    const CAPTURED_NUTRITION: &str = "44480000000000000000000000000000 42a00000";

    #[test]
    fn default_descriptor_round_trips_through_the_length_scanner() {
        let descriptor = default_survivor_desc("Angelica", "Green");
        assert_eq!(survivor_desc_length(&descriptor), Some(descriptor.len()));
    }

    #[test]
    fn the_profession_loses_its_namespace() {
        let mut descriptor = default_survivor_desc("A", "B");
        assert_eq!(
            survivor_desc_profession(&descriptor).as_deref(),
            Some("unemployed")
        );
        assert_eq!(survivor_desc_is_female(&descriptor), Some(false));
        descriptor.truncate(2);
        assert_eq!(survivor_desc_profession(&descriptor), None);
    }

    #[test]
    fn length_scanner_ignores_trailing_bytes() {
        let mut stream = default_survivor_desc("A", "B");
        let length = stream.len();
        stream.extend_from_slice(&[0xaa; 32]);
        assert_eq!(survivor_desc_length(&stream), Some(length));
    }

    #[test]
    fn length_scanner_rejects_a_truncated_record() {
        let descriptor = default_survivor_desc("A", "B");
        assert_eq!(
            survivor_desc_length(&descriptor[..descriptor.len() - 3]),
            None
        );
    }

    #[test]
    fn stats_match_the_captured_block() {
        let mut out = Vec::new();
        Condition::default().write_stats(&mut out);
        assert_eq!(out, hex(CAPTURED_STATS));
        assert_eq!(out.len(), STAT_COUNT * 4);
    }

    #[test]
    fn an_uninjured_body_matches_the_captured_blocks() {
        let mut out = Vec::new();
        Condition::default().body.write_save(&mut out);
        let part = hex(CAPTURED_BODY_PART);
        assert_eq!(part.len(), 93);
        for index in 0..BODY_PART_COUNT {
            assert_eq!(
                &out[index * 93..(index + 1) * 93],
                &part[..],
                "part {index}"
            );
        }
        let trailer_at = BODY_PART_COUNT * 93;
        let trailer = hex(CAPTURED_BODY_TRAILER);
        assert_eq!(&out[trailer_at..trailer_at + trailer.len()], &trailer[..]);
        // the thermoregulator block is 720 bytes and ends the record
        let thermo_at = trailer_at + trailer.len();
        assert_eq!(out.len() - thermo_at, 720);
        let header = hex(CAPTURED_THERMO_HEADER);
        assert_eq!(&out[thermo_at..thermo_at + header.len()], &header[..]);
        let node = hex(CAPTURED_THERMO_NODE_0);
        let first = thermo_at + header.len();
        assert_eq!(&out[first..first + node.len()], &node[..]);
        // node 16 is the same record with a different index
        let last = first + 16 * 40;
        assert_eq!(&out[last..last + 4], &16i32.to_be_bytes());
        assert_eq!(&out[last + 4..last + 40], &node[4..]);
    }

    #[test]
    fn the_default_visual_matches_the_captured_block() {
        let visual = default_human_visual();
        assert_eq!(visual, hex(CAPTURED_HUMAN_VISUAL));
        assert_eq!(visual.len(), 93);
    }

    #[test]
    fn nutrition_is_800_calories_and_80_kilograms() {
        let mut out = Vec::new();
        Condition::default().write_nutrition(&mut out);
        let compact: String = CAPTURED_NUTRITION.split_whitespace().collect();
        assert_eq!(out, hex(&compact));
    }

    #[test]
    fn payload_starts_with_the_serialize_and_class_id_rows() {
        let character = PlayerCharacter::new(
            (10_745.0, 9_412.0, 0.0),
            "Ada",
            default_survivor_desc("Angelica", "Green"),
        );
        let payload = character.encode();
        assert_eq!(payload[0], 1);
        assert_eq!(payload[1], PLAYER_CLASS_ID);
        assert_eq!(&payload[2..6], &0f32.to_be_bytes());
        assert_eq!(&payload[10..14], &10_745f32.to_be_bytes());
    }

    #[test]
    fn descriptor_and_visual_follow_the_presence_flag_in_row_order() {
        let descriptor = default_survivor_desc("Angelica", "Green");
        let character = PlayerCharacter::new((0.0, 0.0, 0.0), "Ada", descriptor.clone());
        let payload = character.encode();
        // rows 1-8 are 2 + 20 + 4 bytes, then the table flag, then the
        // descriptor presence flag.
        assert_eq!(payload[26], 0, "no Lua table");
        assert_eq!(payload[27], 1, "descriptor present");
        let visual_at = 28 + descriptor.len();
        assert_eq!(&payload[28..visual_at], &descriptor[..]);
        assert_eq!(
            &payload[visual_at..visual_at + 93],
            &character.visual[..],
            "HumanVisual is row 14, right after SurvivorDesc"
        );
        // row 15, the inventory, follows: type "none", explored, i16 0 items
        let inventory_at = visual_at + 93;
        assert_eq!(
            &payload[inventory_at..inventory_at + 6],
            &[0, 4, b'n', b'o', b'n', b'e']
        );
    }

    #[test]
    fn an_empty_saved_inventory_is_the_captured_empty_container() {
        use crate::item::ItemContainerData;
        let plain = PlayerCharacter::new((1.0, 2.0, 0.0), "Ada", default_survivor_desc("a", "b"));
        let saved = plain
            .clone()
            .with_inventory(&ItemContainerData::new("none", INVENTORY_CAPACITY));
        assert_eq!(plain.encode(), saved.encode());
        // And items in it make the record longer by exactly their bytes.
        let mut full = ItemContainerData::new("none", INVENTORY_CAPACITY);
        full.items.push(crate::item::ItemRecord::plain(5, 77));
        let with_items = plain.clone().with_inventory(&full);
        assert_eq!(
            with_items.encode().len(),
            plain.encode().len() + 4 + 4 + crate::item::ItemRecord::plain(5, 77).as_bytes().len()
        );
    }

    #[test]
    fn read_literature_writes_title_and_day_ahead_of_print_media() {
        let mut reader = PlayerCharacter::new((0., 0., 0.), "reader", default_survivor_desc("A", "B"));
        let empty = reader.encode();
        reader.read_literature.insert("Novel".to_owned(), 3);
        reader.read_literature.insert("Łódź".to_owned(), 365);
        let full = reader.encode();
        let mut expected = Vec::from(2i32.to_be_bytes());
        for (title, day) in [("Novel", 3i32), ("Łódź", 365)] {
            expected.extend((title.len() as i16).to_be_bytes());
            expected.extend(title.as_bytes());
            expected.extend(day.to_be_bytes());
        }
        let start = full.windows(expected.len()).position(|w| w == expected).unwrap();
        assert_eq!(&full[..start], &empty[..start]);
        assert_eq!(&empty[start..start + 4], &[0; 4]);
        assert_eq!(&full[start + expected.len()..], &empty[start + 4..]);
    }

    #[test]
    fn the_record_has_a_stable_length() {
        // 4,157 bytes in the capture include 9 worn items and a 9-item
        // inventory that this encoder does not write; with an empty
        // inventory and no worn items, no traits and no XP the record is
        // descriptor-dependent but otherwise fixed.
        let descriptor = default_survivor_desc("A", "B");
        let payload = PlayerCharacter::new((0.0, 0.0, 0.0), "x", descriptor.clone()).encode();
        let fixed_before_descriptor = 28;
        let offset = fixed_before_descriptor
            + descriptor.len()
            + 93 // HumanVisual
            + (2 + 4 + 1 + 2 + 1 + 4) // ItemContainer, empty
            + 1 + 4 // asleep, forceWakeUpTime
            + STAT_COUNT * 4
            + BODY_PART_COUNT * 93 + 39 + 720 // BodyDamage
            + (4 + 4 + 4 + 4 + 4 + 4 + 4) // XP, empty
            + 4 + 4 + 1 // hand indexes, onFire
            + 8 * 4 // effects
            + 4 + 4 + 4 + 4 // readBooks, reduceInfection, knownRecipes, lastHourSleeped
            + 3 * 4 + 15 // smoke/beard/hair, flags
            + 4 + 4 + 8 // literature, print media, lastAnimalPet
            + 4; // PlayerCheats
        let expected = offset
            + 8 + 4 + 1 + 2 + 2 + 4 // hours, kills, worn, hand idx x2, survivor kills
            + 20 // Nutrition
            + 1 + 2 + 12 + (2 + 1) + 1 + 1 + 1 + 4 + 1 // chat, empty tag prefix, tag colour, name, flags, vehicle
            + 4 + 20 + 2 + 2 + 1 + 4; // mechanics, fitness, books, pad, voice, craft
        assert_eq!(payload.len(), expected);
        let mut restored = PlayerCharacter::new((0.0, 0.0, 0.0), "x", descriptor);
        restored.condition.hours_survived = 125.25;
        restored.condition.zombie_kills = 317;
        let record = restored.encode();
        assert_eq!(&record[..offset], &payload[..offset]);
        assert_eq!(&record[offset..offset + 8], &125.25f64.to_be_bytes());
        assert_eq!(&record[offset + 8..offset + 12], &317i32.to_be_bytes());
        assert_eq!(&record[offset + 12..], &payload[offset + 12..]);
    }
}
