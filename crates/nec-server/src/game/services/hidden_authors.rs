use std::collections::BTreeSet;
use std::io;

use super::{save, Game, PacketType, Target};
use nec_proto::services::{put_utf, Reader};

impl Game {
    fn hidden_authors(
        &mut self,
        id: i16,
    ) -> io::Result<Option<(String, Option<BTreeSet<String>>)>> {
        let Some(owner) = self.services.online.get(&id).filter(|p| p.joined) else {
            return Ok(None);
        };
        let key = format!("m7:hidden-authors:v1:{}", owner.username);
        let names = self
            .inventory
            .store_mut()
            .try_meta(&key)?
            .map(|bytes| serde_json::from_slice(&bytes))
            .transpose()?;
        Ok(Some((key, names)))
    }

    pub(crate) fn on_hidden_authors(&mut self, id: i16, payload: &[u8]) {
        let mut reader = Reader::new(payload);
        let (Ok(hidden), Ok(count)) = (reader.bool(), reader.u8()) else {
            return;
        };
        if !(1..=127).contains(&count) {
            return;
        }
        // Validate the entire list before changing this viewer's preferences.
        let mut updates = Vec::new();
        for _ in 0..count {
            let Ok(name) = reader.utf() else { return };
            if !self
                .services
                .online
                .values()
                .any(|p| p.joined && p.username == name)
            {
                return;
            }
            updates.push(name);
        }
        if reader.finish().is_err() {
            return;
        }
        let Ok(Some((key, names))) = self.hidden_authors(id) else {
            return;
        };
        let mut names = names.unwrap_or_default();
        for name in updates {
            if hidden {
                names.insert(name);
            } else {
                names.remove(&name);
            }
        }
        if let Err(err) = save(self.inventory.store_mut(), &key, &names) {
            eprintln!("saving hidden map authors failed: {err}");
        }
    }

    pub(super) fn replay_hidden_authors(&mut self, id: i16) {
        let Ok(Some((_, Some(names)))) = self.hidden_authors(id) else {
            return;
        };
        if names.is_empty() {
            self.push(Target::Player(id), PacketType::HiddenAuthors, vec![1, 0]);
        }
        let names: Vec<_> = names.into_iter().collect();
        for chunk in names.chunks(127) {
            let mut out = vec![1, chunk.len() as u8];
            for name in chunk {
                put_utf(&mut out, name);
            }
            self.push(Target::Player(id), PacketType::HiddenAuthors, out);
        }
    }
}
