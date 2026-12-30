//! Window sheets are separate IsoCurtain objects. Retain the identity of
//! both the target and the material while the native timed action runs.
use super::*;
use nec_proto::timed_action::ObjectRef;
use nec_world::ObjectClass;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::game) struct Sheet {
    target: ObjectRef,
    legacy: usize,
    at: At,
    operation: Operation,
}
#[derive(Clone, Copy, Debug, PartialEq)]
enum Operation {
    Hang {
        // A replaced thumpable can reuse the same square, slot and orientation.
        frame_id: Option<i32>,
        item: i32,
        open_sprite: i32,
        closed_sprite: i32,
        north: bool,
    },
    Door {
        item: Option<i32>,
        before: u8,
        after: u8,
    },
    RemoveAuthored,
    RemoveHung {
        slot: usize,
        id: i32,
    },
}

impl Game {
    fn sheet_item(&mut self, actor: i16) -> Result<i32, &'static str> {
        let reg = self
            .inventory
            .catalog()
            .lookup("Base.Sheet")
            .ok_or("unknown sheet")?;
        let item = self
            .inventory
            .items_in(&ContainerId::PlayerInventory { player: actor })
            .map_err(|_| "missing inventory")?
            .into_iter()
            .find(|r| r.registry_id() == reg)
            .ok_or("missing sheet")?
            .id();

        Ok(item)
    }

    pub(in crate::game) fn door_sheet_flags(&self, target: ObjectRef) -> u8 {
        if !matches!(self.object_of(&target), Some(ObjectClass::Door(_))) {
            return 0;
        }
        nec_game::object_state::door_sheet(
            self.inventory.store(),
            (target.x, target.y, target.z.into()),
            target.index,
        )
    }

    fn set_door_sheet(
        &mut self,
        target: ObjectRef,
        before: u8,
        after: u8,
        edits: &[ItemEdit],
        mut writes: Vec<StoreWrite>,
    ) -> Result<(), Reject> {
        let Some(ObjectClass::Door(d)) = self.object_of(&target) else {
            return Err(Reject::Unsupported("missing door"));
        };
        let at = (target.x, target.y, target.z.into());
        let state = self.door_state(at, target.index, &d);
        let health =
            nec_game::object_state::door_health_of(self.inventory.store(), at, target.index)
                .unwrap_or(d.health);
        writes.push(nec_game::object_state::door_with_sheet(
            at,
            target.index,
            state,
            Some(health),
            after | (nec_game::object_state::door_flags(self.inventory.store(), at, target.index) & !7),
        ));
        self.inventory.apply_item_edits(edits, writes)?;
        self.announce_m8_square(
            at,
            PacketType::ObjectChange,
            nec_proto::inventory::encode_door_sheet_change(at, target.index, before, after),
        );
        Ok(())
    }

    pub(in crate::game) fn toggle_door_sheet(&mut self, target: ObjectRef) -> Result<(), Reject> {
        let before = self.door_sheet_flags(target);
        if before & 1 == 0 {
            return Err(Reject::Unsupported("no door sheet"));
        }
        self.set_door_sheet(target, before, before ^ 2, &[], vec![])
    }

    pub(in crate::game) fn hung_sheet(&self, target: ObjectRef) -> Option<(usize, i32)> {
        let at = (target.x, target.y, target.z.into());
        let slot = self.site(at)?.dynamic_slot(usize::try_from(target.index).ok()?)?;
        let row = self.object_rows(at).get(slot)?;
        matches!(row.form, Form::Sheet { .. }).then_some((slot, row.id))
    }

    pub(in crate::game) fn toggle_hung_sheet(&mut self, at: At, slot: usize) -> Result<u8, Reject> {
        let mut rows = self.objects_on_site(at);
        let Form::Sheet { open, .. } = &mut rows[slot].form else {
            return Err(Reject::Unsupported("missing sheet"));
        };
        *open = !*open;
        let state = u8::from(*open);
        self.commit_topology(at, rows, &[], vec![])
            .map_err(Reject::Unsupported)?;
        Ok(state)
    }

    pub(in crate::game) fn prepare_sheet(
        &mut self,
        actor: i16,
        target: ObjectRef,
        hang: bool,
    ) -> Result<Sheet, &'static str> {
        let base = (target.x, target.y, i32::from(target.z));
        if !self.near_site(actor, base, 2.)
            || !self.house_interaction_allowed(actor, target.x, target.y)
        {
            return Err("unavailable window");
        }
        let site = self.site(base).ok_or("missing square")?;
        let index = usize::try_from(target.index).map_err(|_| "invalid index")?;
        let legacy = site.legacy_object_index(index);
        if let Some(ObjectClass::Door(d)) = self.object_of(&target) {
            use nec_world::tiles::DoorEdge;
            let before = self.door_sheet_flags(target);
            if hang == (before & 1 != 0) {
                return Err("door sheet state changed");
            }
            let (item, after) = if hang {
                let tiles = self.map.as_ref().ok_or("missing map")?.tiles();
                if d.kind != nec_world::DoorKind::Plain
                    || !tiles.vision(d.closed_sprite).door_transparent
                    || tiles
                        .door_sound(d.closed_sprite)
                        .eq_ignore_ascii_case("SlidingGlassDoor")
                {
                    return Err("door cannot take a sheet");
                }
                let &(x, y, _) = self.positions.get(&actor).ok_or("missing player")?;
                let (x, y) = (x.floor() as i32, y.floor() as i32);
                let open = self.door_state(base, target.index, &d).0;
                let inside = match tiles.door_leaf_edge(
                    if open { d.open_sprite } else { d.closed_sprite },
                    d.north,
                    open,
                ) {
                    DoorEdge::North => d.north == (y >= base.1),
                    DoorEdge::South => y > base.1,
                    DoorEdge::West => d.north == (x < base.0),
                    DoorEdge::East => x > base.0,
                };
                (
                    Some(self.sheet_item(actor)?),
                    3 | if inside { 4 } else { 0 },
                )
            } else {
                (None, 0)
            };
            return Ok(Sheet {
                target,
                legacy,
                at: base,
                operation: Operation::Door {
                    item,
                    before,
                    after,
                },
            });
        }
        if !hang {
            self.check_curtain(actor, target)?;
            let operation = if let Some((slot, id)) = self.hung_sheet(target) {
                Operation::RemoveHung { slot, id }
            } else {
                Operation::RemoveAuthored
            };
            return Ok(Sheet {
                target,
                legacy,
                at: base,
                operation,
            });
        }
        let (north, frame_id) = match self.object_of(&target) {
            Some(ObjectClass::Window(w)) => (w.north, None),
            Some(ObjectClass::WindowFrame { north, .. }) => (north, None),
            _ => {
                let (_, row) = self.dynamic_object(base, i32::from(target.index))
                    .ok_or("missing window")?;
                match row.form {
                    Form::Thumpable { north, .. } if row.is_built_window_frame() => {
                        (north, Some(row.id))
                    }
                    _ => return Err("not a window frame"),
                }
            }
        };
        let &(px, py, _) = self.positions.get(&actor).ok_or("missing player")?;
        let opposite = (
            base.0 - i32::from(!north),
            base.1 - i32::from(north),
            base.2,
        );
        let other = if north {
            py < base.1 as f32
        } else {
            px < base.0 as f32
        };
        let at = if other { opposite } else { base };
        if !self.house_interaction_allowed(actor, at.0, at.1) || !self.near_site(actor, at, 2.) {
            return Err("protected sheet square");
        }
        let tiles = self.map.as_ref().ok_or("missing map")?.tiles();
        // IsoWindow.HasCurtains looks for W/E or N/S on opposite squares.
        let side = 2 * i32::from(north);
        for (square, dir) in [(base, side), (opposite, side + 1)] {
            let Some(s) = self.site(square) else { continue };
            if s.sprites
                .iter()
                .copied()
                .chain(self.object_rows(square).iter().map(|r| r.sprite))
                .any(|id| {
                    matches!(tiles.class_of(id), Some(ObjectClass::Curtain { .. }))
                        // Stock curtain sets use W/E/N/S in each group of four.
                        // Both tile ID layouts keep the tile index in the low bits.
                        && id.rem_euclid(4) == dir
                })
            {
                return Err("curtain already present");
            }
        }
        let n = 20 + side + i32::from(other);
        let sprite = |n: i32| {
            tiles
                .sprite_id(&format!("fixtures_windows_curtains_01_{n}"))
                .ok_or("sheet sprite unavailable")
        };
        let (open_sprite, closed_sprite) = (sprite(n)?, sprite(n - 4)?);
        let item = self.sheet_item(actor)?;
        Ok(Sheet {
            target,
            legacy,
            at,
            operation: Operation::Hang {
                frame_id,
                item,
                open_sprite,
                closed_sprite,
                north,
            },
        })
    }

    pub(in crate::game) fn finish_sheet(&mut self, actor: i16, job: Sheet) -> Result<(), Reject> {
        let Sheet {
            target,
            legacy,
            at,
            operation,
        } = job;
        if self
            .prepare_sheet(
                actor,
                target,
                matches!(
                    operation,
                    Operation::Hang { .. } | Operation::Door { item: Some(_), .. }
                ),
            )
            .map_err(Reject::Unsupported)?
            != job
        {
            return Err(Reject::Unsupported("sheet target changed"));
        }
        let container = ContainerId::PlayerInventory { player: actor };
        let edit = if let Operation::Hang { item, .. }
        | Operation::Door {
            item: Some(item), ..
        } = operation
        {
            ItemEdit {
                container,
                remove: Some(item),
                insert: None,
            }
        } else {
            let reg = self
                .inventory
                .catalog()
                .lookup("Base.Sheet")
                .ok_or(Reject::Unsupported("unknown sheet"))?;
            let id = self.inventory.allocate_container_id();
            let item = self
                .inventory
                .build_item(reg, id)
                .ok_or(Reject::Unsupported("invalid sheet"))?;
            ItemEdit {
                container,
                remove: None,
                insert: Some(item),
            }
        };
        let edits = vec![edit];
        let hands = self.hands_after_edits(actor, &edits);
        let mut writes = vec![];
        if self.hands.get(&actor).copied().unwrap_or((-1, -1)) != hands {
            let body = self
                .bodies
                .get(&actor)
                .ok_or(Reject::Unsupported("missing player"))?;
            writes.push(
                self.profile_write_with_hands(actor, body, hands)
                    .ok_or(Reject::Unsupported("missing profile"))?,
            );
        }
        match operation {
            Operation::Door { before, after, .. } => {
                self.set_door_sheet(target, before, after, &edits, writes)?
            }
            Operation::Hang {
                open_sprite,
                closed_sprite,
                north,
                ..
            } => {
                let mut rows = self.objects_on_site(at);
                let index = self
                    .site(at)
                    .ok_or(Reject::Unsupported("missing curtain square"))?
                    .dynamic_index(rows.len());
                i8::try_from(index)
                    .map_err(|_| Reject::Unsupported("curtain index out of range"))?;
                let row = Object {
                    id: self
                        .next_object_id()
                        .ok_or(Reject::Unsupported("object IDs exhausted"))?,
                    name: "Curtain".into(),
                    sprite: open_sprite,
                    health: 100,
                    max_health: 100,
                    form: Form::Sheet {
                        open: true,
                        north,
                        closed_sprite,
                    },
                };
                rows.push(row.clone());
                self.commit_topology(at, rows, &edits, writes)
                    .map_err(Reject::Unsupported)?;
                self.tell_topology_added(at, index, &row);
            }
            Operation::RemoveHung { slot, .. } => {
                let mut rows = self.objects_on_site(at);
                rows.remove(slot);
                self.commit_topology(at, rows, &edits, vec![])
                    .map_err(Reject::Unsupported)?;
                self.tell_topology_removed(at, target.index as usize);
            }
            Operation::RemoveAuthored => {
                self.commit_authored_object_removal(
                    at,
                    target.index,
                    legacy,
                    &[],
                    edits.clone(),
                    None,
                )?;
                self.tell_topology_removed(at, target.index as usize);
            }
        }
        self.publish_item_edits(actor, edits);
        self.publish_edited_hands(actor, hands);
        self.sync_carry_change(actor);
        Ok(())
    }
}

#[test]
fn rosewood_curtain_is_replaced_once_and_retains_its_pose() {
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let (store, fail) =
        nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
    let mut game = Game::new(data.inventory(store, 82));
    game.set_world(data.world.clone());
    game.load_topology(None).unwrap();
    game.prepare_character(1, "sheet", 0, &[], &[], &[])
        .unwrap();
    game.player_ready(1, (10639.5, 10265.5, 0.0));
    let inv = ContainerId::PlayerInventory { player: 1 };
    let c = ObjectRef {
        x: 10639,
        y: 10265,
        z: 0,
        index: 4,
    };
    let w = ObjectRef {
        x: 10640,
        index: 2,
        ..c
    };
    let count = |g: &mut Game| {
        let reg = g.inventory.catalog().lookup("Base.Sheet").unwrap();
        g.inventory
            .items_in(&inv)
            .unwrap()
            .iter()
            .filter(|r| r.registry_id() == reg)
            .count()
    };
    assert!(game.prepare_sheet(1, w, true).is_err());
    let remove = game.prepare_sheet(1, c, false).unwrap();
    fail();
    assert!(game.finish_sheet(1, remove).is_err());
    assert_eq!(count(&mut game), 0);
    game.finish_sheet(1, remove).unwrap();
    assert_eq!(count(&mut game), 1);
    assert!(game.finish_sheet(1, remove).is_err());
    let add = game.prepare_sheet(1, w, true).unwrap();
    fail();
    assert!(game.finish_sheet(1, add).is_err());
    assert_eq!(count(&mut game), 1);
    game.finish_sheet(1, add).unwrap();
    assert_eq!(count(&mut game), 0);
    assert!(game.finish_sheet(1, remove).is_err());
    game.toggle_curtain(1, c).unwrap();
    let at = (10639, 10265, 0);
    let obj = &game.object_rows(at)[0];
    assert_eq!(
        Some(obj.visible_sprite()),
        data.world
            .tiles()
            .sprite_id("fixtures_windows_curtains_01_17")
    );
    game.prepare_character(2, "witness", 0, &[], &[], &[]).unwrap();
    assert!(game.player_ready(2, (10639.5, 10265.5, 0.0)));
    let take = game.prepare_sheet(1, c, false).unwrap();
    let competing = game.prepare_sheet(2, c, false).unwrap();
    game.positions.insert(1, (10600.5, 10265.5, 0.));
    assert!(game.finish_sheet(1, take).is_err());
    game.positions.insert(1, (10639.5, 10265.5, 0.));
    game.finish_sheet(1, take).unwrap();
    assert_eq!(count(&mut game), 1);
    assert!(game.finish_sheet(2, competing).is_err());
    let again = game.prepare_sheet(1, w, true).unwrap();
    game.finish_sheet(1, again).unwrap();
    assert!(game.finish_sheet(1, take).is_err());
    // Reusing the same object index must not let a late completion take the replacement.
    assert!(game.finish_sheet(2, competing).is_err());
    assert_eq!(count(&mut game), 0);
    let reg = game.inventory.catalog().lookup("Base.Sheet").unwrap();
    let other = ContainerId::PlayerInventory { player: 2 };
    assert!(!game.inventory.items_in(&other).unwrap().iter().any(|r| r.registry_id() == reg));
    assert!(game.prepare_sheet(2, c, false).is_ok());
}

#[test]
fn built_window_sheets_follow_the_edge_and_reject_a_replaced_frame() {
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 82));
    game.set_world(data.world.clone());
    game.load_topology(None).unwrap();
    game.prepare_character(1, "builder", 0, &[], &[], &[]).unwrap();
    game.player_ready(1, (10760.5, 9426.5, 0.0));
    let inv = ContainerId::PlayerInventory { player: 1 };
    let reg = game.inventory.catalog().lookup("Base.Sheet").unwrap();
    let sheet = game.inventory.build_item(reg, 1234).unwrap();
    game.inventory.insert_item(&inv, sheet).unwrap();
    let spare = game.inventory.build_item(reg, 1235).unwrap();
    game.inventory.insert_item(&inv, spare).unwrap();
    let base = (10760, 9426, 0);
    let target = ObjectRef { x: base.0, y: base.1, z: 0, index: 1 };
    let tiles = data.world.tiles();
    for (name, sheet, west) in [
        ("WoodenWindowFrameLvl1", "walls_exterior_wooden_01", 52),
        ("WoodenWindowFrameLvl2", "walls_exterior_wooden_01", 48),
        ("WoodenWindowFrameLvl3", "walls_exterior_wooden_01", 32),
        ("BrickWindowFrameLvl1", "walls_exterior_house_01", 28),
        ("BrickWindowFrameLvl2", "walls_exterior_house_01", 12),
        ("LogWindowFrameLvl1", "walls_logs", 48),
        ("StoneWindowFrame", "walls_logs", 104),
        ("MetalWindowFrameLvl1", "constructedobjects_01", 72),
        ("MetalWindowFrameLvl2", "constructedobjects_01", 56),
    ] {
        for north in [false, true] {
            let suffix = west + i32::from(north);
            let mut frame = Object {
                id: game.next_object_id().unwrap(),
                name: name.into(),
                sprite: tiles.sprite_id(&format!("{sheet}_{suffix}")).unwrap(),
                health: 450, max_health: 450,
                form: Form::Thumpable {
                    materials: Default::default(),
                    north, frame: false, door: false, open: false, open_sprite: None,
                    lock_key: -1, lock_code: 0, padlocked: false, entity_build: None, finish: None, container: false,
                },
            };
            game.commit_topology(base, vec![frame.clone()], &[], vec![]).unwrap();
            game.positions.insert(1, (10760.5, 9426.5, 0.0));
            let stale = game.prepare_sheet(1, target, true).unwrap();
            frame.id = game.next_object_id().unwrap();
            game.commit_topology(base, vec![frame.clone()], &[], vec![]).unwrap();
            assert!(game.finish_sheet(1, stale).is_err());
            for other in [false, true] {
                let x = base.0 - i32::from(other && !north);
                let y = base.1 - i32::from(other && north);
                game.positions.insert(1, (x as f32 + 0.5, y as f32 + 0.5, 0.0));
                let add = game.prepare_sheet(1, target, true).unwrap();
                game.finish_sheet(1, add).unwrap();
                assert_eq!(game.prepare_sheet(1, target, true).unwrap_err(), "curtain already present");
                let at = (x, y, 0);
                let rows = game.object_rows(at);
                let number = 20 + i32::from(north) * 2 + i32::from(other);
                assert_eq!(
                    Some(rows.last().unwrap().sprite),
                    tiles.sprite_id(&format!("fixtures_windows_curtains_01_{number}"))
                );
                let index = (game.site(at).unwrap().sprites.len() + rows.len() - 1) as i16;
                let curtain = ObjectRef { x, y, z: 0, index };
                let take = game.prepare_sheet(1, curtain, false).unwrap();
                game.finish_sheet(1, take).unwrap();
                assert_eq!(game.object_rows(base)[0].id, frame.id);
            }
        }
    }
}

#[test]
fn door_sheet_retains_lock_health_and_inside_flag() {
    use nec_game::object_state;
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let (store, fail) =
        nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
    let mut game = Game::new(data.inventory(store, 82));
    game.set_world(data.world.clone());
    game.load_topology(None).unwrap();
    game.prepare_character(1, "sheet", 0, &[], &[], &[])
        .unwrap();
    game.player_ready(1, (10637.5, 10264.5, 0.0));
    let inv = ContainerId::PlayerInventory { player: 1 };
    let d = ObjectRef {
        x: 10637,
        y: 10264,
        z: 0,
        index: 3,
    };
    let at = (d.x, d.y, 0);
    let status = (false, true, true, 234);
    object_state::set_door_status(game.inventory.store_mut(), at, d.index, status, Some(452))
        .unwrap();
    assert!(game.prepare_sheet(1, d, true).is_err());
    let reg = game.inventory.catalog().lookup("Base.Sheet").unwrap();
    let id = game.inventory.allocate_container_id();
    let item = game.inventory.build_item(reg, id).unwrap();
    game.inventory.insert_item(&inv, item).unwrap();
    let add = game.prepare_sheet(1, d, true).unwrap();
    fail();
    assert!(game.finish_sheet(1, add).is_err());
    assert_eq!(game.door_sheet_flags(d), 0);
    game.finish_sheet(1, add).unwrap();
    assert_eq!(game.door_sheet_flags(d), 7);
    assert!(game.finish_sheet(1, add).is_err());
    game.toggle_curtain(1, d).unwrap();
    assert_eq!(game.door_sheet_flags(d), 5);
    assert_eq!(
        object_state::door_of(game.inventory.store(), at, d.index),
        Some(status)
    );
    assert_eq!(
        object_state::door_health_of(game.inventory.store(), at, d.index),
        Some(452)
    );
    object_state::set_door_status(game.inventory.store_mut(), at, d.index, status, Some(441))
        .unwrap();
    assert_eq!(game.door_sheet_flags(d), 5);
    let remove = game.prepare_sheet(1, d, false).unwrap();
    game.finish_sheet(1, remove).unwrap();
    assert_eq!(game.door_sheet_flags(d), 0);
    assert!(game.finish_sheet(1, remove).is_err());
    assert_eq!(
        game.inventory
            .items_in(&inv)
            .unwrap()
            .iter()
            .filter(|r| r.registry_id() == reg)
            .count(),
        1
    );
    game.positions.insert(1, (10637.5, 10263.5, 0.0));
    let outside = game.prepare_sheet(1, d, true).unwrap();
    game.finish_sheet(1, outside).unwrap();
    assert_eq!(game.door_sheet_flags(d), 3);
    assert!(game.break_authored_door(
        at,
        d.index,
        234,
        data.world
            .tiles()
            .sprite_id("fixtures_doors_01_45")
            .unwrap(),
        |_| {}
    ));
    let drops = game.inventory.floor_items_in_chunk(at.0 / 8, at.1 / 8);
    assert_eq!(
        drops
            .iter()
            .flat_map(|(_, items)| items)
            .filter(|r| r.record.registry_id() == reg)
            .count(),
        1
    );
}
