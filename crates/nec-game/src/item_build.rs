//! `Item.InstanceItem` for the classes of `M4-PERSISTENCE.md` 6d and 6e: what a
//! script (and, for a few fields, a dice roll or the install's content) turns into
//! the tail an item writes. The byte layouts are `nec_proto::tails`'; this is the
//! mapping.

use nec_proto::fluid::FluidContainer;
use nec_proto::tails::{
    AlarmTail, DeviceData, DevicePresets, KeyTail, LightBlock, MoveableTail, WeaponTail,
};
use nec_world::MoveableTile;

use crate::content::{ItemContent, RadioChannel};
use crate::loot::Rng;
use crate::scripts::{FluidScript, ItemScript};

/// A drainable's `UseDelta` when the script gives none (`Item.useDelta`).
pub const DEFAULT_USE_DELTA: f32 = 0.031_25;

/// FluidContainer samples a ranged amount for the fill check and again for the actual fill.
pub(crate) fn roll_initial_fluid(spec: &FluidScript, rng: &mut Rng) -> Option<FluidContainer> {
    let (kind, fallback) = spec.initial.as_ref()?;
    let (min, max) = spec.initial_bounds.unwrap_or((*fallback, *fallback));
    let sample = |rng: &mut Rng| {
        if min == max {
            min
        } else {
            let fraction = (rng.next_u64() >> 40) as f32 * (1.0 / 16_777_216.0);
            min + fraction * (max - min)
        }
    };
    if sample(rng) <= 0.0 {
        return FluidContainer::filled(spec.capacity, &spec.name, "", 0.0)
            .map(|fluid| fluid.with_can_player_empty(spec.opened).with_default_rain_factor(spec.rain_factor));
    }

    let amount = sample(rng);
    let (kind, amount, color) = if !spec.random_fluids.is_empty() {
        let choice = &spec.random_fluids[rng.below(spec.random_fluids.len() as u32) as usize];
        (choice.kind.as_str(), amount * choice.fraction, choice.color)
    } else if !spec.random_colors.is_empty() {
        let color = spec.random_colors[rng.below(spec.random_colors.len() as u32) as usize];
        (kind.as_str(), amount, Some(color))
    } else {
        (kind.as_str(), amount, spec.color)
    };
    let fluid = FluidContainer::filled(spec.capacity, &spec.name, kind, amount)?
        .with_can_player_empty(spec.opened)
        .with_default_rain_factor(spec.rain_factor);
    Some(match color {
        Some(color) => fluid.with_script_color(color),
        None => fluid,
    })
}

/// ItemCodeOnCreate's bottle overrides and the stock Colors referenced by soda fluids.
pub(crate) fn soda_color(kind: &str, reference: Option<&str>, pop_bottle: bool) -> [f32; 3] {
    if pop_bottle {
        match kind {
            "Cola" => return [1.0, 0.0, 0.0],
            "GingerAle" => return [0.0, 0.0, 1.0],
            "SodaLime" => return [0.0, 1.0, 0.0],
            "SodaPop" => return [1.0, 0.8, 0.0],
            _ => {}
        }
    }
    match reference {
        Some("Cola") => [0.235, 0.184, 0.137],
        Some("DeepSkyBlue") => [0.0, 0.749, 1.0],
        Some("LightCoral") => [0.941, 0.502, 0.502],
        Some("LightPink") => [1.0, 0.714, 0.757],
        Some("Orange") => [1.0, 0.647, 0.0],
        Some("PaleGreen") => [0.596, 0.984, 0.596],
        Some("Purple") => [0.502, 0.0, 0.502],
        Some("Yellow") => [1.0, 1.0, 0.0],
        _ => [1.0; 3],
    }
}

// ItemCodeOnCreate.onCreateFabricRoll uses COLOR_LIPSTICK. Values are
// packed as InventoryItem.save writes them, including stock float truncation.
const FABRIC_PALETTE: [([u8; 3], u32); 6] = [
    ([127, 128, 128], 30), // Red
    ([0, 128, 0], 30),     // Purple
    ([128, 0, 128], 10),   // Green
    ([128, 128, 127], 10), // Blue
    ([128, 127, 127], 10), // Cyan
    ([41, 41, 41], 10),    // DarkGray
];

/// Mod-data keys stock `Clothing`/`SCBA` code keeps its oxygen tank in.
pub const TANK_TYPE_KEY: &str = "tankType";
pub const USED_DELTA_KEY: &str = "usedDelta";
pub const NO_TANK: &str = "none";
pub const CUSTOM_ICON_KEY: &str = "customInventoryIcon";

/// `ItemCodeOnCreate.onCreateGasMask` for an SCBA-tagged garment: the short stock tank type and
/// a charge of `ZombRand(1000) / 1000.0F`. Only newly generated items get it.
pub(crate) fn gas_mask_tank(rng: &mut Rng) -> (&'static str, f64) {
    ("Oxygen_Tank", f64::from(rng.below(1000) as f32 / 1000.0_f32))
}

/// Mod-data keys stock `Clothing` gas mask, respirator and improvised mask code keeps its filter in.
/// `usedDelta` is shared with the oxygen tank.
pub const FILTER_TYPE_KEY: &str = "filterType";
pub const FILTER_LIFE_KEY: &str = "filterLife";
/// The short stock item key of the improvised mask's rag filter.
pub const RAG_FILTER: &str = "RagFilter";

/// `ItemCodeOnCreate.onCreateGasMask` for a gasmask, respirator or improvised mask garment: the
/// matching short filter item type and a charge of `ZombRand(1000) / 1000.0F`.
pub(crate) fn gas_mask_filter(tags: &[String], rng: &mut Rng) -> Option<(&'static str, f64)> {
    let tagged = |tag: &str| tags.iter().any(|name| name.eq_ignore_ascii_case(tag));
    let filter = if tagged("base:gasmask") {
        "GasmaskFilter"
    } else if tagged("base:respirator") {
        "RespiratorFilters"
    } else if tagged("base:improvisedgasmask") {
        RAG_FILTER
    } else {
        return None;
    };
    Some((filter, f64::from(rng.below(1000) as f32 / 1000.0_f32)))
}

pub(crate) fn fabric_roll_color(rng: &mut Rng) -> [u8; 3] {
    let mut ticket = rng.below(FABRIC_PALETTE.iter().map(|(_, weight)| weight).sum());
    for (rgb, weight) in FABRIC_PALETTE {
        if ticket < weight {
            return rgb;
        }
        ticket -= weight;
    }
    unreachable!("fabric palette weights cover the draw")
}

/// A drainable's use count when full: `floor(1.0 / useDelta)` (`getMaxUses`), and a
/// new item is full (`InventoryItemFactory` passes `1.0F`). A `UseDelta` of 0.25 is
/// 4 uses; of 0.125, 8; the default 1/32 is 32. At least 1: a non-positive delta
/// has no meaningful count.
///
/// **The division is in single precision.** The spec writes `floor(1.0 / useDelta)`
/// and does not say which width; the two differ for 86 of the install's 161 drainable
/// and weapon-part scripts (`UseDelta = 0.1` is `0.10000000149...` as a float, so
/// double precision gives 9 and single gives 10). The live client decides it: an item
/// built with 9 uses for `UseDelta = 0.1` is drawn at 90 % (9 of its maximum of 10), so
/// its maximum is the single-precision one.
pub fn full_uses(use_delta: Option<f32>) -> i32 {
    let delta = use_delta.unwrap_or(DEFAULT_USE_DELTA);
    if delta <= 0.0 {
        return 1;
    }
    ((1.0f32 / delta).floor() as i32).max(1)
}

/// The `HandWeapon` fields of a new weapon (`M4-PERSISTENCE.md` 6d): each script key
/// that is present, unscaled. Item.InstanceItem also assigns the two
/// zero-initialized sight fields even if omitted from the script.
/// `CyclicRateMultiplier` counts only when above zero. `weaponSprite` is the
/// script's own, so it is left clear (the codec compares it with the script's).
pub fn weapon_tail(script: &ItemScript) -> WeaponTail {
    let w = &script.weapon;
    let default = WeaponTail::default();
    WeaponTail {
        max_range: w.max_range.unwrap_or(default.max_range),
        min_range_ranged: w.min_range_ranged.unwrap_or(default.min_range_ranged),
        clip_size: w.clip_size.unwrap_or(default.clip_size),
        min_damage: w.min_damage.unwrap_or(default.min_damage),
        max_damage: w.max_damage.unwrap_or(default.max_damage),
        recoil_delay: w.recoil_delay.unwrap_or(default.recoil_delay),
        aiming_time: w.aiming_time.unwrap_or(default.aiming_time),
        reload_time: w.reload_time.unwrap_or(default.reload_time),
        hit_chance: w.hit_chance.unwrap_or(default.hit_chance),
        min_angle: w.min_angle.unwrap_or(default.min_angle),
        max_angle: w.max_angle.unwrap_or(default.max_angle),
        fire_mode: w.fire_mode.clone(),
        cyclic_rate_multiplier: w
            .cyclic_rate_multiplier
            .filter(|rate| *rate > 0.0)
            .unwrap_or(default.cyclic_rate_multiplier),
        explosion_timer: w.explosion_timer.unwrap_or(default.explosion_timer),
        blood_level: w.blood_level.unwrap_or(default.blood_level),
        min_sight_range: w.min_sight_range.unwrap_or_default(),
        max_sight_range: w.max_sight_range.unwrap_or_default(),
        ..default
    }
}

/// `Key`'s constructor: a padlock key gets **both** a random id (`rand(10_000_000)`,
/// the range the world's door locks use) and a count of 2; a plain key is `-1`/`0`.
pub fn key_tail(script: &ItemScript, rng: &mut Rng) -> KeyTail {
    if script.padlock {
        KeyTail {
            key_id: rng.below(10_000_000) as i32,
            number_of_key: 2,
        }
    } else {
        KeyTail::PLAIN
    }
}

/// The alarm clock's constructor: a random hour, a minute in ten-minute steps, and
/// "set" with probability `1 / one_in` (6 for an alarm clock, 15 for a garment).
/// `ringSince` and `forceDontRing` keep their class defaults.
pub fn alarm_roll(rng: &mut Rng, one_in: u32) -> AlarmTail {
    AlarmTail {
        hour: rng.below(24) as i32,
        minutes: (rng.below(60) / 10 * 10) as i32,
        set: rng.below(one_in) == 1,
        ring_since: -1.0,
        force_dont_ring: -1,
    }
}

/// `MapDefinitions.pickRandom()`: the script's `Map`, else a random key of the
/// install's table, else `Default` when the table is empty.
pub fn map_id(script: &ItemScript, content: &ItemContent, rng: &mut Rng) -> String {
    if let Some(id) = &script.map {
        return id.clone();
    }
    if content.map_ids.is_empty() {
        return "Default".to_owned();
    }
    content.map_ids[rng.below(content.map_ids.len() as u32) as usize].clone()
}

pub fn adjust_part_fields(tail: &mut WeaponTail, script: &crate::scripts::WeaponPartScript, attach: bool) {
    let sign = if attach { 1 } else { -1 };
    let factor = sign as f32;
    tail.max_range += script.max_range * factor;
    tail.reload_time += script.reload_time * sign;
    tail.recoil_delay = (tail.recoil_delay as f32 + script.recoil_delay * factor) as i32;
    tail.aiming_time += script.aiming_time * sign;
    tail.hit_chance += script.hit_chance * sign;
    tail.min_damage += script.damage * factor;
    tail.max_damage += script.damage * factor;
}

/// Moveable.ReadFromWorldSprite assigns a display name without marking
/// the item as renamed by its owner. CustomItem exits before this step.
pub fn moveable_record(
    registry: i16,
    id: i32,
    sprite: &str,
    tile: &MoveableTile,
) -> Option<nec_proto::item::ItemRecord> {
    let (body, weight) = moveable_body(sprite, tile);
    let item = nec_proto::item::ItemRecord::fresh_moveable(registry, id, Some(weight), &body);
    if tile.custom_item().is_some() {
        return Some(item);
    }
    let mut name = match (tile.get("GroupName"), tile.get("CustomName")) {
        (Some(group), Some(name)) => format!("{group} {name}"),
        (_, Some(name)) => name.to_owned(),
        (_, None) => "Moveable Object".to_owned(),
    };
    if let Some((index, count)) = tile.grid {
        if tile.get("ForceSingleItem").is_some() {
            name.push_str(" (1/1)");
        } else {
            name.push_str(&format!(" ({index}/{count})"));
        }
    }
    // Item.InstanceItem subsequently calls copyModData, wiping Flatpack.
    item.with_display_name(&name)
}

/// A world pickup reads the actual tile after factory initialization.
pub fn picked_up_moveable(
    registry: i16,
    id: i32,
    sprite: &str,
    tile: &MoveableTile,
) -> Option<nec_proto::item::ItemRecord> {
    let item = moveable_record(registry, id, sprite, tile)?;
    if tile.grid.is_none() || tile.custom_item().is_some() {
        return Some(item);
    }
    let mut data = nec_proto::classes::LuaTable::default();
    data.insert_str("Flatpack", "true");
    item.with_mod_data(&data)
}

/// `Moveable.ReadFromWorldSprite` for a tile that has `IsMoveAble`: the tail, and
/// the weight the item carries (`PickUpWeight / 10`, `1.0` when the tile has none).
/// A sprite with `CustomItem` returns early: it is never a light.
pub fn moveable_body(sprite: &str, tile: &MoveableTile) -> (MoveableTail, f32) {
    let weight = tile.pick_up_weight().map_or(1.0, |tenths| tenths / 10.0);
    let light = (tile.custom_item().is_none() && tile.emits_light()).then(LightBlock::fresh);
    (
        MoveableTail {
            world_sprite: sprite.to_owned(),
            light,
        },
        weight,
    )
}

/// `DeviceData` of a new radio (`M4-PERSISTENCE.md` 6e): 14 rows from the script,
/// the rest class state, the channel rolled.
pub fn device_data(script: &ItemScript, content: &ItemContent, rng: &mut Rng) -> DeviceData {
    let d = &script.device;
    let min = d.min_channel.unwrap_or(88_000);
    let max = d.max_channel.unwrap_or(108_000);
    let presets = generate_presets(script, &content.channels, min, max, rng);
    let channel = if presets.is_empty() {
        // `rand(min, max)` rounded down to a multiple of 200.
        let span = (max - min).max(0) as u32 + 1;
        (min + rng.below(span) as i32) / 200 * 200
    } else {
        presets[rng.below(presets.len() as u32) as usize].1
    };
    DeviceData {
        device_name: d
            .display_name
            .clone()
            .unwrap_or_else(|| "WaveSignalDevice".to_owned()),
        two_way: d.two_way,
        transmit_range: d.transmit_range.unwrap_or(1000),
        mic_range: d.mic_range.unwrap_or(5),
        mic_is_muted: false,
        base_volume_range: d.base_volume_range.unwrap_or(15.0),
        device_volume: 1.0,
        is_portable: d.is_portable,
        is_television: d.is_television,
        is_high_tier: d.is_high_tier,
        is_turned_on: false,
        channel,
        min_channel_range: min,
        max_channel_range: max,
        is_battery_powered: d.uses_battery,
        has_battery: true,
        power_delta: 1.0,
        // DeviceData.setUseDelta converts the script's hourly rate to minutes.
        use_delta: script.use_delta.unwrap_or(DEFAULT_USE_DELTA) / 60.0,
        headphone_type: -1,
        presets: Some(DevicePresets {
            max_presets: 10,
            entries: presets,
        }),
        media_index: -1,
        media_type: d.accept_media_type.unwrap_or(-1) as u8,
        media_item: None,
        no_transmit: d.no_transmit,
    }
}

/// `maxPresets` in a new radio.
const MAX_PRESETS: usize = 10;

/// The weighted roll of 6e over the install's channels, as `(name, frequency)`.
///
/// A television takes every channel of category `Television` with no roll. A radio
/// rolls `rand(1000) < chance` per entry: `Emergency` 300 (two-way 100, high-tier
/// 800); `Radio` 800 (two-way 100); `Amateur` the same chance as `Radio`, two-way
/// only; `Military` 10, high-tier only. An entry is added only while the list is
/// under the maximum, and a duplicate name or frequency is refused.
///
/// **The spec gives a frequency range only for the television.** The same range is
/// applied to every category here: a preset the radio's band cannot tune is no use.
fn generate_presets(
    script: &ItemScript,
    channels: &[RadioChannel],
    min: i32,
    max: i32,
    rng: &mut Rng,
) -> Vec<(String, i32)> {
    let d = &script.device;
    let mut out: Vec<(String, i32)> = Vec::new();
    let add = |out: &mut Vec<(String, i32)>, channel: &RadioChannel| {
        let fresh = out
            .iter()
            .all(|(name, frequency)| *name != channel.name && *frequency != channel.frequency);
        if out.len() < MAX_PRESETS && fresh {
            out.push((channel.name.clone(), channel.frequency));
        }
    };
    let in_band = |channel: &&RadioChannel| channel.frequency >= min && channel.frequency <= max;
    if d.is_television {
        for channel in channels
            .iter()
            .filter(|c| c.category == "Television")
            .filter(in_band)
        {
            add(&mut out, channel);
        }
        return out;
    }
    let radio_chance = if d.two_way { 100 } else { 800 };
    let emergency_chance = if d.two_way {
        100
    } else if d.is_high_tier {
        800
    } else {
        300
    };
    let rolls: [(&str, Option<u32>); 4] = [
        ("Emergency", Some(emergency_chance)),
        ("Radio", Some(radio_chance)),
        ("Amateur", d.two_way.then_some(radio_chance)),
        ("Military", d.is_high_tier.then_some(10)),
    ];
    for (category, chance) in rolls {
        let Some(chance) = chance else { continue };
        for channel in channels
            .iter()
            .filter(|c| c.category == category)
            .filter(in_band)
        {
            if rng.below(1000) < chance {
                add(&mut out, channel);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_fabric_roll_callback_seeds_yarn_and_cotton_from_stock_palette() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = crate::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let inventory = data.inventory(Box::new(nec_persist::MemoryStore::new()), 97);
        let allowed: std::collections::BTreeSet<_> =
            FABRIC_PALETTE.iter().map(|(rgb, _)| *rgb).collect();
        for name in ["Base.Yarn", "Base.FabricRoll_Cotton"] {
            let registry = inventory.catalog().lookup(name).unwrap();
            let colors: std::collections::BTreeSet<_> = (101..301)
                .map(|id| {
                    let item = inventory.build_item(registry, id).unwrap();
                    assert_eq!(item, inventory.build_item(registry, id).unwrap());
                    if name == "Base.FabricRoll_Cotton" {
                        let script = &inventory.catalog().info(registry).unwrap().script;
                        assert_eq!(
                            item.base_fields().unwrap().uses,
                            Some(full_uses(script.use_delta))
                        );
                    }
                    item.packed_rgb().unwrap()
                })
                .collect();
            assert_eq!(colors, allowed);
            let item = inventory.build_item(registry, 101).unwrap();
            let dyed = item.with_packed_rgb([7, 231, 59]).unwrap();
            assert_eq!(dyed.packed_rgb(), Some([7, 231, 59]));
            let white = dyed.with_packed_rgb([127; 3]).unwrap();
            assert_eq!(white.packed_rgb(), Some([127; 3]));
            assert_eq!(
                white.base_fields().unwrap().uses,
                item.base_fields().unwrap().uses
            );
        }
        let denim = inventory
            .catalog()
            .lookup("Base.FabricRoll_DenimBlack")
            .unwrap();
        assert_eq!(
            inventory.build_item(denim, 101).unwrap().packed_rgb(),
            Some([127; 3])
        );
    }

    #[test]
    fn a_full_drainable_has_floor_one_over_use_delta_uses() {
        // The arithmetic, not a literal: 1 / 0.25 = 4, 1 / 0.125 = 8, 1 / 0.5 = 2.
        for (delta, uses) in [(0.25f32, 4), (0.125, 8), (0.5, 2), (1.0, 1)] {
            assert_eq!(full_uses(Some(delta)), uses, "UseDelta {delta}");
            assert_eq!(full_uses(Some(delta)), (1.0 / delta).floor() as i32);
        }
        // 0.1 is not exact in binary. In single precision 1 / 0.1 is 10, which is the
        // live client's own maximum (a 9-use dish cloth was drawn at 90 %); in double
        // precision it would floor to 9.
        assert_eq!(full_uses(Some(0.1)), 10);
        assert_eq!(full_uses(Some(0.2)), 5);
        assert_eq!(full_uses(Some(0.05)), 20);
        assert_eq!(
            (1.0f64 / f64::from(0.1f32)).floor() as i32,
            9,
            "the road not taken"
        );
        // Not a multiple: 1 / 0.3 = 3.33.., floored.
        assert_eq!(full_uses(Some(0.3)), 3);
        // Omitted: the class default 1/32.
        assert_eq!(full_uses(None), 32);
        assert_eq!(DEFAULT_USE_DELTA, 1.0 / 32.0);
        // Nonsense never gives zero uses (an empty item) or divides by zero.
        assert_eq!(full_uses(Some(0.0)), 1);
        assert_eq!(full_uses(Some(-0.5)), 1);
    }

    #[test]
    fn a_weapon_assigns_script_sight_defaults_even_when_the_keys_are_absent() {
        let script = ItemScript::default();
        assert_eq!(weapon_tail(&script), WeaponTail {
            min_sight_range: 0.0, max_sight_range: 0.0, ..WeaponTail::default()
        });
        let mut script = ItemScript::default();
        script.weapon.min_damage = Some(0.9);
        script.weapon.max_damage = Some(1.5); // the class default, stated
        script.weapon.clip_size = Some(15);
        script.weapon.cyclic_rate_multiplier = Some(0.0); // not above zero: the default
        let tail = weapon_tail(&script);
        assert_eq!(tail.min_damage, 0.9);
        assert_eq!(tail.max_damage, 1.5);
        assert_eq!(tail.clip_size, 15);
        assert_eq!(tail.cyclic_rate_multiplier, 0.0);
        // Two overridden fields plus the two zero sight ranges.
        let mut bytes = Vec::new();
        tail.write(&mut bytes);
        assert_eq!(bytes.len(), 4 + 4 * 4);
    }

    #[test]
    fn a_padlock_key_gets_a_random_id_in_range_and_a_count_of_two() {
        let padlock = ItemScript {
            padlock: true,
            ..ItemScript::default()
        };
        let mut seen = std::collections::HashSet::new();
        for seed in 0..50 {
            let tail = key_tail(&padlock, &mut Rng::new(seed));
            assert!((0..10_000_000).contains(&tail.key_id));
            assert_eq!(tail.number_of_key, 2);
            seen.insert(tail.key_id);
        }
        assert!(seen.len() > 40, "the id is rolled, not fixed");
        // The same seed rolls the same id: a rebuild is reproducible.
        assert_eq!(
            key_tail(&padlock, &mut Rng::new(9)),
            key_tail(&padlock, &mut Rng::new(9))
        );
        assert_eq!(
            key_tail(&ItemScript::default(), &mut Rng::new(1)),
            KeyTail::PLAIN
        );
    }

    #[test]
    fn an_alarm_clock_never_keeps_hour_minus_one_and_steps_minutes_by_ten() {
        let mut set = 0;
        let rolls = 6_000;
        let mut rng = Rng::new(3);
        for _ in 0..rolls {
            let alarm = alarm_roll(&mut rng, 6);
            assert!((0..24).contains(&alarm.hour), "hour {}", alarm.hour);
            assert_eq!(alarm.minutes % 10, 0);
            assert!((0..=50).contains(&alarm.minutes));
            assert_eq!((alarm.ring_since, alarm.force_dont_ring), (-1.0, -1));
            set += u32::from(alarm.set);
        }
        // About one in six are set; a loose bound that still catches 1-in-15 or 1-in-2.
        let share = f64::from(set) / f64::from(rolls);
        assert!((0.12..0.22).contains(&share), "1 in 6, got {share}");
    }

    #[test]
    fn an_alarm_garment_is_set_one_time_in_fifteen() {
        let mut rng = Rng::new(11);
        let rolls = 15_000;
        let set = (0..rolls).filter(|_| alarm_roll(&mut rng, 15).set).count();
        let share = set as f64 / f64::from(rolls);
        assert!((0.05..0.09).contains(&share), "1 in 15, got {share}");
    }

    #[test]
    fn a_map_takes_the_scripts_id_else_a_random_key_else_default() {
        let content = ItemContent {
            map_ids: vec!["A".into(), "B".into(), "C".into()],
            ..ItemContent::default()
        };
        let mut script = ItemScript::default();
        assert_eq!(
            map_id(&script, &ItemContent::default(), &mut Rng::new(1)),
            "Default"
        );
        let mut picked = std::collections::HashSet::new();
        for seed in 0..60 {
            picked.insert(map_id(&script, &content, &mut Rng::new(seed)));
        }
        assert_eq!(picked.len(), 3, "every key can be picked: {picked:?}");
        assert!(picked.iter().all(|id| content.map_ids.contains(id)));
        script.map = Some("Fixed".into());
        assert_eq!(map_id(&script, &content, &mut Rng::new(1)), "Fixed");
    }

    fn tile(properties: &[(&str, &str)]) -> MoveableTile {
        MoveableTile {
            grid: None,
            grid_size: None,
            properties: properties
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
        }
    }

    #[test]
    fn grid_names_survive_factory_initialization_but_flatpack_is_set_on_pickup() {
        let mut tile = tile(&[("GroupName", "Oak"), ("CustomName", "Table")]);
        tile.grid = Some((2, 4));
        let factory = moveable_record(26, 42, "furn_1", &tile).unwrap();
        assert_eq!(factory.saved_display_name(), Some("Oak Table (2/4)"));
        assert!(factory.mod_data().is_none());
        let pickup = picked_up_moveable(26, 42, "furn_1", &tile).unwrap();
        assert_eq!(pickup.mod_data().unwrap().get_str("Flatpack"), Some("true"));
        assert_eq!(pickup.moveable(), factory.moveable());
        tile.properties.push(("ForceSingleItem".into(), String::new()));
        let single = picked_up_moveable(26, 42, "furn_1", &tile).unwrap();
        assert_eq!(single.saved_display_name(), Some("Oak Table (1/1)"));
        tile.properties.push(("CustomItem".into(), "Base.Table".into()));
        let custom = picked_up_moveable(26, 42, "furn_1", &tile).unwrap();
        assert!(custom.saved_display_name().is_none() && custom.mod_data().is_none());
    }

    #[test]
    fn a_moveable_weighs_its_pick_up_weight_in_tenths_and_a_custom_item_is_never_a_light() {
        let (body, weight) = moveable_body(
            "lamp_0",
            &tile(&[("IsMoveAble", ""), ("PickUpWeight", "25"), ("lightR", "1")]),
        );
        assert_eq!(weight, 25.0 / 10.0);
        assert!(body.light.is_some(), "lightR makes it a light");
        // The same tile with `CustomItem` is not a light: the body differs.
        let (custom, custom_weight) = moveable_body(
            "lamp_0",
            &tile(&[
                ("IsMoveAble", ""),
                ("PickUpWeight", "25"),
                ("lightR", "1"),
                ("CustomItem", "Base.Lamp"),
            ]),
        );
        assert!(custom.light.is_none());
        assert_eq!(custom_weight, 2.5, "the weight is still set");
        // No weight property: 1.0, not 0.1.
        let (_, default_weight) = moveable_body("x_0", &tile(&[("IsMoveAble", "")]));
        assert_eq!(default_weight, 1.0);
        // Only `lightR` decides: `lightG` alone does not.
        let (green, _) = moveable_body("x_0", &tile(&[("IsMoveAble", ""), ("lightG", "1")]));
        assert!(green.light.is_none());
    }

    fn channels() -> Vec<RadioChannel> {
        let mut out = Vec::new();
        for (index, (category, count)) in [
            ("Emergency", 2),
            ("Radio", 5),
            ("Amateur", 2),
            ("Military", 1),
            ("Television", 4),
        ]
        .into_iter()
        .enumerate()
        {
            for n in 0..count {
                out.push(RadioChannel {
                    name: format!("{category}{n}"),
                    category: category.to_owned(),
                    frequency: 90_000 + (index as i32) * 1_000 + n * 100,
                });
            }
        }
        out
    }

    fn radio(two_way: bool, high_tier: bool, television: bool) -> ItemScript {
        let mut script = ItemScript::default();
        script.device.two_way = two_way;
        script.device.is_high_tier = high_tier;
        script.device.is_television = television;
        script
    }

    #[test]
    fn a_television_takes_every_television_channel_in_its_band_without_a_roll() {
        let content = ItemContent {
            channels: channels(),
            ..ItemContent::default()
        };
        let mut script = radio(false, false, true);
        script.device.min_channel = Some(80_000);
        script.device.max_channel = Some(110_000);
        let a = device_data(&script, &content, &mut Rng::new(1));
        let b = device_data(&script, &content, &mut Rng::new(2));
        let names = |d: &DeviceData| {
            d.presets
                .as_ref()
                .unwrap()
                .entries
                .iter()
                .map(|(n, _)| n.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(&a),
            ["Television0", "Television1", "Television2", "Television3"]
        );
        assert_eq!(names(&a), names(&b), "no roll: the same list for any seed");
        // Narrow the band: only channels inside it.
        script.device.min_channel = Some(94_000);
        script.device.max_channel = Some(94_100);
        let narrow = device_data(&script, &content, &mut Rng::new(1));
        assert_eq!(names(&narrow), ["Television0", "Television1"]);
    }

    #[test]
    fn a_radio_rolls_only_the_categories_its_flags_allow() {
        let content = ItemContent {
            channels: channels(),
            ..ItemContent::default()
        };
        let categories = |script: &ItemScript| {
            let mut seen = std::collections::BTreeSet::new();
            // A `Military` entry is rolled at 1 in 100: many seeds, so it shows.
            for seed in 0..3_000 {
                let d = device_data(script, &content, &mut Rng::new(seed));
                for (name, _) in &d.presets.unwrap().entries {
                    seen.insert(name.trim_end_matches(char::is_numeric).to_owned());
                }
            }
            seen.into_iter().collect::<Vec<_>>()
        };
        // A plain radio: Emergency and Radio; never Amateur, Military or Television.
        assert_eq!(
            categories(&radio(false, false, false)),
            ["Emergency", "Radio"]
        );
        // Two-way adds Amateur; high-tier adds Military.
        assert_eq!(
            categories(&radio(true, false, false)),
            ["Amateur", "Emergency", "Radio"]
        );
        assert_eq!(
            categories(&radio(false, true, false)),
            ["Emergency", "Military", "Radio"]
        );
    }

    #[test]
    fn presets_never_exceed_the_maximum_or_repeat_a_name_or_a_frequency() {
        // Twenty channels all on one frequency name pool: duplicates are refused.
        let many: Vec<RadioChannel> = (0..40)
            .map(|n| RadioChannel {
                name: format!("R{}", n % 25),
                category: "Radio".into(),
                frequency: 89_000 + (n % 30) * 100,
            })
            .collect();
        let content = ItemContent {
            channels: many,
            ..ItemContent::default()
        };
        for seed in 0..100 {
            let d = device_data(&radio(false, false, false), &content, &mut Rng::new(seed));
            let entries = d.presets.unwrap().entries;
            assert!(entries.len() <= MAX_PRESETS);
            let mut names: Vec<_> = entries.iter().map(|(n, _)| n.clone()).collect();
            let mut freqs: Vec<_> = entries.iter().map(|(_, f)| *f).collect();
            names.sort();
            names.dedup();
            freqs.sort_unstable();
            freqs.dedup();
            assert_eq!(names.len(), entries.len());
            assert_eq!(freqs.len(), entries.len());
        }
    }

    #[test]
    fn the_channel_is_one_of_the_presets_or_a_multiple_of_two_hundred_in_band() {
        let with = ItemContent {
            channels: channels(),
            ..ItemContent::default()
        };
        for seed in 0..50 {
            let d = device_data(&radio(false, false, false), &with, &mut Rng::new(seed));
            let presets = d.presets.as_ref().unwrap();
            if presets.entries.is_empty() {
                assert_eq!(d.channel % 200, 0);
                assert!((88_000..=108_000).contains(&d.channel));
            } else {
                assert!(presets.entries.iter().any(|(_, f)| *f == d.channel));
            }
        }
        // No channels at all: an empty preset list (the flag is still written) and a
        // rolled channel in the band, a multiple of 200.
        let d = device_data(
            &radio(false, false, false),
            &ItemContent::default(),
            &mut Rng::new(4),
        );
        assert!(d.presets.as_ref().unwrap().entries.is_empty());
        assert_eq!(d.channel % 200, 0);
        assert!((88_000..=108_000).contains(&d.channel));
    }

    #[test]
    fn device_data_takes_its_defaults_from_the_spec_when_the_script_is_silent() {
        let d = device_data(
            &ItemScript::default(),
            &ItemContent::default(),
            &mut Rng::new(1),
        );
        assert_eq!(d.device_name, "WaveSignalDevice");
        assert_eq!((d.transmit_range, d.mic_range), (1000, 5));
        assert_eq!(d.base_volume_range, 15.0);
        assert_eq!(
            (d.min_channel_range, d.max_channel_range),
            (88_000, 108_000)
        );
        assert_eq!(
            d.use_delta,
            1.0 / 32.0 / 60.0,
            "the item's UseDelta, not DeviceData's 0.001"
        );
        assert_eq!(d.media_type, 0xff, "AcceptMediaType -1");
        assert!(d.has_battery && !d.is_turned_on && !d.mic_is_muted);
        assert_eq!((d.headphone_type, d.media_index), (-1, -1));
        let mut script = ItemScript {
            use_delta: Some(0.002),
            ..ItemScript::default()
        };
        script.device.display_name = Some("Walkie".into());
        script.device.uses_battery = true;
        let d = device_data(&script, &ItemContent::default(), &mut Rng::new(1));
        assert_eq!(d.use_delta, 0.002 / 60.0);
        assert_eq!(d.device_name, "Walkie");
        assert!(d.is_battery_powered);
    }
}
