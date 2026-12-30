//! Native packet 205 carries a sprite and live index, not an arbitrary
//! authorization to replace map data. Resolve only stock fence transitions.
use super::{put_i32, put_utf, At, Game, Key, PacketType, Reader, StoreWrite, Target};
use std::{io, path::Path};

const PREFIX: &str = "map:fence-edit:";
type Saved = (At, usize, i32, i32);

impl Game {
    pub(super) fn load_editor_fences(&mut self, media: Option<&Path>) -> io::Result<()> {
        let Some(map) = self.map.as_ref() else {
            return Ok(());
        };
        if let Some(media) = media {
            self.topology.fences = nec_game::fences::Definitions::load(media, map.tiles())?;
        }
        let mut edits = Vec::new();
        for (_, bytes) in self.inventory.store().meta_entries(PREFIX)? {
            let row: Saved = serde_json::from_slice(&bytes)?;
            self.topology.fence_sources.insert((row.0, row.1), row.2);
            edits.push(row);
        }
        map.replace_editor_sprites(&edits);
        Ok(())
    }

    pub(super) fn edit_fence(&mut self, actor: i16, bytes: &[u8]) -> Option<()> {
        if !self.has_capability(actor, "UseDebugContextMenu")
            || self.pending_player_deaths.contains_key(&actor)
        {
            return None;
        }
        let mut r = Reader::new(bytes);
        let target = r.i32().ok()?;
        let name = r.utf().ok()?;
        let at = (r.i32().ok()?, r.i32().ok()?, r.i32().ok()?);
        let index = usize::try_from(r.i32().ok()?).ok()?;
        if r.u8().ok()? != 0 || !(-32..32).contains(&at.2) || !self.near_site(actor, at, 24.) {
            return None;
        }
        r.finish().ok()?;
        let map = self.map.clone()?;
        if !name.is_empty() && map.tiles().sprite_id(&name) != Some(target) {
            return None;
        }
        let from = *self.site(at)?.sprites.get(index)?;
        let changes = self.topology.fences.changes.get(&(from, target))?;
        // A bend is sent as one message per tile. The first valid message
        // changes all slots together. Subsequent copies see the new stage.
        let (rows, fallen, collapsing) = map.with_square_reads(|| {
            changes.iter().find_map(|change| {
                let mut rows = Vec::new();
                for (i, &(old, new)) in change.slots.iter().enumerate() {
                    let d = i as i32 - change.offset;
                    let here = if change.along_x {
                        (at.0 + d, at.1, at.2)
                    } else {
                        (at.0, at.1 + d, at.2)
                    };
                    if !self.near_site(actor, here, 24.)
                        || !self.house_interaction_allowed(actor, here.0, here.1)
                    {
                        return None;
                    }
                    let sq = map.square(here.0, here.1, here.2)?;
                    let slot = if here == at {
                        index
                    } else {
                        sq.sprites.iter().position(|&s| s == old)?
                    };
                    if sq.dynamic_slot(slot).is_some()
                        || self.fires.burnt_sprite(here, slot).is_some()
                    {
                        return None;
                    }
                    let legacy = sq.legacy_object_index(slot);
                    let source = self
                        .topology
                        .fence_sources
                        .get(&(here, legacy))
                        .copied()
                        .unwrap_or(old);
                    rows.push(((here, legacy, source, new), slot));
                }
                Some((rows, change.fallen.clone(), change.collapsing))
            })
        })?;
        let mut writes = Vec::new();
        let mut edits = Vec::new();
        let mut sites = Vec::new();
        for &(row @ (here @ (x, y, z), legacy, original, new), _) in &rows {
            let key = Key::Meta(format!("{PREFIX}{x}:{y}:{z}:{legacy}"));
            writes.push(if original == new {
                StoreWrite::delete(key)
            } else {
                StoreWrite::put(key, serde_json::to_vec(&row).ok()?)
            });
            edits.push(row);
            sites.push(here);
        }
        // BentFences.collapse adds these locally, but the client sends only
        // the upright 205s. Derive the footprint from the definition, never
        // from client-supplied extra tiles. Keep unrelated objects intact.
        let mut objects = Vec::new();
        let mut notices = Vec::new();
        let mut next = self.topology.next;
        let (ox, oy, z) = sites[0];
        let marker = format!("FallenFence:{ox}:{oy}:{z}");
        for (dx, dy, sprite) in fallen {
            let here = (ox + dx, oy + dy, z);
            let sq = self.site(here)?;
            if !self.near_site(actor, here, 24.)
                || !self.house_interaction_allowed(actor, here.0, here.1)
            {
                return None;
            }
            let mut props = self.objects_on_site(here);
            let existing = props
                .iter()
                .position(|row| row.name == marker && row.sprite == sprite);
            if collapsing {
                if existing.is_some() || !map.tiles().has_floor(&sq.sprites) {
                    return None;
                }
                next = next.checked_add(1)?;
                let slot = sq.dynamic_index(props.len());
                props.push(super::editor::plain(next, sprite, marker.clone()));
                let body =
                    nec_proto::map_object::ObjectBody::Plain.to_remote(sprite, here, slot as i32);
                notices.push((here, PacketType::AddItemToMap, body));
            } else if let Some(i) = existing {
                let slot = i16::try_from(sq.dynamic_index(i)).ok()?;
                props.remove(i);
                let body = nec_proto::inventory::encode_remove_item_from_square(
                    here.0,
                    here.1,
                    here.2 as i8,
                    slot,
                );
                notices.push((here, PacketType::RemoveItemFromSquare, body));
            } else {
                continue;
            }
            objects.push((here, props));
        }
        if objects.is_empty() {
            self.inventory.apply_item_edits(&[], writes).ok()?;
        } else {
            self.commit_topologies(objects, &[], writes).ok()?;
        }
        map.replace_editor_sprites(&edits);
        for ((here @ (x, y, z), legacy, original, new), slot) in rows {
            if original == new {
                self.topology.fence_sources.remove(&(here, legacy));
            } else {
                self.topology.fence_sources.insert((here, legacy), original);
            }
            self.invalidate_redistribution_collision(here);
            let mut out = Vec::new();
            put_i32(&mut out, new);
            put_utf(&mut out, "");
            for value in [x, y, z, slot as i32] {
                put_i32(&mut out, value);
            }
            out.push(0);
            self.relay_fence_edit(actor, here, PacketType::UpdateItemSprite, out);
        }
        for (here, kind, body) in notices {
            self.relay_fence_edit(actor, here, kind, body);
        }
        self.publish_region_changes(&sites);
        Some(())
    }

    fn relay_fence_edit(&mut self, actor: i16, here: At, kind: PacketType, out: Vec<u8>) {
        for player in self.m8_recipients(here, 88.) {
            if self.connection_owner(player) != self.connection_owner(actor) {
                self.push(Target::Player(player), kind, out.clone());
            }
        }
    }
}
