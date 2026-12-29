//! Tests of `tails`: the arithmetic of each layout, not a copied literal.

use crate::classes::ClothingTail;
use crate::item::{BagTail, ItemContainerData, ItemRecord};
use crate::tails::*;
use crate::Reader;

#[test]
fn recorded_media_index_preserves_neighbor_fields_and_class_tail() {
    let mut disc = ItemRecord::fresh(5, 9);
    assert_eq!(disc.recorded_media(), None);
    disc.set_recorded_media(2).unwrap();
    assert_eq!(disc.recorded_media(), Some(2));
    assert_eq!(bits_of(&disc) & 0x0040_0000, 0x0040_0000);
    assert!(tail_of(&disc).is_empty());
    let mut item = ItemRecord::fresh_drainable(8, 24, 11);
    item.set_max_capacity(36).unwrap();
    let tail = tail_of(&item).to_vec();
    item.set_recorded_media(0).unwrap();
    item.set_recorded_media(351).unwrap();
    assert!(item.set_recorded_media(-1).is_none());
    assert_eq!(item.recorded_media(), Some(351));
    assert_eq!(item.base_fields().unwrap().max_capacity, Some(36));
    assert_eq!(tail_of(&item), tail);
}

fn bytes_of(write: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut out = Vec::new();
    write(&mut out);
    out
}

/// The bytes after the base fields of a fresh item.
fn tail_of(item: &ItemRecord) -> &[u8] {
    &item.as_bytes()[item.tail_offset().unwrap()..]
}

fn bits_of(item: &ItemRecord) -> u32 {
    // After `i16 registry`, `i8 -1`, `i32 id`, the header byte, and (when the header
    // says so) the `i32` use count.
    let uses = usize::from(item.as_bytes()[7] & 1) * 4;
    let at = 8 + uses;
    u32::from_be_bytes(item.as_bytes()[at..at + 4].try_into().unwrap())
}

#[test]
fn a_plain_key_writes_minus_one_and_zero_and_no_base_key_flag() {
    let key = ItemRecord::fresh_key(40, 7, KeyTail::PLAIN);
    assert_eq!(tail_of(&key), [0xff, 0xff, 0xff, 0xff, 0]);
    // Nothing extra in the base body: a fresh item's bytes, then the tail.
    let plain = ItemRecord::fresh(40, 7);
    assert_eq!(&key.as_bytes()[..plain.as_bytes().len()], plain.as_bytes());
    assert_eq!(key.base_fields().unwrap().key_id, None);
    assert_eq!(key.key(), Some(KeyTail::PLAIN));
}

#[test]
fn a_padlock_key_carries_its_id_twice_and_the_two_agree() {
    let tail = KeyTail {
        key_id: 4_321_987,
        number_of_key: 2,
    };
    let key = ItemRecord::fresh_key(40, 7, tail);
    assert_eq!(bits_of(&key) & 256, 256, "base flag 256 is set");
    assert_eq!(key.base_fields().unwrap().key_id, Some(4_321_987));
    assert_eq!(key.key(), Some(tail));
    assert_eq!(
        key.base_fields().unwrap().key_id,
        Some(key.key().unwrap().key_id),
        "the base copy and the class row agree"
    );
    // The base copy costs one i32 more than a plain key's body.
    let plain = ItemRecord::fresh_key(40, 7, KeyTail::PLAIN);
    assert_eq!(key.as_bytes().len(), plain.as_bytes().len() + 4);
}

#[test]
fn a_copied_key_id_lands_in_both_places_and_survives_a_custom_name() {
    let plain = ItemRecord::fresh_key(40, 7, KeyTail::PLAIN);
    let copied = plain.with_key_id(1_234_567).unwrap();
    assert_eq!(bits_of(&copied) & 256, 256);
    assert_eq!(copied.base_fields().unwrap().key_id, Some(1_234_567));
    assert_eq!(
        copied.key(),
        Some(KeyTail {
            key_id: 1_234_567,
            number_of_key: 0,
        })
    );
    // A named key keeps its name bytes when the copied id is written.
    let named = plain.with_custom_name(Some("Front Door")).unwrap();
    let named = named.with_key_id(1_234_567).unwrap();
    assert_eq!(named.item_stats_fields().unwrap().name.as_deref(), Some("Front Door"));
    assert_eq!(named.base_fields().unwrap().key_id, Some(1_234_567));
    // Replacing an existing id leaves the two copies in agreement.
    let replaced = copied.with_key_id(7_654_321).unwrap();
    assert_eq!(replaced.base_fields().unwrap().key_id, Some(7_654_321));
    assert_eq!(replaced.key().unwrap().key_id, 7_654_321);
    // Clearing the id returns the plain key's bytes exactly.
    assert_eq!(copied.with_key_id(-1).unwrap(), plain);
}

#[test]
fn a_drainable_writes_its_uses_only_when_they_are_not_one() {
    let full = ItemRecord::fresh_drainable(9, 3, 4);
    assert_eq!(full.base_fields().unwrap().uses, Some(4));
    assert_eq!(
        full.as_bytes()[7],
        0x41,
        "header: the bits word and current uses"
    );
    assert_eq!(&full.as_bytes()[8..12], 4i32.to_be_bytes());
    // One use is the default: the flag stays clear, the bytes are a fresh item's.
    assert_eq!(
        ItemRecord::fresh_drainable(9, 3, 1).as_bytes(),
        ItemRecord::fresh(9, 3).as_bytes()
    );
    assert_eq!(
        full.tail_offset(),
        Some(ItemRecord::fresh(9, 3).as_bytes().len() + 4)
    );
}

#[test]
fn an_alarm_clock_is_five_rows_of_seventeen_bytes() {
    let alarm = AlarmTail {
        hour: 7,
        minutes: 30,
        set: true,
        ring_since: -1.0,
        force_dont_ring: -1,
    };
    let item = ItemRecord::fresh_alarm_clock(50, 1, alarm);
    assert_eq!(tail_of(&item).len(), 4 + 4 + 1 + 4 + 4);
    assert_eq!(item.alarm_clock(), Some(alarm));
    let unset = bytes_of(|out| AlarmTail::UNSET.write(out));
    assert_eq!(&unset[..4], (-1i32).to_be_bytes(), "hour -1: no alarm time");
    assert_eq!(&unset[4..8], (-1i32).to_be_bytes());
    assert_eq!(unset[8], 0);
}

#[test]
fn an_alarm_garment_is_the_clothing_tail_then_the_alarm_rows() {
    let tail = AlarmClothingTail {
        clothing: ClothingTail::default(),
        alarm: AlarmTail::UNSET,
    };
    let item = ItemRecord::fresh_alarm_clothing(51, 1, &tail);
    let clothing_len = bytes_of(|out| ClothingTail::default().write(out)).len();
    assert_eq!(tail_of(&item).len(), clothing_len + 17);
    assert_eq!(item.alarm_clothing(), Some(tail));
}

#[test]
fn a_fresh_map_is_its_id_and_seven_bytes_of_empty_symbols() {
    let tail = MapTail {
        map_id: "Rosewood".to_owned(),
    };
    let item = ItemRecord::fresh_map(60, 1, &tail);
    // `utf16` id, then `i16` version, `i8` font count, `i32` symbol count.
    let id = 2 + "Rosewood".len();
    let symbols = 2 + 1 + 4;
    assert_eq!(tail_of(&item).len(), id + symbols);
    assert_eq!(symbols, 7, "the spec says five; the rows add up to seven");
    assert_eq!(&tail_of(&item)[id..], [0, 2, 0, 0, 0, 0, 0]);
    assert_eq!(item.map(), Some(tail));
}

#[test]
fn stash_map_keeps_item_identity_and_writes_stock_symbols() {
    let item = ItemRecord::fresh_map(
        60,
        17,
        &MapTail {
            map_id: "Rosewood".into(),
        },
    )
    .with_wet_cooldown(9.0)
    .unwrap();
    let stamps = [
        MapStamp {
            mark: MapMark::Texture("Target"),
            xy: [8237., 11554.],
            rgb: [0.129; 3],
        },
        MapStamp {
            mark: MapMark::Text {
                value: "Stash_Name",
                translated: false,
            },
            xy: [8300., 11540.],
            rgb: [1., 0., 71.],
        },
    ];
    let item = item
        .with_stash_map("RosewoodStashMap1", "Annotated Map", &stamps)
        .unwrap();
    assert_eq!(item.id(), 17);
    assert_eq!(item.stash_map().as_deref(), Some("RosewoodStashMap1"));
    assert_eq!(item.map_id().as_deref(), Some("Rosewood"));
    let fields = item.item_stats_fields().unwrap();
    assert_eq!(fields.name.as_deref(), Some("Annotated Map"));
    assert!(!fields.custom_name);
    assert!(item.with_stash_map("Other", "Other", &[]).is_none());
    let mut r = Reader::new(tail_of(&item));
    assert_eq!(r.utf().unwrap(), "Rosewood");
    assert_eq!(r.i16().unwrap(), 2);
    assert_eq!(r.u8().unwrap(), 1);
    assert_eq!(r.utf().unwrap(), "note");
    assert_eq!(r.i32().unwrap(), 2);
    for (kind, anchor, xy, color, name) in [
        (1, 0.5, [8237., 11554.], [32, 32, 32], "Target"),
        (0, 0., [8300., 11540.], [255, 0, 185], "Stash_Name"),
    ] {
        assert_eq!(r.u8().unwrap(), kind);
        for v in [xy[0], xy[1], anchor, anchor, 0.666, 0.] {
            assert_eq!(r.f32().unwrap(), v);
        }
        for b in [color[0], color[1], color[2], 255, 0, 2] {
            assert_eq!(r.u8().unwrap(), b);
        }
        assert_eq!(r.utf().unwrap(), name);
    }
    assert_eq!(r.u8().unwrap(), 0);
    assert_eq!(r.u8().unwrap(), 0);
    r.finish().unwrap();
}

#[test]
fn a_map_with_symbols_is_refused_not_misread() {
    let item = ItemRecord::fresh_map(60, 1, &MapTail { map_id: "A".into() });
    let mut bytes = item.into_bytes();
    let last = bytes.len() - 1;
    bytes[last] = 1; // one symbol: a layout this reader does not model
    assert_eq!(ItemRecord::from_bytes(bytes).unwrap().map(), None);
}

#[test]
fn a_default_weapon_writes_an_empty_flag_word_and_nothing_else() {
    let item = ItemRecord::fresh_weapon(70, 1, &WeaponTail::default());
    assert_eq!(tail_of(&item), [0, 0, 0, 0]);
    assert_eq!(item.weapon(), Some(WeaponTail::default()));
}

#[test]
fn a_field_equal_to_the_class_default_is_not_written_and_one_that_differs_is() {
    // `MaxDamage = 1.5` is the class default: the same bytes as omitting the key.
    let stated = WeaponTail {
        max_damage: 1.5,
        ..WeaponTail::default()
    };
    assert_eq!(bytes_of(|out| stated.write(out)), [0, 0, 0, 0]);
    // 0.8 is not: flag 8 (minDamage), then the f32.
    let strong = WeaponTail {
        min_damage: 0.8,
        ..WeaponTail::default()
    };
    let bytes = bytes_of(|out| strong.write(out));
    assert_eq!(&bytes[..4], weapon_flag::MIN_DAMAGE.to_be_bytes());
    assert_eq!(&bytes[4..], 0.8f32.to_be_bytes());
    // Payloads follow in row order whatever order the fields are set in.
    let many = WeaponTail {
        max_sight_range: 9.0,
        recoil_delay: 10,
        clip_size: 6,
        max_range: 1.2,
        ..WeaponTail::default()
    };
    let bytes = bytes_of(|out| many.write(out));
    assert_eq!(
        u32::from_be_bytes(bytes[..4].try_into().unwrap()),
        weapon_flag::MAX_RANGE
            | weapon_flag::CLIP_SIZE
            | weapon_flag::RECOIL_DELAY
            | weapon_flag::MAX_SIGHT_RANGE
    );
    assert_eq!(bytes.len(), 4 + 4 * 4);
    assert_eq!(&bytes[4..8], 1.2f32.to_be_bytes());
    assert_eq!(&bytes[8..12], 6i32.to_be_bytes());
    assert_eq!(&bytes[12..16], 10i32.to_be_bytes());
    assert_eq!(&bytes[16..20], 9.0f32.to_be_bytes());
}

#[test]
fn the_cyclic_rate_is_a_test_against_zero_and_the_three_state_bits_carry_no_payload() {
    let zero = WeaponTail {
        cyclic_rate_multiplier: 0.0,
        ..WeaponTail::default()
    };
    assert_eq!(bytes_of(|out| zero.write(out)), [0, 0, 0, 0]);
    let rate = WeaponTail {
        cyclic_rate_multiplier: 1.5,
        ..WeaponTail::default()
    };
    assert_eq!(bytes_of(|out| rate.write(out)).len(), 4 + 4);
    for (tail, flag) in [
        (
            WeaponTail {
                contains_clip: true,
                ..WeaponTail::default()
            },
            weapon_flag::CONTAINS_CLIP,
        ),
        (
            WeaponTail {
                round_chambered: true,
                ..WeaponTail::default()
            },
            weapon_flag::ROUND_CHAMBERED,
        ),
        (
            WeaponTail {
                is_jammed: true,
                ..WeaponTail::default()
            },
            weapon_flag::IS_JAMMED,
        ),
    ] {
        let bytes = bytes_of(|out| tail.write(out));
        assert_eq!(bytes, flag.to_be_bytes(), "the bit is the whole field");
        let mut reader = Reader::new(&bytes);
        assert_eq!(WeaponTail::read(&mut reader).unwrap(), tail);
        reader.finish().unwrap();
    }
    assert_eq!(
        [
            weapon_flag::CONTAINS_CLIP,
            weapon_flag::ROUND_CHAMBERED,
            weapon_flag::IS_JAMMED
        ],
        [524_288, 1_048_576, 2_097_152]
    );
}

#[test]
fn an_attachment_list_is_a_count_then_complete_items_and_a_fresh_weapon_has_none() {
    let part = ItemRecord::fresh_drainable(80, 5, 32);
    let weapon = WeaponTail {
        attachments: vec![part.clone(), ItemRecord::fresh_drainable(81, 6, 32)],
        fire_mode: Some("Single".to_owned()),
        ..WeaponTail::default()
    };
    let bytes = bytes_of(|out| weapon.write(out));
    let bits = u32::from_be_bytes(bytes[..4].try_into().unwrap());
    assert_eq!(bits, weapon_flag::ATTACHMENTS | weapon_flag::FIRE_MODE);
    // Flag word, `i8` count, the two parts whole, then the fire mode string.
    assert_eq!(bytes[4], 2);
    assert_eq!(&bytes[5..5 + part.as_bytes().len()], part.as_bytes());
    assert_eq!(
        bytes.len(),
        4 + 1 + 2 * part.as_bytes().len() + 2 + "Single".len()
    );
    // A reader that stopped after the count would take the next field for a part:
    // this one finds where each part ends, then reads the fire mode.
    let mut reader = Reader::new(&bytes);
    let back = WeaponTail::read(&mut reader).unwrap();
    reader.finish().unwrap();
    assert_eq!(back, weapon);
    // A fresh weapon mounts nothing, so its flag is clear.
    let bytes = bytes_of(|out| WeaponTail::default().write(out));
    assert_eq!(
        u32::from_be_bytes(bytes[..4].try_into().unwrap()) & weapon_flag::ATTACHMENTS,
        0
    );
}

#[test]
fn a_moveable_without_a_light_is_its_sprite_and_a_zero() {
    let tail = MoveableTail {
        world_sprite: "furniture_01_0".to_owned(),
        light: None,
    };
    let item = ItemRecord::fresh_moveable(90, 1, Some(4.5), &tail);
    assert_eq!(tail_of(&item).len(), 2 + "furniture_01_0".len() + 1);
    assert_eq!(item.moveable(), Some(tail));
    // The weight goes through the base body (flag 128), as 4.5 and not as a tenth.
    assert_eq!(item.base_fields().unwrap().weight, Some(4.5));
    assert_eq!(bits_of(&item) & 128, 128);
}

#[test]
fn a_moveable_with_no_custom_weight_leaves_the_base_weight_flag_clear() {
    let tail = MoveableTail {
        world_sprite: String::new(),
        light: None,
    };
    let item = ItemRecord::fresh_moveable(90, 1, None, &tail);
    assert_eq!(item.base_fields().unwrap().weight, None);
    assert_eq!(bits_of(&item) & 128, 0);
    assert_eq!(item.moveable(), Some(tail));
}

#[test]
fn a_light_block_is_written_in_full_with_the_default_bulb() {
    let tail = MoveableTail {
        world_sprite: "lamp_0".to_owned(),
        light: Some(LightBlock::fresh()),
    };
    let bytes = bytes_of(|out| tail.write(out));
    // Sprite, isLight, useBattery, hasBattery, bulb flag, bulb, five floats.
    let expected = (2 + "lamp_0".len()) + 1 + 1 + 1 + 1 + (2 + "Base.LightBulb".len()) + 5 * 4;
    assert_eq!(bytes.len(), expected);
    let mut reader = Reader::new(&bytes);
    let back = MoveableTail::read(&mut reader).unwrap();
    reader.finish().unwrap();
    assert_eq!(back, tail);
    assert_eq!(back.light.unwrap().delta, 2.5e-4);
}

fn device() -> DeviceData {
    DeviceData {
        device_name: "Radio".to_owned(),
        two_way: false,
        transmit_range: 1000,
        mic_range: 5,
        mic_is_muted: false,
        base_volume_range: 15.0,
        device_volume: 1.0,
        is_portable: true,
        is_television: false,
        is_high_tier: false,
        is_turned_on: false,
        channel: 91_200,
        min_channel_range: 88_000,
        max_channel_range: 108_000,
        is_battery_powered: true,
        has_battery: true,
        power_delta: 1.0,
        use_delta: 0.031_25,
        headphone_type: -1,
        presets: Some(DevicePresets {
            max_presets: 10,
            entries: vec![("A".to_owned(), 91_200), ("Bb".to_owned(), 95_000)],
        }),
        media_index: -1,
        media_type: 0xff,
        media_item: None,
        no_transmit: false,
    }
}

#[test]
fn device_data_is_twenty_seven_rows_and_its_length_is_their_sum() {
    let data = device();
    let bytes = bytes_of(|out| data.write(out));
    let rows: [usize; 27] = [
        2 + "Radio".len(),                 // 1 deviceName
        1,                                 // 2 twoWay
        4,                                 // 3 transmitRange
        4,                                 // 4 micRange
        1,                                 // 5 micIsMuted
        4,                                 // 6 baseVolumeRange
        4,                                 // 7 deviceVolume
        1,                                 // 8 isPortable
        1,                                 // 9 isTelevision
        1,                                 // 10 isHighTier
        1,                                 // 11 isTurnedOn
        4,                                 // 12 channel
        4,                                 // 13 minChannelRange
        4,                                 // 14 maxChannelRange
        1,                                 // 15 isBatteryPowered
        1,                                 // 16 hasBattery
        4,                                 // 17 powerDelta
        4,                                 // 18 useDelta
        4,                                 // 19 headphoneType
        1,                                 // 20 the presets flag
        4 + 4 + (2 + 1 + 4) + (2 + 2 + 4), // 21 presets: max, count, two entries
        0,                                 // 22 the else branch, not taken
        2,                                 // 23 mediaIndex
        1,                                 // 24 mediaType
        1,                                 // 25 media item flag
        0,                                 // 26 the media path, absent
        1,                                 // 27 noTransmit
    ];
    assert_eq!(bytes.len(), rows.iter().sum::<usize>());
    let mut reader = Reader::new(&bytes);
    assert_eq!(DeviceData::read(&mut reader).unwrap(), data);
    reader.finish().unwrap();
}

#[test]
fn a_radio_with_no_presets_still_writes_the_flag_that_says_so() {
    let mut data = device();
    data.presets = None;
    let with = bytes_of(|out| device().write(out)).len();
    let without = bytes_of(|out| data.write(out)).len();
    // Row 20 is `1` and the presets, or `0` and nothing.
    assert_eq!(with - without, 4 + 4 + (2 + 1 + 4) + (2 + 2 + 4));
    let radio = RadioTail {
        moveable: MoveableTail {
            world_sprite: "radio_0".to_owned(),
            light: None,
        },
        device: Some(data),
    };
    let item = ItemRecord::fresh_radio(95, 2, Some(1.0), &radio);
    assert_eq!(item.radio(), Some(radio));
}

#[test]
fn a_bag_writes_its_reduction_as_an_i32_between_the_id_and_the_container() {
    let tail = BagTail {
        container_id: 77,
        weight_reduction: 40,
        contents: ItemContainerData::new("Base.Bag_DuffelBag", 25),
    };
    let item = ItemRecord::fresh_bag(100, 3, &tail);
    // The script's capacity is the item's too: header flag 32 and an f32 of 25.
    assert_eq!(item.as_bytes()[7] & 32, 32);
    assert_eq!(item.base_fields().unwrap().item_capacity, Some(25.0));
    let at = item.tail_offset().unwrap();
    assert_eq!(&item.as_bytes()[at..at + 4], 77i32.to_be_bytes());
    assert_eq!(&item.as_bytes()[at + 4..at + 8], 40i32.to_be_bytes());
    assert_eq!(item.bag(), Some(tail));
}
