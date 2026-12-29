//! SyncExtendedPlacementPacket (142) commits the gizmo on editor close.
use super::{Game, Target};
use nec_proto::{PacketType, Reader};
use std::collections::BTreeSet;

struct Placement {
    at: (i32, i32, i32),
    id: i32,
    offset: [f32; 3],
    rotation: [f32; 3],
}

impl Placement {
    fn parse(payload: &[u8]) -> Option<Self> {
        let mut r = Reader::new(payload);
        let at = (r.i32().ok()?, r.i32().ok()?, i32::from(r.u8().ok()? as i8));
        let id = r.i32().ok()?;
        let mut axes = |max| {
            let mut values = [0.0; 3];
            for v in &mut values {
                let f = r.f32().ok()?;
                if !f.is_finite() {
                    return None;
                }
                *v = f.clamp(0.0, max);
            }
            Some(values)
        };
        let offset = axes(1.0)?;
        let rotation = axes(360.0)?;
        r.finish().ok()?;
        Some(Self {
            at,
            id,
            offset,
            rotation,
        })
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(37);
        out.extend(self.at.0.to_be_bytes());
        out.extend(self.at.1.to_be_bytes());
        out.push(self.at.2 as u8);
        out.extend(self.id.to_be_bytes());
        for v in self.offset.into_iter().chain(self.rotation) {
            out.extend(v.to_be_bytes());
        }
        out
    }
}

impl Game {
    /// ISTransferAction.GetDropItemOffset with the dedicated default
    /// dropItemsOnSquareCenter=false. Use the actual destination surface.
    pub(super) fn transfer_drop_offset(
        &self,
        owner: i16,
        at: (i32, i32, i32),
        rng: &mut nec_game::loot::Rng,
    ) -> (f32, f32, f32) {
        let x = nec_game::condition::random_unit(rng);
        let y = nec_game::condition::random_unit(rng);
        let z = if let Some(pos) = self.seated_position(owner) {
            self.positions.get(&owner).map_or(pos[2], |p| p.2).floor()
        } else if let Some(map) = self.map.as_ref() {
            let mut sprites = self.site(at).map_or_else(Vec::new, |square| square.sprites);
            sprites.extend(self.object_rows(at).iter().map(|object| object.sprite));
            map.tiles().apparent_floor_height(&sprites, x, y)
        } else {
            0.0
        };
        (x, y, z)
    }

    pub(crate) fn on_extended_placement(&mut self, actor: i16, payload: &[u8]) {
        let Some(p) = Placement::parse(payload) else {
            return;
        };
        let owner = self.connection_owner(actor);
        // UdpConnection.isRelevantTo uses the union of local player views.
        let mut peers = BTreeSet::new();
        for (&id, &(x, y, _)) in &self.positions {
            let peer = self.connection_owner(id);
            let range = f32::from(self.player_relevant_range(peer)) * 8.0;
            if (x - p.at.0 as f32).abs() <= range && (y - p.at.1 as f32).abs() <= range {
                peers.insert(peer);
            }
        }
        if !peers.remove(&owner)
            || self
                .inventory
                .reposition_floor_item(p.at, p.id, p.offset, p.rotation)
                .is_err()
        {
            return;
        }
        for peer in peers {
            self.push(
                Target::Player(peer),
                PacketType::SyncExtendedPlacement,
                p.encode(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::{fixtures::store_with_failure_injection, GameData};
    use nec_persist::SqliteStore;
    use nec_proto::item::ItemRecord;

    #[test]
    fn extended_placement_stock_hammer_round_trip() {
        // 42.23 dedicated 20261218-215209-stock-4223-placebag frames 2155/2156.
        let wire = [
            0x00, 0x00, 0x29, 0x8b, 0x00, 0x00, 0x24, 0xfa, 0x00, 0x2d, 0xf6, 0xf9, 0x92, 0x3e,
            0x80, 0x00, 0x00, 0x3f, 0x00, 0x00, 0x00, 0x3e, 0x00, 0x00, 0x00, 0x41, 0xf0, 0x00,
            0x00, 0x42, 0x70, 0x00, 0x00, 0x42, 0xb4, 0x00, 0x00,
        ];
        let p = Placement::parse(&wire).unwrap();
        assert_eq!(p.at, (10635, 9466, 0));
        assert_eq!(p.id, 771160466);
        assert_eq!(p.offset, [0.25, 0.5, 0.125]);
        assert_eq!(p.rotation, [30.0, 60.0, 90.0]);
        assert_eq!(p.encode(), wire);
    }

    #[test]
    fn extended_placement_wire_clamps_axes_and_requires_a_complete_finite_pose() {
        let mut wire = vec![0, 0, 0, 1, 0, 0, 0, 2, 255, 0, 0, 0, 7];
        for v in [-0.5f32, 0.25, 2.0, 361.0, -1.0, 180.0] {
            wire.extend(v.to_be_bytes());
        }
        let p = Placement::parse(&wire).unwrap();
        assert_eq!(p.at, (1, 2, -1));
        assert_eq!(p.id, 7);
        assert_eq!(p.offset, [0.0, 0.25, 1.0]);
        assert_eq!(p.rotation, [360.0, 0.0, 180.0]);
        assert_eq!(p.encode().len(), 37);
        assert!(Placement::parse(&wire[..36]).is_none());
        wire.push(0);
        assert!(Placement::parse(&wire).is_none());
        wire.pop();
        wire[17..21].copy_from_slice(&f32::NAN.to_be_bytes());
        assert!(Placement::parse(&wire).is_none());
    }

    #[test]
    fn extended_placement_commits_in_place_before_relay_and_survives_reopen() {
        let media = nec_game::find_media_dir().unwrap();
        let data = GameData::load(&media, "Muldraugh, KY").unwrap();
        let path = std::env::temp_dir().join(format!("necrod-placement-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let open = || {
            let (store, fail) =
                store_with_failure_injection(Box::new(SqliteStore::open(&path).unwrap()));
            let mut game = Game::new(data.inventory(store, 41));
            game.set_world(data.world.clone());
            (game, fail)
        };
        let (mut game, fail) = open();
        let at = (10635, 10267, 0);
        let (x, y, z) = at;
        let registry = data.items.lookup("Base.Hammer").unwrap();
        for id in [21, 22] {
            let item = ItemRecord::plain(registry, id)
                .with_custom_name(Some("fixture"))
                .unwrap();
            game.inventory
                .drop_on_ground(x, y, z, item, (0.2, 0.3, 0.0))
                .unwrap();
        }
        let before = game.inventory.floor_items_at(at);
        for (actor, dx) in [(1, 0), (2, 96), (3, 97)] {
            game.positions
                .insert(actor, ((x + dx) as f32, y as f32, 0.0));
        }
        let p = Placement {
            at,
            id: 21,
            offset: [0.6, 0.7, 0.8],
            rotation: [30.0, 60.0, 90.0],
        };
        let wire = p.encode();
        game.on_extended_placement(3, &wire);
        game.on_extended_placement(1, &Placement { id: 23, ..p }.encode());
        game.on_extended_placement(
            1,
            &Placement {
                at: (x + 1, y, z),
                ..p
            }
            .encode(),
        );
        fail();
        game.on_extended_placement(1, &wire);
        assert_eq!(game.inventory.floor_items_at(at), before);
        assert!(game.outbox.is_empty());
        game.on_extended_placement(1, &wire);
        assert_eq!(game.outbox.len(), 1);
        let msg = &game.outbox[0];
        assert_eq!(msg.kind, PacketType::SyncExtendedPlacement);
        assert_eq!(msg.target, Target::Player(2));
        assert_eq!(msg.payload, wire);
        let mut expected = before;
        expected[0].offset = p.offset.into();
        expected[0].record.set_world_rotation(p.rotation).unwrap();
        assert_eq!(game.inventory.floor_items_at(at), expected);
        drop(game);
        let (game, _) = open();
        assert_eq!(game.inventory.floor_items_at(at), expected);
        drop(game);
        std::fs::remove_file(path).unwrap();
    }
}
