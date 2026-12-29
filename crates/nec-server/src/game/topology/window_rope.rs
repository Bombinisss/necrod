//! Native window escape ropes. IsoWindow counts one material per level,
//! including the landing. The extra sill sprite costs no material.
use super::*;
use nec_proto::map_object::CLASS_OBJECT;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) struct WindowRope {
    at: At,
    authored: usize,
    prefer_sheet: Option<bool>,
}

impl Object {
    pub(super) fn is_window_rope(&self) -> bool {
        matches!(
            self.form,
            Form::Fixture {
                class: CLASS_OBJECT,
                header: 0x44,
                ..
            }
        ) && matches!(self.name.as_str(), "SheetRope" | "Rope")
    }

    fn rope(id: i32, sprite: i32, name: &str) -> Self {
        // IsoObject.save: explicit name, then the short extended header
        // carrying the sheetRope flag and its float health.
        let mut body = vec![8];
        put_utf(&mut body, name);
        put_i16(&mut body, 64);
        body.extend_from_slice(&100f32.to_be_bytes());
        Self {
            id,
            sprite,
            name: name.into(),
            health: 100,
            max_health: 100,
            form: Form::Fixture {
                class: CLASS_OBJECT,
                special: false,
                header: 0x44,
                body,
            },
        }
    }
}

struct Plan {
    pieces: Vec<(At, i32)>,
    material: &'static str,
    count: usize,
    edits: Vec<ItemEdit>,
}

impl Game {
    pub(in crate::game) fn prepare_window_rope(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<WindowRope, &'static str> {
        let args =
            timed_action::arguments(&request.arguments).map_err(|_| "invalid rope arguments")?;
        let Some(Argument::Object(window)) = Argument::named(&args, "window") else {
            return Err("missing rope window");
        };
        let at = (window.x, window.y, i32::from(window.z));
        let site = self.site(at).ok_or("missing rope square")?;
        let index = usize::try_from(window.index).map_err(|_| "invalid window index")?;
        if index >= site.sprites.len() {
            return Err("missing window");
        }
        let job = WindowRope {
            at,
            authored: site.legacy_object_index(index),
            prefer_sheet: (request.kind == "ISAddSheetRope").then(|| {
                Argument::named(&args, "sheetRope")
                    .and_then(Argument::boolean)
                    .unwrap_or(false)
            }),
        };
        self.window_rope_plan(actor, job)?;
        Ok(job)
    }

    fn window_rope_plan(&mut self, actor: i16, job: WindowRope) -> Result<Plan, &'static str> {
        let at = job.at;
        if self.dead.contains(&actor)
            || !self.near_site(actor, at, 2.75)
            || !self.house_interaction_allowed(actor, at.0, at.1)
        {
            return Err("window is out of reach or protected");
        }
        let site = self.site(at).ok_or("missing window square")?;
        let index = site
            .live_object_index(job.authored)
            .and_then(|i| i16::try_from(i).ok())
            .ok_or("window removed")?;
        let Some(nec_world::ObjectClass::Window(tile)) =
            self.inventory.object_class_at(at.0, at.1, at.2, index)
        else {
            return Err("not a window");
        };
        let north = tile.north;
        if job.prefer_sheet.is_some() {
            let state = self.authored_window_state(at, index, tile.perma_locked);
            if !(state.open || state.destroyed || state.health <= 0)
                || self.aperture_is_barricaded(at, north)
                || self.authored_window_invincible(at, index, north)
            {
                return Err("window cannot be climbed through");
            }
        }
        let map = self.map.as_ref().ok_or("missing map")?;
        let tiles = map.tiles();
        let sprite = |n: i32| {
            tiles
                .sprite_id(&format!("crafted_01_{n}"))
                .ok_or("missing rope sprite")
        };
        let mut pieces = Vec::new();
        let mut top = at;
        let (head, lower) = match (tiles.has_floor(&site.sprites), north) {
            (true, true) => {
                pieces.push((at, sprite(4)?));
                top.1 -= 1;
                (5, 13)
            }
            (true, false) => {
                pieces.push((at, sprite(3)?));
                top.0 -= 1;
                (2, 10)
            }
            (false, true) => (1, 9),
            (false, false) => (0, 8),
        };
        let mut pos = top;
        let mut count = 0;
        let mut nail = true;
        let mut material = None;
        loop {
            let id = sprite(if count == 0 { head } else { lower })?;
            let rows = self.object_rows(pos);
            let stop = if job.prefer_sheet.is_some() {
                let ground = self.site(pos);
                let sprites = ground.as_ref().map_or(&[][..], |s| s.sprites.as_slice());
                let floor = tiles.has_floor(sprites);
                if (count == 0 && floor)
                    || tiles.blocks_sheet_rope(sprites)
                    || rows.iter().any(Object::is_window_rope)
                {
                    return Err("rope path blocked");
                }
                if count == 0 {
                    nail = !tiles.can_tie_sheet_rope(sprites);
                }
                floor
            } else {
                let Some(row) = rows.iter().find(|r| r.is_window_rope() && r.sprite == id) else {
                    if count == 0 {
                        return Err("no rope to remove");
                    }
                    break;
                };
                let name = if row.name == "Rope" {
                    "Rope"
                } else {
                    "SheetRope"
                };
                if material.replace(name).is_some_and(|prior| prior != name) {
                    return Err("rope material changed");
                }
                false
            };
            pieces.push((pos, id));
            count += 1;
            if stop {
                break;
            }
            if pos.2 <= -32 {
                return Err("rope has no landing");
            }
            pos.2 -= 1;
        }
        let mut edits = Vec::new();
        let container = ContainerId::PlayerInventory { player: actor };
        if let Some(sheet) = job.prefer_sheet {
            let items = self
                .inventory
                .items_in(&container)
                .map_err(|_| "missing rope inventory")?;
            let ids = |name: &str, n: usize| {
                let registry = self.inventory.catalog().lookup(&format!("Base.{name}"));
                items
                    .iter()
                    .filter(|item| Some(item.registry_id()) == registry)
                    .take(n)
                    .map(|item| item.id())
                    .collect::<Vec<_>>()
            };
            let order = if sheet {
                ["SheetRope", "Rope"]
            } else {
                ["Rope", "SheetRope"]
            };
            let (name, mut selected) = order
                .into_iter()
                .map(|name| (name, ids(name, count)))
                .find(|(_, v)| v.len() == count)
                .ok_or("insufficient rope")?;
            material = Some(name);
            if nail {
                selected.push(*ids("Nails", 1).first().ok_or("missing rope nail")?);
            }
            edits.extend(selected.into_iter().map(|id| ItemEdit {
                container: container.clone(),
                remove: Some(id),
                insert: None,
            }));
        }
        Ok(Plan {
            pieces,
            material: material.ok_or("missing rope material")?,
            count,
            edits,
        })
    }

    pub(in crate::game) fn finish_window_rope(
        &mut self,
        actor: i16,
        job: WindowRope,
    ) -> Result<(), Reject> {
        let Plan {
            pieces,
            material,
            count,
            mut edits,
        } = self
            .window_rope_plan(actor, job)
            .map_err(Reject::Unsupported)?;
        let mut squares = Vec::new();
        let mut changes = Vec::new();
        for (offset, (at, sprite)) in pieces.into_iter().enumerate() {
            let mut rows = self.objects_on_site(at);
            let base = self.site(at).map_or(0, |s| s.sprites.len());
            if job.prefer_sheet.is_some() {
                let id = self
                    .next_object_id()
                    .and_then(|v| v.checked_add(offset as i32))
                    .ok_or(Reject::Unsupported("object id exhausted"))?;
                let row = Object::rope(id, sprite, material);
                changes.push((at, base + rows.len(), Some(row.clone())));
                rows.push(row);
            } else {
                let local = rows
                    .iter()
                    .position(|o| o.is_window_rope() && o.sprite == sprite && o.name == material)
                    .ok_or(Reject::Unsupported("missing rope segment"))?;
                rows.remove(local);
                changes.push((at, base + local, None));
            }
            squares.push((at, rows));
        }
        if job.prefer_sheet.is_none() {
            let registry = self
                .inventory
                .catalog()
                .lookup(&format!("Base.{material}"))
                .ok_or(Reject::Unsupported("unknown rope item"))?;
            for _ in 0..count {
                let id = self.inventory.allocate_container_id();
                let item = self
                    .inventory
                    .build_item(registry, id)
                    .ok_or(Reject::Unsupported("invalid rope item"))?;
                edits.push(ItemEdit {
                    container: ContainerId::PlayerInventory { player: actor },
                    remove: None,
                    insert: Some(item),
                });
            }
        }
        let hands = self.hands_after_edits(actor, &edits);
        let mut extra = Vec::new();
        if self.hands.get(&actor).copied().unwrap_or((-1, -1)) != hands {
            let body = self
                .bodies
                .get(&actor)
                .ok_or(Reject::Unsupported("missing player"))?;
            extra.push(
                self.profile_write_with_hands(actor, body, hands)
                    .ok_or(Reject::Unsupported("missing player profile"))?,
            );
        }
        self.commit_topologies(squares, &edits, extra)
            .map_err(Reject::Unsupported)?;
        for (at, index, object) in changes {
            if let Some(row) = object {
                self.tell_topology_added(at, index, &row)
            } else {
                self.tell_topology_removed(at, index)
            }
        }
        self.publish_item_edits(actor, edits);
        self.publish_edited_hands(actor, hands);
        self.sync_carry_change(actor);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sheet_rope_sill_matches_stock_add_item_to_map() {
        let obj = Object::rope(7, 0x1803, "SheetRope");
        let chunk = nec_proto::chunk::terrain_chunk_classified(
            &[nec_proto::chunk::TerrainSquare {
                x: 0,
                y: 0,
                z: 0,
                sprites: &[obj.sprite],
            }],
            &[],
            &|_, _| obj.body(None),
        )
        .unwrap();
        assert!(nec_proto::chunk::map_object_classes(&chunk).is_some());
        assert_eq!(
            obj.body(None).to_remote(obj.sprite, (10744, 9412, 1), 5),
            vec![
                0x01, 0x00, 0x00, 0x00, 0x18, 0x03, 0x44, 0x08, 0x00, 0x09, 0x53, 0x68, 0x65, 0x65,
                0x74, 0x52, 0x6f, 0x70, 0x65, 0x00, 0x40, 0x42, 0xc8, 0x00, 0x00, 0x00, 0x00, 0x29,
                0xf8, 0x00, 0x00, 0x24, 0xc4, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x05, 0x00,
                0x00
            ]
        );
    }

    #[test]
    fn sheet_rope_rechecks_window_and_materials_and_cold_reopens() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let save = std::env::temp_dir().join(format!(
            "necrod-rope-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let open = || {
            let mut game = Game::new(
                data.inventory(Box::new(nec_persist::SqliteStore::open(&save).unwrap()), 82),
            );
            game.set_world(data.world.clone());
            game.load_topology(None).unwrap();
            game.prepare_character(1, "rope", 0, &[], &[], &[]).unwrap();
            game.player_ready(1, (10744.5, 9412.5, 1.0));
            game
        };
        let mut game = open();
        let at = (10744, 9412, 1);
        let site = game.site(at).unwrap();
        let index = (0..site.sprites.len())
            .find(|&i| {
                matches!(
                    game.inventory.object_class_at(at.0, at.1, at.2, i as i16),
                    Some(nec_world::ObjectClass::Window(_))
                )
            })
            .unwrap();
        let job = WindowRope {
            at,
            authored: site.legacy_object_index(index),
            prefer_sheet: Some(true),
        };
        let inv = ContainerId::PlayerInventory { player: 1 };
        let add = |game: &mut Game, name: &str| {
            let id = game.inventory.allocate_container_id();
            let registry = game.inventory.catalog().lookup(name).unwrap();
            let record = game.inventory.build_item(registry, id).unwrap();
            game.inventory.insert_item(&inv, record).unwrap();
        };
        add(&mut game, "Base.Hammer");
        add(&mut game, "Base.Nails");
        add(&mut game, "Base.Rope");
        assert!(game.finish_window_rope(1, job).is_err());
        let mut window = game.authored_window_state(at, index as i16, false);
        window.open = true;
        nec_game::object_state::set_window_sync(
            game.inventory.store_mut(),
            at,
            index as i16,
            &window,
        )
        .unwrap();
        assert!(game.finish_window_rope(1, job).is_err());
        add(&mut game, "Base.Rope");
        game.finish_window_rope(1, job).unwrap();
        assert_eq!(game.object_rows(at)[0].name, "Rope");
        assert_eq!(game.topology.hanging_sites.len(), 3);
        assert!(game.finish_window_rope(1, job).is_err());
        let left = game.inventory.items_in(&inv).unwrap().len();
        drop(game);
        let mut game = open();
        assert_eq!(game.topology.hanging_sites.len(), 3);
        let chunk = data.world.chunk(10743 / 8, 9412 / 8).unwrap();
        let rows = game.dynamic_chunk_objects(10743 / 8, 9412 / 8, &chunk);
        assert!(rows
            .iter()
            .any(|(pos, sprite, _)| pos.x == 7 && pos.y == 4 && pos.z == 1 && *sprite == 0x1802));
        let remove = WindowRope {
            prefer_sheet: None,
            ..job
        };
        game.finish_window_rope(1, remove).unwrap();
        assert!(game.finish_window_rope(1, remove).is_err());
        assert_eq!(game.inventory.items_in(&inv).unwrap().len(), left + 2);
        assert!(game.topology.hanging_sites.is_empty());
        drop(game);
        let game = open();
        assert!(game.topology.hanging_sites.is_empty());
        drop(game);
        std::fs::remove_file(save).unwrap();
    }
}
