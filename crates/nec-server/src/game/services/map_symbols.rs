use super::{Game, Key, PacketType, StoreWrite, Target};
use nec_proto::map_symbols::Symbols;

pub(super) const KEY: &str = "m7:map-symbols:v1";

impl Game {
    pub(crate) fn map_symbol_snapshot(&self) -> Vec<u8> {
        self.services.symbols.snapshot()
    }

    fn commit_symbols(&mut self, next: Symbols, events: Vec<Vec<u8>>) -> bool {
        let write = StoreWrite::put(Key::Meta(KEY.to_owned()), next.snapshot());
        if let Err(error) = self.inventory.store_mut().commit(&[write]) {
            eprintln!("m7: map symbols save failed: {error}");
            return false;
        }
        self.services.symbols = next;
        // WorldMapServer sends all updates to every connection. Audience
        // preferences are interpreted by the client, including on initial load.
        // A loading client can already have received its WorldMap snapshot
        // before it finishes joining. It buffers subsequent symbol edits.
        let loading: Vec<_> = self
            .services
            .online
            .iter()
            .filter_map(|(&id, player)| (!player.joined).then_some(id))
            .collect();
        for event in events {
            for &id in &loading {
                self.push(Target::Connection(id), PacketType::WorldMap, event.clone());
            }
            self.push(Target::Near, PacketType::WorldMap, event);
        }
        true
    }

    pub(crate) fn on_map_symbol(&mut self, id: i16, bytes: &[u8]) {
        let Some(player) = self.services.online.get(&id).filter(|p| p.joined) else {
            return;
        };
        if let Some((next, event)) = self.services.symbols.change(&player.username, bytes) {
            self.commit_symbols(next, vec![event]);
        }
    }

    pub(in crate::game) fn map_symbol_command(
        &mut self,
        caller: Option<i16>,
        line: &str,
    ) -> Option<String> {
        let line = line.trim().trim_start_matches('/');
        let verb = line.split_whitespace().next()?;
        if !verb.eq_ignore_ascii_case("removemapsymbolsforuser") {
            return None;
        }
        if let Some(id) = caller {
            if !self.has_capability(id, "EditMapSymbols") {
                let actor = &self.services.online.get(&id)?.username;
                let line = if line.len() > 4096 { verb } else { line };
                return Some(format!(
                    "Player \"{actor}\" has not right to execute \"{line}\" command"
                ));
            }
        }
        let args = nec_game::commands::split_words(line);
        let [_, name] = args.as_slice() else {
            return Some(self.services.help.description("RemoveMapSymbolsForUser"));
        };
        let (next, events) = self.services.symbols.remove_author(name);
        let count = events.len();
        if count > 0 && !self.commit_symbols(next, events) {
            return Some("Map symbol removal failed.".into());
        }
        Some(format!("removed {count} symbols"))
    }
}
