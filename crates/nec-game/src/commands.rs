//! Server commands (`M5-ZOMBIES.md` 6e) and the roles that gate them (`M7` 1).
//!
//! A line typed with a leading `/` reaches the server as `ReceiveCommand`: the whole line.
//! It is split on spaces and the first word names the command. `teleportto` and `tpto`
//! take `<x>,<y>,<z>` (one comma-separated argument), or `"<username>" <x>,<y>,<z>` to move
//! another player. Who may run it is the server console, or a role holding
//! `TeleportToCoordinates` (and, to move someone else, `TeleportPlayerToAnotherPlayer`).
//! Console weather commands are also available to players with `StartStopRain`.
//!
//! Roles are kept by name in the world's meta table, as `M7` 1 says to store capabilities
//! (by name, not ordinal): `role:<username>` is the account's role, `capabilities:<role>`
//! the role's capabilities, one per line. An account with no role has none.

use nec_persist::Store;
use std::io;

pub const TELEPORT_TO_COORDINATES: &str = "TeleportToCoordinates";
pub const TELEPORT_PLAYER_TO_ANOTHER_PLAYER: &str = "TeleportPlayerToAnotherPlayer";
pub const START_STOP_RAIN: &str = "StartStopRain";

/// Who is running a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller<'a> {
    /// The server's own console: every capability.
    Console,
    Player(&'a str),
}

/// A command that parsed.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// `/teleportto [<username>] x,y,z`: the target is `None` for the caller.
    Teleport {
        target: Option<String>,
        x: f32,
        y: f32,
        z: f32,
    },
    StartRain(f32),
    StopRain,
    StartStorm(f32),
    StopWeather,
    Thunder(Option<String>),
    Lightning(Option<String>),
    Alarm,
    Gunshot,
    Chopper(Option<String>),
}

/// Why a line did not become a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// Not one of ours (the first word).
    Unknown(String),
    /// A teleport whose arguments are not `[<username>] x,y,z`.
    Usage,
    InvalidRainIntensity,
    StopRainUsage,
    WeatherUsage(&'static str),
}

/// Split on spaces and look the name up. A double-quoted argument is one word.
pub fn parse(line: &str) -> Result<Command, Refusal> {
    let words = split_words(line.trim().trim_start_matches('/'));
    let Some((name, arguments)) = words.split_first() else {
        return Err(Refusal::Unknown(String::new()));
    };
    match name.to_ascii_lowercase().as_str() {
        "teleportto" | "tpto" => {
            let (target, coordinates) = match arguments {
                [coordinates] => (None, coordinates),
                [username, coordinates] => (Some(username.clone()), coordinates),
                _ => return Err(Refusal::Usage),
            };
            let mut parts = coordinates
                .split(',')
                .map(|part| part.trim().parse::<f32>());
            let (Some(Ok(x)), Some(Ok(y)), Some(Ok(z)), None) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                return Err(Refusal::Usage);
            };
            if ![x, y, z].iter().all(|value| value.is_finite()) {
                return Err(Refusal::Usage);
            }
            Ok(Command::Teleport { target, x, y, z })
        }
        "startrain" => match arguments {
            [] => Ok(Command::StartRain(1.0)),
            [percent]
                if !percent.is_empty() && percent.bytes().all(|byte| byte.is_ascii_digit()) =>
            {
                let intensity = percent
                    .parse::<f32>()
                    .map_err(|_| Refusal::InvalidRainIntensity)?;
                Ok(Command::StartRain((intensity / 100.0).clamp(0.0, 1.0)))
            }
            _ => Err(Refusal::InvalidRainIntensity),
        },
        "stoprain" if arguments.is_empty() => Ok(Command::StopRain),
        "stoprain" => Err(Refusal::StopRainUsage),
        "startstorm" => {
            let duration = match arguments {
                [] => Some(24.0),
                [hours] if !hours.is_empty() && hours.bytes().all(|byte| byte.is_ascii_digit()) => {
                    hours.parse::<f32>().ok().filter(|value| value.is_finite())
                }
                _ => None,
            };
            duration
                .map(|hours| Command::StartStorm(hours.max(1.0)))
                .ok_or(Refusal::WeatherUsage("Usage: startstorm [hours]"))
        }
        "stopweather" if arguments.is_empty() => Ok(Command::StopWeather),
        "stopweather" => Err(Refusal::WeatherUsage("Usage: stopweather")),
        "gunshot" if arguments.is_empty() => Ok(Command::Gunshot),
        "gunshot" => Err(Refusal::WeatherUsage("Place a gunshot sound on a random player")),
        "chopper" => Ok(Command::Chopper(
            (!arguments.is_empty()).then(|| arguments.join(" ")),
        )),
        "alarm" if arguments.is_empty() => Ok(Command::Alarm),
        "alarm" => Err(Refusal::WeatherUsage("Sound a building alarm at the Admin's position. (Must be in a room)")),
        "lightning" => Ok(Command::Lightning(
            (!arguments.is_empty()).then(|| arguments.join(" ")),
        )),
        "thunder" => Ok(Command::Thunder(
            (!arguments.is_empty()).then(|| arguments.join(" ")),
        )),
        other => Err(Refusal::Unknown(other.to_owned())),
    }
}

pub fn split_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut started = false;
    for ch in line.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            ' ' if !quoted => {
                if started {
                    words.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            other => {
                current.push(other);
                started = true;
            }
        }
    }
    if started {
        words.push(current);
    }
    words
}

/// The capabilities a command needs: teleporting someone else needs the second one as well.
pub fn required(command: &Command, caller: Caller<'_>) -> Vec<&'static str> {
    match command {
        Command::Lightning(_) | Command::Alarm | Command::Chopper(_) | Command::Gunshot => {
            vec!["MakeEventsAlarmGunshot"]
        }
        Command::StartRain(_)
        | Command::StopRain
        | Command::StartStorm(_)
        | Command::StopWeather
        | Command::Thunder(_) => vec![START_STOP_RAIN],
        Command::Teleport { target, .. } => {
            let mut needed = vec![TELEPORT_TO_COORDINATES];
            let other = match (target, caller) {
                (Some(target), Caller::Player(me)) => target != me,
                _ => false,
            };
            if other {
                needed.push(TELEPORT_PLAYER_TO_ANOTHER_PLAYER);
            }
            needed
        }
    }
}

/// Whether `caller` holds every capability in `needed`.
pub fn allowed(store: &dyn Store, caller: Caller<'_>, needed: &[&str]) -> bool {
    match caller {
        Caller::Console => true,
        Caller::Player(username) => {
            let held = capabilities_of(store, username);
            needed
                .iter()
                .all(|need| held.iter().any(|have| have == need))
        }
    }
}

fn text(store: &dyn Store, key: &str) -> Option<String> {
    store
        .meta(key)
        .and_then(|bytes| String::from_utf8(bytes).ok())
}

/// The capabilities of an account's role (none for an account with no role).
pub fn capabilities_of(store: &dyn Store, username: &str) -> Vec<String> {
    let Some(role) = text(store, &format!("role:{username}")) else {
        return Vec::new();
    };
    text(store, &format!("capabilities:{role}"))
        .map(|list| {
            list.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Give an account a role.
pub fn assign_role(store: &mut dyn Store, username: &str, role: &str) -> io::Result<()> {
    store.set_meta(&format!("role:{username}"), role.as_bytes())
}

/// Grant a capability to a role.
pub fn grant(store: &mut dyn Store, role: &str, capability: &str) -> io::Result<()> {
    let key = format!("capabilities:{role}");
    let mut list = text(store, &key).unwrap_or_default();
    if !list.lines().any(|line| line.trim() == capability) {
        if !list.is_empty() {
            list.push('\n');
        }
        list.push_str(capability);
    }
    store.set_meta(&key, list.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_persist::MemoryStore;

    #[test]
    fn both_names_take_one_comma_separated_argument() {
        let expect = Command::Teleport {
            target: None,
            x: 10.5,
            y: -3.0,
            z: 1.0,
        };
        assert_eq!(parse("/teleportto 10.5,-3,1"), Ok(expect.clone()));
        assert_eq!(parse("/tpto 10.5,-3,1"), Ok(expect));
    }

    #[test]
    fn a_quoted_username_is_one_word() {
        assert_eq!(
            parse("/tpto \"Some One\" 1,2,0"),
            Ok(Command::Teleport {
                target: Some("Some One".to_owned()),
                x: 1.0,
                y: 2.0,
                z: 0.0
            })
        );
    }

    #[test]
    fn bad_arguments_and_unknown_names_are_refused() {
        assert_eq!(parse("/tpto 1,2"), Err(Refusal::Usage));
        assert_eq!(parse("/tpto 1 2 3"), Err(Refusal::Usage));
        assert_eq!(parse("/tpto a,b,c"), Err(Refusal::Usage));
        assert_eq!(parse("/tpto"), Err(Refusal::Usage));
        assert_eq!(parse("/fly 1,2,3"), Err(Refusal::Unknown("fly".to_owned())));
    }

    #[test]
    fn rain_takes_optional_integer_percent_and_uses_its_own_capability() {
        assert_eq!(parse("/startrain"), Ok(Command::StartRain(1.0)));
        assert_eq!(parse("startrain 85"), Ok(Command::StartRain(0.85)));
        assert_eq!(parse("startrain 101"), Ok(Command::StartRain(1.0)));
        assert_eq!(parse("startrain 0.5"), Err(Refusal::InvalidRainIntensity));
        assert_eq!(parse("stoprain 50"), Err(Refusal::StopRainUsage));
        let stop = parse("/stoprain").unwrap();
        assert_eq!(required(&stop, Caller::Player("bob")), [START_STOP_RAIN]);
    }

    #[test]
    fn storm_duration_defaults_and_thunder_accepts_a_username() {
        assert_eq!(parse("startstorm"), Ok(Command::StartStorm(24.0)));
        assert_eq!(parse("/startstorm 0"), Ok(Command::StartStorm(1.0)));
        assert_eq!(parse("/startstorm 2"), Ok(Command::StartStorm(2.0)));
        assert!(parse("startstorm -3").is_err());
        assert_eq!(parse("stopweather"), Ok(Command::StopWeather));
        assert_eq!(parse("thunder"), Ok(Command::Thunder(None)));
        assert_eq!(
            parse("thunder \"Some One\""),
            Ok(Command::Thunder(Some("Some One".into())))
        );
    }

    #[test]
    fn nobody_is_allowed_by_default_and_the_console_always_is() {
        let store = MemoryStore::new();
        assert!(!allowed(
            &store,
            Caller::Player("a"),
            &[TELEPORT_TO_COORDINATES]
        ));
        assert!(allowed(&store, Caller::Console, &[TELEPORT_TO_COORDINATES]));
    }

    #[test]
    fn a_role_with_the_capability_may_teleport_itself_but_not_others() {
        let mut store = MemoryStore::new();
        assign_role(&mut store, "obs", "observer").unwrap();
        grant(&mut store, "observer", TELEPORT_TO_COORDINATES).unwrap();
        let me = parse("/tpto 1,2,3").unwrap();
        let other = parse("/tpto \"b\" 1,2,3").unwrap();
        let caller = Caller::Player("obs");
        assert!(allowed(&store, caller, &required(&me, caller)));
        assert!(!allowed(&store, caller, &required(&other, caller)));
        grant(&mut store, "observer", TELEPORT_PLAYER_TO_ANOTHER_PLAYER).unwrap();
        assert!(allowed(&store, caller, &required(&other, caller)));
        let myself = parse("/tpto \"OBS\" 1,2,3").unwrap();
        assert_eq!(required(&myself, caller), vec![TELEPORT_TO_COORDINATES, TELEPORT_PLAYER_TO_ANOTHER_PLAYER]);
        let exact = parse("/tpto obs 1,2,3").unwrap();
        assert_eq!(required(&exact, caller), vec![TELEPORT_TO_COORDINATES]);
    }
}
