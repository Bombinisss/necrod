//! Native wall finishes on authored squares and player-built structures.
use super::{
    topology::{At, Form},
    Game,
};
use nec_game::inventory::ItemEdit;
use nec_persist::{Key, StoreWrite};
use nec_proto::{
    chunk::{Paint, Paints},
    inventory::ContainerId,
    services::{put_f32, put_i32, put_utf},
    timed_action::{self, Argument, TimedRequest},
    PacketType,
};

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct WallFinish {
    pub plastered: bool,
    pub sign: Option<(u8, [f32; 3])>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Action {
    Paint,
    Sign(u8),
    Plaster,
    Wallpaper,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Job {
    at: At,
    index: i16,
    base: i32,
    pot: i32,
    paint: String,
    built: Option<i32>,
    action: Action,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Saved {
    x: u8,
    y: u8,
    z: i32,
    slot: usize,
    base: i32,
    sprite: i32,
    rgb: Option<[f32; 3]>,
    #[serde(default)]
    sign: Option<(u8, [f32; 3])>,
}

fn key(wx: i32, wy: i32) -> Key {
    Key::Meta(format!("m8:paint:{wx},{wy}"))
}

// CustomColorPacket.parse on 42.23 reads a signed byte even though the
// dedicated writer emits a full int. A full int shifts the index into the color.
fn tint_packet(at: At, index: i16, rgb: [f32; 3]) -> Vec<u8> {
    let mut out = Vec::with_capacity(29);
    put_i32(&mut out, at.0);
    put_i32(&mut out, at.1);
    out.push(at.2 as u8);
    put_i32(&mut out, index.into());
    for v in rgb.into_iter().chain([1.0]) {
        put_f32(&mut out, v);
    }
    out
}

impl Game {
    fn saved_paints(&self, key: &Key) -> Result<Vec<Saved>, &'static str> {
        match self.inventory.store().get(key) {
            Some(bytes) => serde_json::from_slice(&bytes).map_err(|_| "invalid paint record"),
            None => Ok(Vec::new()),
        }
    }
    pub(crate) fn chunk_paints(&self, wx: i32, wy: i32) -> Paints {
        self.saved_paints(&key(wx, wy))
            .unwrap_or_default()
            .into_iter()
            .map(|p| {
                let paint = if let Some((id, rgb)) = p.sign {
                    Paint::Sign(p.sprite, id, rgb)
                } else {
                    match p.rgb {
                        None => Paint::Sprite(p.sprite),
                        Some(rgb) => Paint::Tint(p.sprite, rgb),
                    }
                };
                ((p.x, p.y, p.z, p.slot, p.base), paint)
            })
            .collect()
    }
    pub(super) fn prepare_paint(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args = timed_action::arguments(&request.arguments).map_err(|_| "invalid paint args")?;
        let arg = |key| Argument::named(&args, key);
        let (action, object, supply, color) = match request.kind.as_str() {
            "ISPaintSignAction" => {
                let n = arg("sign")
                    .and_then(Argument::number)
                    .ok_or("missing sign")?;
                if !(32.0..=36.0).contains(&n) || n.fract() != 0.0 {
                    return Err("invalid wall sign");
                }
                (Action::Sign(n as u8), "wall", "paintPot", None)
            }
            "ISPlasterAction" => (Action::Plaster, "thumpable", "plasterBucket", None),
            "ISWallpaperAction" => (
                Action::Wallpaper,
                "thumpable",
                "wallpaper",
                Some("papering"),
            ),
            "ISPaintAction" => (Action::Paint, "thumpable", "paintPot", Some("painting")),
            _ => return Err("unknown wall covering"),
        };
        let Some(Argument::Object(obj)) = arg(object) else {
            return Err("missing covering target");
        };
        let Some(Argument::Item(c, id)) = arg(supply) else {
            return Err("missing covering supply");
        };
        let paint = match color {
            Some(key) => match arg(key) {
                Some(Argument::Text(name)) => name.clone(),
                _ => return Err("missing wall finish"),
            },
            None => String::new(),
        };
        let mut c = c.clone();
        self.resolve_container_player(actor, &mut c);
        if c != (ContainerId::PlayerInventory { player: actor }) {
            return Err("foreign paint can");
        }
        let at = (obj.x, obj.y, i32::from(obj.z));
        let (built, base) = match self.dynamic_object(at, i32::from(obj.index)) {
            Some((_, row)) => (Some(row.id), row.sprite),
            None => (
                None,
                self.site(at)
                    .and_then(|sq| sq.sprites.get(obj.index as usize).copied())
                    .ok_or("missing paint target")?,
            ),
        };
        let job = Job {
            at,
            index: obj.index,
            base,
            pot: *id,
            paint,
            built,
            action,
        };
        self.paint_change(actor, &job)?;
        Ok(job)
    }
    fn paint_change(
        &mut self,
        actor: i16,
        job: &Job,
    ) -> Result<(Saved, i32, Option<String>), &'static str> {
        let at = job.at;
        if self.dead.contains(&actor)
            || !self.near_site(actor, at, 2.5)
            || !self.house_interaction_allowed(actor, at.0, at.1)
        {
            return Err("paint site unavailable");
        }
        let sq = self.site(at).ok_or("missing paint site")?;
        let index = job.index as usize;
        let mut prior = None;
        let mut plaster_kind = None;
        if let Some(id) = job.built {
            let (_, row) = self
                .dynamic_object(at, job.index.into())
                .filter(|(_, r)| r.id == id && r.sprite == job.base)
                .ok_or("built target changed")?;
            let Form::Thumpable { finish, north, .. } = &row.form else {
                return Err("not a built wall");
            };
            let plastered = finish.as_ref().is_some_and(|f| f.plastered);
            if job.action == Action::Paint && !plastered {
                return Err("wall needs plaster");
            }
            if !plastered {
                let kind = match row.name.as_str() {
                    "BrickWallLvl1" | "BrickWallLvl2" => "wall",
                    "BrickDoorFrameLvl1" | "BrickDoorFrameLvl2" => "doorframe",
                    "BrickWindowFrameLvl1" | "BrickWindowFrameLvl2" => "windowsframe",
                    _ => "",
                };
                if !kind.is_empty() {
                    plaster_kind = Some((kind, if *north { "North" } else { "" }));
                }
            }
            prior = finish.as_ref().and_then(|f| f.sign);
        } else if sq.sprites.get(index) != Some(&job.base) {
            return Err("paint target changed");
        }
        let bag = ContainerId::PlayerInventory { player: actor };
        let items = self
            .inventory
            .items_in(&bag)
            .map_err(|_| "missing paint tools")?;
        let cat = self.inventory.catalog();
        if job.action != Action::Plaster
            && !items.iter().any(|i| {
                cat.info(i.registry_id()).is_some_and(|info| {
                    info.script
                        .tags
                        .iter()
                        .any(|tag| tag.eq_ignore_ascii_case("base:paintbrush"))
                })
            })
        {
            return Err("missing brush");
        }
        let pot = items
            .iter()
            .find(|i| i.id() == job.pot)
            .ok_or("missing paint can")?;
        let info = cat.info(pot.registry_id()).ok_or("unknown paint can")?;
        let uses = pot.base_fields().and_then(|f| f.uses).unwrap_or(1);
        let has_tag = |tag: &str| {
            items.iter().find(|i| {
                i.condition() != Some(0)
                    && cat
                        .info(i.registry_id())
                        .is_some_and(|v| v.script.tags.iter().any(|t| t.eq_ignore_ascii_case(tag)))
            })
        };
        let tag = match job.action {
            Action::Plaster => "base:plasterbucket",
            Action::Wallpaper => "base:wallpaper",
            _ => "base:paint",
        };
        if uses < 1
            || !info.script.tags.iter().any(|t| t.eq_ignore_ascii_case(tag))
            || matches!(job.action, Action::Paint | Action::Wallpaper)
                && info.full_type != format!("Base.{}", job.paint)
        {
            return Err("invalid covering supply");
        }
        let tiles = self.map.as_ref().ok_or("no map")?.tiles();
        let palette = &self.topology.palette;
        let mut sign = prior;
        let (sprite, rgb) = match job.action {
            Action::Plaster => {
                let (kind, suffix) = plaster_kind.ok_or("not plasterable")?;
                if self.build_skill(actor) < 6 || has_tag("base:plastertrowel").is_none() {
                    return Err("missing plaster trowel");
                }
                let tile = palette
                    .sprite(kind, "plasterTile", suffix)
                    .ok_or("unknown plaster tile")?;
                (tiles.sprite_id(tile).ok_or("missing plaster sprite")?, None)
            }
            Action::Wallpaper => {
                if has_tag("base:scissors").is_none() || has_tag("base:wallpaperpaste").is_none() {
                    return Err("missing wallpaper tools");
                }
                let (kind, suffix) = tiles.painting(job.base).ok_or("cannot paper surface")?;
                let tile = palette
                    .wallpaper(kind, &job.paint, suffix)
                    .ok_or("unknown wallpaper")?;
                (
                    tiles.sprite_id(tile).ok_or("missing wallpaper sprite")?,
                    None,
                )
            }
            Action::Sign(id) => {
                let [north, west, ..] = tiles.story_edges(job.base);
                if !north && !west {
                    return Err("sign needs a wall");
                }
                let color = info
                    .full_type
                    .strip_prefix("Base.")
                    .and_then(|v| palette.sign_color(v))
                    .ok_or("unknown sign color")?;
                sign = Some((id + if west { 8 } else { 0 }, color));
                (job.base, None)
            }
            Action::Paint => {
                let (kind, suffix) = tiles.painting(job.base).ok_or("not paintable")?;
                if let Some(name) = palette.sprite(kind, &job.paint, suffix) {
                    (tiles.sprite_id(name).ok_or("missing paint sprite")?, None)
                } else {
                    let tint = palette.tint(kind, &job.paint).ok_or("unknown tint")?;
                    let sprite = if tiles.sprite_id("carpentry_01_16") == Some(job.base) {
                        tiles
                            .sprite_id("carpentry_02_104")
                            .ok_or("missing crate sprite")?
                    } else {
                        job.base
                    };
                    (sprite, Some(tint))
                }
            }
        };
        Ok((
            Saved {
                x: at.0.rem_euclid(8) as u8,
                y: at.1.rem_euclid(8) as u8,
                z: at.2,
                sign,
                slot: sq.legacy_object_index(index),
                base: job.base,
                sprite,
                rgb,
            },
            uses,
            info.script.replace_on_deplete.clone(),
        ))
    }
    fn covering_use(
        &mut self,
        actor: i16,
        id: i32,
        uses: i32,
        empty: Option<String>,
    ) -> Result<ItemEdit, &'static str> {
        if uses <= 0 {
            return Err("empty covering supply");
        }
        let bag = ContainerId::PlayerInventory { player: actor };
        let pot = self
            .own_inventory_item(actor, &bag, id)
            .ok_or("missing paint can")?;
        let insert = if uses > 1 {
            Some(
                self.inventory
                    .catalog()
                    .with_item_uses(&pot, uses - 1)
                    .ok_or("invalid paint uses")?,
            )
        } else if let Some(name) = empty {
            let registry = self
                .inventory
                .catalog()
                .lookup(&name)
                .ok_or("unknown empty paint can")?;
            let id = self.inventory.allocate_container_id();
            Some(
                self.inventory
                    .build_item(registry, id)
                    .ok_or("empty can creation")?,
            )
        } else {
            None
        };
        Ok(ItemEdit {
            container: bag,
            remove: Some(id),
            insert,
        })
    }
    pub(super) fn finish_paint(&mut self, actor: i16, job: Job) -> Result<(), &'static str> {
        let (mut saved, uses, empty) = self.paint_change(actor, &job)?;
        let at = job.at;
        let k = key(at.0.div_euclid(8), at.1.div_euclid(8));
        let mut records = if job.built.is_none() {
            self.saved_paints(&k)?
        } else {
            Vec::new()
        };
        if let Some(i) = records
            .iter()
            .position(|p| (p.x, p.y, p.z, p.slot) == (saved.x, saved.y, saved.z, saved.slot))
        {
            let old = records.swap_remove(i);
            if old.base == saved.base {
                if matches!(job.action, Action::Sign(_)) {
                    saved.sprite = old.sprite;
                } else {
                    saved.sign = old.sign;
                }
            }
        }
        let mut packets = Vec::new();
        if matches!(job.action, Action::Sign(_)) {
            let (id, rgb) = saved.sign.ok_or("missing sign")?;
            let mut out = vec![1];
            out.extend(job.index.to_be_bytes());
            put_i32(&mut out, at.0);
            put_i32(&mut out, at.1);
            out.push(at.2 as u8);
            put_utf(&mut out, &format!("constructedobjects_signs_01_{id}"));
            for v in rgb.into_iter().chain([1.0]) {
                put_f32(&mut out, v);
            }
            packets.push((PacketType::UpdateOverlaySprite, out));
        } else if saved.rgb.is_none() || saved.sprite != saved.base {
            let sq = self.site(at).ok_or("missing paint square")?;
            let tiles = self.map.as_ref().ok_or("no map")?.tiles();
            let overlays = self.tile_overlays.for_square(tiles, &sq, at.0, at.1);
            let index = job.index as usize;
            let mut ids: Vec<_> = overlays
                .iter()
                .filter(|(i, _)| *i == index)
                .map(|(_, id)| *id)
                .collect();
            for (_, list) in sq
                .floor_overlays
                .iter()
                .chain(&sq.object_attachments)
                .filter(|(i, _)| *i == index)
            {
                ids.extend(list.iter().copied());
            }
            let mut out = Vec::new();
            put_i32(&mut out, saved.sprite);
            put_utf(&mut out, "");
            for n in [at.0, at.1, at.2, i32::from(job.index)] {
                put_i32(&mut out, n);
            }
            out.push(u8::try_from(ids.len()).map_err(|_| "too many paint attachments")?);
            for id in ids {
                put_i32(&mut out, id);
            }
            packets.push((PacketType::UpdateItemSprite, out));
        }
        if let Some(rgb) = saved.rgb {
            packets.push((PacketType::SendCustomColor, tint_packet(at, job.index, rgb)));
        }
        if job.action == Action::Plaster {
            let mut out = vec![0];
            for v in [at.0, at.1, at.2] {
                put_f32(&mut out, v as f32);
            }
            put_i32(&mut out, i32::from(job.index));
            out.extend([38, 1]); // IsoObjectChange.PAINTABLE
            packets.push((PacketType::ObjectChange, out));
        }
        let mut writes = Vec::new();
        let mut built = None;
        if let Some(id) = job.built {
            let mut rows = self.objects_on_site(at);
            let row = rows.iter_mut().find(|r| r.id == id).ok_or("missing wall")?;
            let Form::Thumpable { finish, .. } = &mut row.form else {
                return Err("wall changed");
            };
            let finish = finish.get_or_insert_with(Default::default);
            finish.plastered |= job.action == Action::Plaster;
            finish.sign = saved.sign;
            row.sprite = saved.sprite;
            built = Some(rows);
        } else {
            records.push(saved);
            writes.push(StoreWrite::put(
                k,
                serde_json::to_vec(&records).map_err(|_| "paint encoding")?,
            ));
        }
        let bag = ContainerId::PlayerInventory { player: actor };
        let mut edits = vec![self.covering_use(actor, job.pot, uses, empty)?];
        if job.action == Action::Wallpaper {
            let paste = self
                .inventory
                .items_in(&bag)
                .map_err(|_| "missing wallpaper inventory")?
                .into_iter()
                .find(|i| {
                    self.inventory
                        .catalog()
                        .info(i.registry_id())
                        .is_some_and(|v| {
                            v.script
                                .tags
                                .iter()
                                .any(|t| t.eq_ignore_ascii_case("base:wallpaperpaste"))
                        })
                })
                .ok_or("missing wallpaper paste")?;
            let remaining = paste.base_fields().and_then(|f| f.uses).unwrap_or(1);
            let replacement = self
                .inventory
                .catalog()
                .info(paste.registry_id())
                .unwrap()
                .script
                .replace_on_deplete
                .clone();
            edits.push(self.covering_use(actor, paste.id(), remaining, replacement)?);
        }
        let hands = self.hands_after_edits(actor, &edits);
        if let Some(body) = self.bodies.get(&actor) {
            writes.push(
                self.profile_write_with_hands(actor, body, hands)
                    .ok_or("paint profile")?,
            );
        }
        if let Some(rows) = built {
            self.commit_topology(at, rows, &edits, writes)?;
        } else {
            self.inventory
                .apply_item_edits(&edits, writes)
                .map_err(|_| "paint commit")?;
        }
        self.publish_edited_hands(actor, hands);
        self.send_medical_edits(actor, edits);
        for (kind, body) in packets {
            self.announce_m8_square(at, kind, body);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paint_live_tint_matches_signed_client_reader() {
        let bytes = tint_packet((19, 20, -2), 5, [0.35, 0.35, 0.8]);
        assert_eq!(bytes.len(), 29);
        assert_eq!(bytes[8], 254);
        assert_eq!(&bytes[9..13], &5_i32.to_be_bytes());
        assert_eq!(&bytes[13..17], &0.35_f32.to_be_bytes());
        assert_eq!(&bytes[25..], &1_f32.to_be_bytes());
    }
    #[test]
    fn signs_and_wallpaper_keep_each_other_and_consume_supplies_atomically() {
        let assets = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 4242));
        game.set_world(data.world.clone());
        game.load_topology(Some(&assets)).unwrap();
        game.prepare_character(1, "tester", 0, &[], &[], &[])
            .unwrap();
        let bag = ContainerId::PlayerInventory { player: 1 };
        let mut give = |name: &str, id| {
            let reg = game.inventory.catalog().lookup(name).unwrap();
            let item = game.inventory.build_item(reg, id).unwrap();
            game.inventory.insert_item(&bag, item).unwrap();
        };
        give("Base.Paintbrush", 71);
        give("Base.PaintBlue", 72);
        give("Base.Wallpaper_BeigeStripe", 73);
        give("Base.Scissors", 74);
        give("Base.BucketWallpaperPaste", 75);
        game.positions.insert(1, (10745.5, 9411.5, 0.));
        let at = (10744, 9411, 0);
        let base = game.site(at).unwrap().sprites[1];
        let sign = Job {
            at,
            index: 1,
            base,
            built: None,
            paint: String::new(),
            pot: 72,
            action: Action::Sign(36),
        };
        let paper = Job {
            action: Action::Wallpaper,
            pot: 73,
            paint: "Wallpaper_BeigeStripe".into(),
            ..sign.clone()
        };
        let snapshot = |g: &mut Game| {
            [72, 73, 75].map(|id| {
                g.own_inventory_item(1, &bag, id)
                    .unwrap()
                    .base_fields()
                    .unwrap()
                    .uses
                    .unwrap()
            })
        };
        assert_eq!(snapshot(&mut game), [10, 10, 10]);
        let chunk = |g: &Game| g.chunk_paints(at.0 / 8, at.1 / 8).values().next().copied();
        let tile = data
            .world
            .tiles()
            .sprite_id("walls_interior_house_01_36")
            .unwrap();
        game.finish_paint(1, sign.clone()).unwrap();
        assert_eq!(chunk(&game), Some(Paint::Sign(base, 44, [0.35, 0.35, 0.8])));
        game.outbox.clear();
        fail();
        assert!(game.finish_paint(1, paper.clone()).is_err());
        assert_eq!(snapshot(&mut game), [9, 10, 10]);
        assert!(game.outbox.is_empty());
        assert_eq!(chunk(&game), Some(Paint::Sign(base, 44, [0.35, 0.35, 0.8])));
        game.finish_paint(1, paper).unwrap();
        assert_eq!(snapshot(&mut game), [9, 9, 9]);
        assert_eq!(chunk(&game), Some(Paint::Sign(tile, 44, [0.35, 0.35, 0.8])));
        game.finish_paint(
            1,
            Job {
                action: Action::Sign(32),
                ..sign.clone()
            },
        )
        .unwrap();
        assert_eq!(chunk(&game), Some(Paint::Sign(tile, 40, [0.35, 0.35, 0.8])));
        assert!(game
            .finish_paint(
                1,
                Job {
                    action: Action::Plaster,
                    ..sign.clone()
                }
            )
            .is_err());
        assert!(game
            .finish_paint(
                1,
                Job {
                    built: Some(9999),
                    ..sign
                }
            )
            .is_err());
        assert_eq!(snapshot(&mut game), [8, 9, 9]);
    }

    #[test]
    fn paint_map_variants_and_last_use_are_atomic() {
        let assets = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 4242));
        game.set_world(data.world.clone());
        game.load_topology(Some(&assets)).unwrap();
        game.prepare_character(1, "tester", 0, &[], &[], &[])
            .unwrap();
        let bag = ContainerId::PlayerInventory { player: 1 };
        let mut pot = 0;
        for name in ["Base.Paintbrush", "Base.PaintBlue"] {
            let reg = game.inventory.catalog().lookup(name).unwrap();
            pot = game.inventory.allocate_container_id();
            let mut item = game.inventory.build_item(reg, pot).unwrap();
            if name == "Base.PaintBlue" {
                item = game.inventory.catalog().with_item_uses(&item, 1).unwrap();
            }
            game.inventory.insert_item(&bag, item).unwrap();
        }
        game.hands.insert(1, (pot, -1));
        game.save_profile(1);
        for (x, y, index, sprite) in [
            (10744, 9411, 1, "walls_interior_house_02_32"),
            (10744, 9412, 1, "walls_interior_house_02_40"),
            (10744, 9410, 1, "walls_interior_house_02_34"),
            (10751, 9409, 2, "walls_interior_house_02_43"),
            (10751, 9407, 2, "carpentry_02_104"),
        ] {
            let at = (x, y, 0);
            let base = game.site(at).unwrap().sprites[index as usize];
            let job = Job {
                at,
                index,
                base,
                pot,
                paint: "PaintBlue".into(),
                built: None,
                action: Action::Paint,
            };
            game.positions.insert(1, (x as f32 + 1., y as f32, 0.));
            let (change, uses, _) = game.paint_change(1, &job).unwrap();
            assert_eq!(uses, 1);
            assert_eq!(
                Some(change.sprite),
                game.map.as_ref().unwrap().tiles().sprite_id(sprite),
                "{at:?}"
            );
            assert!(game
                .paint_change(
                    1,
                    &Job {
                        paint: "PaintRed".into(),
                        ..job.clone()
                    }
                )
                .is_err());
            if y != 9407 {
                continue;
            }
            game.outbox.clear();
            game.positions.insert(1, (0., 0., 0.));
            assert!(game.finish_paint(1, job.clone()).is_err());
            game.positions.insert(1, (x as f32 + 1., y as f32, 0.));
            fail();
            assert!(game.finish_paint(1, job.clone()).is_err());
            assert!(game.chunk_paints(x / 8, y / 8).is_empty());
            assert!(game.outbox.is_empty());
            assert_eq!(game.hands[&1].0, pot);
            game.finish_paint(1, job.clone()).unwrap();
            assert!(game.finish_paint(1, job).is_err());
            assert_eq!(
                game.chunk_paints(x / 8, y / 8).values().next(),
                Some(&Paint::Tint(change.sprite, [0.35, 0.35, 0.8]))
            );
            let id = game.hands[&1].0;
            let empty = game.own_inventory_item(1, &bag, id).unwrap();
            assert_eq!(
                Some(empty.registry_id()),
                game.inventory.catalog().lookup("Base.PaintbucketEmpty")
            );
        }
    }
}
