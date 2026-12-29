use super::{topology::At, Game, Target};
use nec_persist::{Key, StoreWrite};
use nec_proto::{
    inventory::ContainerId,
    table::{self, Table, Value},
    PacketType, Reader,
};
use std::io;

const PREFIX: &str = "storage-label:";
fn key((x, y, z): At, legacy: usize, sprite: i32) -> String {
    format!("{PREFIX}{x},{y},{z},{legacy},{sprite}")
}

fn decode(bytes: &[u8]) -> Option<Table> {
    let mut reader = Reader::new(bytes);
    let fields = table::read(&mut reader).ok()?;
    reader.finish().ok()?;
    Some(fields)
}

impl Game {
    pub(super) fn load_container_labels(&mut self) -> io::Result<()> {
        self.container_labels.clear();
        for (k, bytes) in self.inventory.store().meta_entries(PREFIX)? {
            let fields = decode(&bytes)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, k.clone()))?;
            self.container_labels.insert(k, fields);
        }
        Ok(())
    }

    pub(super) fn storage_labels(&self, at: At, legacy: usize, sprite: i32) -> Option<&Table> {
        if self.container_labels.is_empty() {
            return None;
        }
        self.container_labels.get(&key(at, legacy, sprite))
    }

    pub(crate) fn on_container_label(&mut self, owner: i16, payload: &[u8]) {
        let Some((prefix, data)) = payload.split_at_checked(14) else {
            return;
        };
        let Ok(
            id @ ContainerId::ObjectContainer {
                x,
                y,
                z,
                index,
                container_index,
            },
        ) = ContainerId::decode(prefix)
        else {
            return;
        };
        let at = (x, y, i32::from(z));
        if !self.positions.keys().any(|&actor| {
            self.connection_owner(actor) == owner
                && !self.dead.contains(&actor)
                && self.near_site(actor, at, 3.0)
                && self.house_interaction_allowed(actor, x, y)
                && self.services.storage_snapshot_allowed(actor, &id)
        }) || !self.topology.container_allowed(&id, self.map.as_deref())
        {
            return;
        }
        let Some(square) = self.site(at) else { return };
        let Some(&sprite) = square.sprites.get(index as usize) else {
            return;
        };
        let Some(slots) = self
            .map
            .as_ref()
            .and_then(|world| world.tiles().containers_of(sprite))
        else {
            return;
        };
        let Some(kind) = slots
            .primary
            .as_deref()
            .into_iter()
            .chain(slots.freezer.then_some("freezer"))
            .nth(container_index as usize)
        else {
            return;
        };
        // The client sends the whole parent table. Merge just the selected
        // slot's label, preserving sibling labels even from a stale client.
        let field = Value::Text(format!("{kind}_customContainerName"));
        let Some(fields) = decode(data) else { return };
        let mut values = fields.into_iter().filter(|(k, _)| *k == field);
        let Some((_, Value::Text(name))) = values.next() else {
            return;
        };
        if values.next().is_some() || name.is_empty() || name.encode_utf16().count() > 28 {
            return;
        }
        let k = key(at, square.legacy_object_index(index as usize), sprite);
        let mut labels = self.container_labels.get(&k).cloned().unwrap_or_default();
        labels.retain(|(f, _)| *f != field);
        labels.push((field, Value::Text(name)));
        let mut bytes = Vec::new();
        table::write(&labels, &mut bytes);
        let mut relay = prefix.to_vec();
        relay.extend_from_slice(&bytes);
        if let Err(e) = self
            .inventory
            .store_mut()
            .commit(&[StoreWrite::put(Key::Meta(k.clone()), bytes)])
        {
            eprintln!("saving container label: {e}");
            return;
        }
        self.container_labels.insert(k, labels);
        self.push(
            Target::OthersOfPlayer(owner),
            PacketType::ReceiveContainerModData,
            relay,
        );
    }
}

#[test]
fn container_label_is_scoped_and_reloads() {
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let path = std::env::temp_dir().join(format!("necrod-label-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let load = || {
        let mut game =
            Game::new(data.inventory(Box::new(nec_persist::SqliteStore::open(&path).unwrap()), 81));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game
    };
    let mut g = load();
    let at = (10621, 9441, 0);
    let packet = |index, slot, name: &str| {
        let mut p = ContainerId::ObjectContainer {
            x: at.0,
            y: at.1,
            z: 0,
            index,
            container_index: slot,
        }
        .encode();
        table::write(
            &vec![(
                Value::Text("counter_customContainerName".into()),
                Value::Text(name.into()),
            )],
            &mut p,
        );
        p
    };
    let valid = packet(1, 0, "Night shift");
    g.positions.insert(4, (10640.5, 9442.5, 0.0));
    g.on_container_label(4, &valid);
    g.positions.insert(4, (10621.5, 9442.5, 0.0));
    for p in [
        packet(2, 0, "Wrong"),
        packet(1, 1, "Wrong"),
        packet(1, 0, ""),
        packet(1, 0, &"X".repeat(29)),
        valid[..20].to_vec(),
    ] {
        g.on_container_label(4, &p);
    }
    assert!(g.container_labels.is_empty());
    g.on_container_label(4, &valid);
    assert_eq!(g.container_labels.len(), 1);
    drop(g);
    let g = load();
    let sq = g.site(at).unwrap();
    assert_eq!(
        g.storage_labels(at, sq.legacy_object_index(1), sq.sprites[1]),
        decode(&valid[14..]).as_ref()
    );
    assert!(g
        .storage_labels(at, sq.legacy_object_index(2), sq.sprites[2])
        .is_none());
    drop(g);
    std::fs::remove_file(path).unwrap();
}
