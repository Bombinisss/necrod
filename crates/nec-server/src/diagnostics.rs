//! Dedicated /log settings. The command handler and application packet
//! dispatch share the server loop thread. Reset for each new world.
mod catalog;
mod loop_timing;
pub(crate) use loop_timing::{LoopLog, LoopTiming};
use catalog::{PACKETS, TYPES};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
};

const LEVELS: &[&str] = &[
    "Trace", "Noise", "Debug", "General", "Warning", "Error", "Off",
];
const DEBUG: usize = 2;
const GENERAL: usize = 3;
const OFF: usize = 6;
const PACKET: usize = 1;

struct Profile {
    file: Option<PathBuf>,
    levels: [usize; TYPES.len()],
    selected: [bool; PACKETS.len()],
}

thread_local! {
    static PROFILE: RefCell<Profile> = RefCell::new(Profile::new(None));
}

fn resolve(names: &[&str], value: &str) -> Option<usize> {
    let mut found = None;
    let mut ambiguous = false;
    for (i, name) in names.iter().enumerate() {
        if name.eq_ignore_ascii_case(value) {
            return Some(i);
        }
        if name
            .get(..value.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(value))
        {
            ambiguous |= found.is_some();
            found = Some(i);
        }
    }
    found.filter(|_| !ambiguous)
}

impl Profile {
    fn new(file: Option<PathBuf>) -> Self {
        let mut p = Self {
            file,
            levels: [OFF; TYPES.len()],
            selected: [false; PACKETS.len()],
        };
        for name in [
            "General",
            "ClientCommand",
            "Lua",
            "Mod",
            "Multiplayer",
            "Network",
        ] {
            p.levels[resolve(TYPES, name).unwrap()] = GENERAL;
        }
        p
    }

    fn load(&mut self) -> io::Result<()> {
        let Some(file) = &self.file else {
            return Ok(());
        };
        let saved: BTreeMap<String, String> = serde_json::from_slice(&std::fs::read(file)?)?;
        for (i, name) in TYPES.iter().enumerate() {
            if let Some(level) = saved
                .get(*name)
                .and_then(|v| LEVELS.iter().position(|l| *l == v))
            {
                self.levels[i] = level;
            }
        }
        Ok(())
    }

    fn save(&self) -> io::Result<()> {
        let file = self
            .file
            .as_ref()
            .ok_or_else(|| io::Error::other("no server directory"))?;
        let entries: BTreeMap<_, _> = TYPES
            .iter()
            .copied()
            .zip(self.levels.map(|i| LEVELS[i]))
            .collect();
        let tmp = file.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&entries)?)?;
        std::fs::rename(tmp, file)
    }

    fn apply(&mut self, args: &[String]) -> String {
        let [a, b] = args else {
            return "Set log level. Use /log %1 %2".into();
        };
        let category = resolve(TYPES, a);
        let severity = resolve(LEVELS, b);
        if let Some(level) = severity {
            let lower = LEVELS[level].to_ascii_lowercase();
            if let Some(i) = category {
                self.levels[i] = level;
                return format!(
                    "Debug type \"{}\" log level is set to \"{lower}\"",
                    TYPES[i].to_ascii_lowercase()
                );
            }
            if a == "all" {
                self.levels.fill(level);
                return format!("All debug type log levels are set to \"{lower}\"");
            }
        }
        if a == "save" && b == "all" {
            return match self.save() {
                Ok(()) => "DebugLog save succeeded".into(),
                Err(e) => {
                    eprintln!("necrod: saving debug log profile: {e}");
                    "DebugLog save failed".into()
                }
            };
        }
        if category == Some(PACKET) {
            if b == "all" || b == "none" {
                let on = b == "all";
                self.selected.fill(on);
                return format!("All packet types logging is {}", state(on));
            }
            if let Some(i) = PACKETS
                .iter()
                .position(|(name, _)| name.eq_ignore_ascii_case(b))
            {
                self.selected[i] = !self.selected[i];
                return format!(
                    "Packet type \"{}\" logging is \"{}\"",
                    PACKETS[i].0,
                    state(self.selected[i])
                );
            }
        }
        let name = category.map_or_else(
            || "\"packet type\"".to_owned(),
            |i| TYPES[i].to_ascii_lowercase(),
        );
        let level = severity.map_or_else(
            || "\"log severity\"".to_owned(),
            |i| LEVELS[i].to_ascii_lowercase(),
        );
        format!("Set log level. Use /log {name} {level}")
    }

    fn trace(&self, id: usize, outgoing: bool) -> Option<&'static str> {
        let &(name, handled) = PACKETS.get(id)?;
        (self.levels[PACKET] <= DEBUG && self.selected[id] && (outgoing || handled)).then_some(name)
    }

    fn trace_actions(&self) -> bool {
        self.levels[resolve(TYPES, "Action").unwrap()] == 0
    }
}

fn state(on: bool) -> &'static str {
    if on {
        "enabled"
    } else {
        "disabled"
    }
}

pub fn initialize(options: Option<&Path>) {
    let mut p = Profile::new(options.map(|path| path.with_file_name("necrod-debuglog.json")));
    if let Err(e) = p.load() {
        if e.kind() != io::ErrorKind::NotFound {
            eprintln!("necrod: reading debug log profile: {e}")
        }
    }
    PROFILE.set(p);
}

pub fn command(args: &[String]) -> String {
    PROFILE.with_borrow_mut(|p| p.apply(args))
}

pub fn trace_incoming(kind: nec_proto::PacketType) -> bool {
    PROFILE.with_borrow(|p| p.trace(usize::from(kind.id()), false).is_some())
}

pub fn packet(kind: nec_proto::PacketType, outgoing: bool, player: i16, size: usize) {
    let id = usize::from(kind.id());
    if let Some(name) = PROFILE.with_borrow(|p| p.trace(id, outgoing)) {
        let direction = if outgoing { "send" } else { "receive" };
        eprintln!("DEBUG: Packet player={player} {direction} {name} bytes={size}");
    }
}

pub fn network_warning(message: std::fmt::Arguments<'_>) {
    if PROFILE.with_borrow(|p| p.levels[3] <= 4) {
        eprintln!("{message}");
    }
}

pub(crate) fn zombie_debug() -> bool {
    PROFILE.with_borrow(|p| p.levels[11] <= DEBUG)
}

pub(crate) fn combat_debug() -> bool {
    PROFILE.with_borrow(|p| p.levels[12] <= DEBUG)
}

pub fn action_trace(message: std::fmt::Arguments<'_>) {
    if PROFILE.with_borrow(Profile::trace_actions) {
        eprintln!("{message}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn run(p: &mut Profile, s: &str) -> String {
        p.apply(&s.split_whitespace().map(str::to_owned).collect::<Vec<_>>())
    }

    #[test]
    fn frequent_combat_and_population_messages_are_opt_in() {
        initialize(None);
        assert!(!zombie_debug() && !combat_debug());
        command(&["Zombie".into(), "Debug".into()]);
        assert!(zombie_debug() && !combat_debug());
        command(&["Combat".into(), "Trace".into()]);
        assert!(combat_debug());
        initialize(None);
    }

    #[test]
    fn action_refusals_are_trace_only() {
        let mut p = Profile::new(None);
        assert!(!p.trace_actions());
        run(&mut p, "Action trace");
        assert!(p.trace_actions());
        run(&mut p, "Action debug");
        assert!(!p.trace_actions());
    }

    #[test]
    fn exact_names_win_and_ambiguous_prefixes_do_not_change_settings() {
        let mut p = Profile::new(None);
        assert!(run(&mut p, "net d").contains("\"packet type\" debug"));
        assert_eq!(p.levels[3], GENERAL);
        assert_eq!(
            run(&mut p, "NETWORK e"),
            "Debug type \"network\" log level is set to \"error\""
        );
        assert_eq!(p.levels[3], 5);
        assert!(run(&mut p, "ALL off").contains("Use /log"));
        assert!(run(&mut p, "all off").contains("set to \"off\""));
        assert!(p.levels.iter().all(|l| *l == OFF));
        assert_eq!(run(&mut p, "save all"), "DebugLog save failed");
    }

    #[test]
    fn packet_selection_obeys_level_direction_and_handler_type() {
        let mut p = Profile::new(None);
        assert_eq!(TYPES[PACKET], "Packet");
        assert_eq!(TYPES[3], "Network");
        assert_eq!(PACKETS.len(), 306);
        assert!(run(&mut p, "pack chatmessagetoplayer").contains("\"enabled\""));
        assert_eq!(p.trace(273, true), None);
        run(&mut p, "pac d");
        assert_eq!(p.trace(273, true), Some("ChatMessageToPlayer"));
        assert_eq!(p.trace(273, false), None);
        assert!(run(&mut p, "packet ChatMessageToPlayer").contains("\"disabled\""));
        assert_eq!(p.trace(273, true), None);
        run(&mut p, "packet all");
        assert_eq!(p.trace(113, false), None);
        assert_eq!(p.trace(113, true), Some("ReceiveCommand"));
        assert_eq!(p.trace(0, false), Some("Checksum"));
        assert_eq!(p.trace(302, true), Some("SyncEntityResource"));
        for (id, name) in [
            (222, "Cheats"),
            (224, "InventoryRequestItem"),
            (225, "InventoryRemoveItem"),
            (226, "InventoryUpdateItem"),
            (227, "ChangePlayerStats"),
            (303, "ExtraInfo"),
            (304, "PlayerRole"),
            (305, "DebugRemoveItem"),
        ] {
            assert_eq!(p.trace(id, true), Some(name));
        }
        assert_eq!(p.trace(306, true), None);
        run(&mut p, "packet none");
        assert!(p.selected.iter().all(|v| !*v));
    }

    #[test]
    fn explicit_save_restores_levels_only() {
        let path = std::env::temp_dir().join(format!(
            "necrod-log-{}-{}.json",
            std::process::id(),
            crate::server_nanos()
        ));
        let mut p = Profile::new(Some(path.clone()));
        run(&mut p, "all warning");
        run(&mut p, "packet trace");
        run(&mut p, "packet all");
        assert!(!path.exists());
        assert_eq!(run(&mut p, "save all"), "DebugLog save succeeded");
        let mut fresh = Profile::new(Some(path.clone()));
        fresh.load().unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(fresh.levels, p.levels);
        assert!(fresh.selected.iter().all(|v| !*v));
    }
}
