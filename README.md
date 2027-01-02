<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)"
            srcset=".github/branding/necrod-dark.svg">
    <source media="(prefers-color-scheme: light)"
            srcset=".github/branding/necrod-light.svg">
    <img alt="Necrod"
         src=".github/branding/necrod-light.svg"
         width="300">
  </picture>
</p>

# Necrod

**v0.3.0 · Public Alpha**

Necrod is an independent multiplayer server for **Project Zomboid 42.23.0**,
written in Rust. It serves the map, runs the world simulation and saves
characters and world state in SQLite. Players join by direct IP using the
game's **no-Steam** mode. Everyone playing needs their own copy of the game.

[Watch Necrod in Action](https://www.youtube.com/watch?v=xXK0nNXIR7I) ·
[Necrod-Sync on Steam Workshop](https://steamcommunity.com/sharedfiles/filedetails/?id=3865293048) ·
[Voice Chat Fix on Steam Workshop](https://steamcommunity.com/sharedfiles/filedetails/?id=3865842964) ·
[License summary](LICENSE-SUMMARY.md)

This is a source-available community project. It is unofficial and has no
affiliation with or endorsement from The Indie Stone. See
[third-party notices](THIRD_PARTY_NOTICES.md) for the separate terms covering
Project Zomboid files and dependencies.

## What's new in 0.3.0

- **World time and weather.** New worlds remember the starting year, month,
  day and time. Fishing nets and animal records follow the saved calendar.
  Changes to day, weather and fog cycles reach connected players.
- **Farming.** Rain cover, soil, seasons, nearby plants and pests affect
  crops. An eligible player who finishes harvesting can earn farming XP
  even if someone else planted the crop.
- **Loot and equipment.** Rooms remember visits made before loot respawn
  was enabled. Container loot can vary in remaining uses, condition and
  sharpness. Weapon wear persists across sessions.
- **Vehicles.** Engines crank before they start and can fail or retry.
  Switching pumps to unlimited fuel and back preserves finite reserves.
- **Survival.** Reading takes time and repeat reads respect saved cooldowns.
  Recipe magazines teach recipes on completion. Disabling sleep leaves
  current sleepers free to wake normally.
- **Wildlife.** New areas can generate migration routes from the world seed.
  Tracks and discoveries persist. Predator settings affect roosts.

### Upgrading from 0.2.0

Run `save` and `quit` on the old server and wait for it to exit. Back up
the entire save directory, including settings. Extract the new server and
assets together into a fresh directory. Start with a copy of the save and
check the date and player accounts before reopening the server.

The first load keeps the saved start month, fills in the earlier default
date and time, and adjusts fishing timers to the saved calendar. To roll
back, stop the new server and restore both the 0.2.0 files and the untouched
backup. Changes made after the backup will be lost.

## Run a server

Use the **Windows x86-64** or **Linux x86-64 GNU** server archive. Extract the
whole archive into a writable directory. Keep the executable, `assets/`,
`notices/` and license documents together. Start in the extracted directory.
The first launch loads the world data and creates `necrod-save/save.db`.

**Windows PowerShell**

```powershell
.\necrod.exe 127.0.0.1:16261
```

**Linux**

```sh
chmod +x ./necrod
./necrod 127.0.0.1:16261
```

Omit the address to listen on `127.0.0.1` using `DefaultPort` from
`ServerOptions.ini` (16261 by default). This accepts connections from this
computer only. An explicit address and port override that setting.
Wait for the game data summary and the listening message. Type commands
in the same terminal. Use `save` for
a checkpoint and `quit` for a final save and graceful shutdown. Wait for the
process to exit before replacing files or copying a world.

### Connect a player

1. Select the matching Project Zomboid build. Launch the client with
   `-nosteam`. If you use Steam to start the game, enter that flag in the
   game's launch options.
2. In **Join**, add a favorite with IP `127.0.0.1` for a local test and
   port `16261`. For a remote server, use its reachable address and port.
3. Choose a server-specific username and password. With open registration
   disabled, ask the operator to create your account first.
4. Connect and create your character. Use the same account on later visits.

Standard clients can connect without mods. Steam server authentication and
Steam server discovery are outside this release.

### Client mods and voice chat

**For a 1,000-player server with voice enabled, require players to install
[Voice Chat Fix](https://steamcommunity.com/sharedfiles/filedetails/?id=3865842964).**
It prevents a client error that can occur when the voice thread reads the
player list during joins, departures or reconnects. Only clients that load
the fix benefit. Necrod does not enforce installation at login. If your
group cannot install it, set `VoiceEnable=false` in
`necrod-save/ServerOptions.ini` and restart the server.

[Necrod-Sync](https://steamcommunity.com/sharedfiles/filedetails/?id=3865293048)
is optional. It negotiates enhanced movement updates independently of
Voice Chat Fix. Both mods run on the client and use the regular
[ZombieBuddy](https://steamcommunity.com/workshop/filedetails/?id=3619862853)
release. Players can use either mod or both.

**Updating Necrod-Sync for `-nosteam`**

Refresh the local copy of `3865293048/mods/NecrodMovementPacing` from
`steamapps/workshop/content/108600/` in your Zomboid mods directory.
Keep the folder name and both the `42` and `common` subdirectories.
The new mod ID is `Necrod-Sync`. Check that it and ZombieBuddy are enabled
after updating, then restart the game.

On compatible servers, Sync forwards selected admin actions such as
Shift-removing ramps, editing locks and changing building alarms.
For selected-zombie commands, the administrator and the client currently
simulating that zombie both need updated Sync. The server checks permissions
on each request. Installing Sync grants no administrative permissions.

**Voice Chat Fix setup for `-nosteam`**

1. Subscribe to Voice Chat Fix and ZombieBuddy. Follow ZombieBuddy's
   installation instructions for your platform.
2. Under `steamapps/workshop/content/108600/`, copy
   `3865842964/mods/VoiceChatFix` and `3619862853/mods/ZombieBuddy` into
   your local `Zomboid/mods/` directory. Preserve the `42` and `common`
   subfolders. Refresh these local copies after Workshop updates.
3. Enable both ZombieBuddy and Voice Chat Fix in the **Mods** menu, restart
   the game and review the Java mod approval prompt. On build 42.23.0,
   check the client console for `VoiceChatFix 1.0.0 armed on 42.23.0`.

### Configure a private group

Before sharing the address, create `necrod-save/ServerOptions.ini`.
The following example allows registered accounts only, with PvP disabled.

```ini
Open=false
Public=false
MaxPlayers=8
PVP=false
VoiceEnable=true
SaveWorldEveryMinutes=10
BackupsOnStart=true
BackupsCount=5
```

Restart with the file in place. In the **server console**, replace the
example name and password placeholder with your own values. Give the
admin role only to the intended operator.

```text
adduser Alex <unique-server-password>
setrole Alex admin
save
```

Use `setpassword Alex <new-password>` to reset a password. Restrict access
to the operator terminal and configuration files. The console has full
privileges. Keep passwords, logs, backups and live databases out of Git.

For LAN play bind to the server's LAN address, for example
`192.168.1.20:16261`. To listen on all IPv4 interfaces use
`0.0.0.0:16261`. Allow the selected **UDP** port only from the networks you
intend to serve. For incoming connections through NAT, forward the same UDP
port to the host. Players enter the reachable address. The `Public` option
does not control network access. Leave RCON disabled unless you need
remote administration.

## World and configuration reference

### Environment variables

Set these in the environment that launches Necrod. Relative paths start
from the server's working directory.

| Variable | Default | Purpose |
|---|---|---|
| `NECROD_SAVE` | `necrod-save/save.db` | SQLite file for the world and accounts |
| `NECROD_MEDIA` | Automatic | Directory containing `maps/`, `scripts/` and other game data |
| `NECROD_MAP` | Muldraugh, KY | Map name for an explicit world selection |
| `NECROD_SEED` | Built-in constant | Container loot seed for a new world (unsigned 64-bit decimal integer) |

Use a different save directory and port for each instance. Keep the seed,
map and required assets consistent when reopening a save. The default media
search starts from the working directory and executable, checking their
ancestors for `assets/` or `Client/media/`. A media override affects runtime
loading. The build still requires the source tree's `assets/` directory.

### Configuration files

Place these files beside the save database, in `necrod-save/` by default.
If you set `NECROD_SAVE`, use the directory containing that database.

| File | Default | Purpose |
|---|---|---|
| `ServerOptions.ini` | Built-in options | Server settings, one key and value per line |
| `SandboxVars.lua` | Installed preset | Sandbox overrides, including zombie population |
| `options.ini` | English | Server-side language, for example `language=EN` |

#### ServerOptions.ini

| Server option | Default | Meaning |
|---|---|---|
| `DefaultPort` | 16261 | UDP port when no command line address is supplied. Restart to change the listening port. |
| `BadWordListFile` | Empty | File of terms to filter in account names and chat |
| `GoodWordListFile` | Empty | File of exceptions to the word filter |
| `Open` | true | Allow new accounts to register |
| `MaxPlayers` | 32 | Configured slots, 1–1,000. Actual capacity depends on the workload. |
| `MaxPacketsPerSecond` | 300 | Packet rate setting, 100–1,000 |
| `UploadMbps` | 0 | Positive values budget part of host upload for movement updates |
| `VoiceEnable` | true | In-game voice. See [client setup for large servers](#client-mods-and-voice-chat). |
| `PVP` | true | Global player-versus-player setting |
| `PauseEmpty` | true | Pause when no players are connected |
| `SaveWorldEveryMinutes` | 0 | Additional scheduled world checkpoints, disabled at zero |
| `BackupsOnStart` | true | Rotate startup backups of an existing world |

Keep word lists beside `ServerOptions.ini` or in a subdirectory. Use relative
filenames such as `filters/blocked.txt` and write one term per line in UTF-8.
Clients can see the configured filenames. Restart after changing either
list or its path. `reloadoptions` alone leaves the active word lists unchanged.

For the full set of parsed options see
[the option definitions](crates/nec-server/src/game/services/options.rs).
Use `reloadoptions` for supported runtime changes. Restart for startup-only
settings. A server crash may roll back recent changes still queued for disk.
For an offline backup, shut down cleanly and copy the whole save directory
including configuration. Test restoration in a separate directory.

## Build from source

Use Rust 1.90.0, Cargo and a native C toolchain. On Windows use the x64
MSVC toolchain and Visual Studio C++ Build Tools with a Windows SDK. On
Linux install a C compiler, linker and build utilities such as Debian's
`build-essential`. The workspace builds Lua and SQLite from bundled crate
sources. The first Cargo run needs access to the locked dependencies.

Run these commands from the repository root with the assets present.

```sh
cargo build --release --locked -p nec-server
cargo test --locked --workspace --no-fail-fast
python ci/smoke.py target/release assets
```

On Linux use `python3` if needed. The smoke check uses Python 3, a temporary
database and a loopback socket. It creates an account, checkpoints the
world, exits, restarts, updates the saved account and verifies database
integrity. The Windows and Linux CI jobs run the build and these checks.
Run `target/release/necrod` or `target\release\necrod.exe` from the repository
root. The extracted server packages need neither Cargo nor Python.

## Architecture

| Component | Responsibility |
|---|---|
| [nec-raknet](crates/nec-raknet/src) | UDP handshake, ordering, reliability, fragmentation and acknowledgements |
| [nec-proto](crates/nec-proto/src) | Application packet encoding and decoding, character records and world transfer |
| [nec-world](crates/nec-world/src) | Map cells, tile definitions and chunk lookups |
| [nec-game](crates/nec-game/src) | Game data, item rules, recipes, condition, inventory and population logic |
| [nec-server](crates/nec-server/src) | Session lifecycle, gameplay authority, network dispatch, interest management, streaming and operator commands |
| [nec-persist](crates/nec-persist/src) | SQLite storage, ordered background writes, checkpoints and recovery |
| nec-wire, nec-sim, nec-lua | Reserved workspace crates. Current logic lives in the active crates above. |

Incoming datagrams pass through the transport and application decoders.
The server validates actions against the live world, updates memory and
routes changes to relevant peers. Chunk workers prepare map data separately.
An ordered writer persists changes in the background. Explicit saves and
graceful shutdown wait for the pending writes and a final world checkpoint.

## Compatibility and participation

This release targets a specific game build. Other versions, arbitrary mods
and importing worlds from the original dedicated server are outside the
verified setup. Keep a separate backup before trying an update.

See [CONTRIBUTING.md](CONTRIBUTING.md) to submit changes or report a security
issue privately. Read [LICENSE.md](LICENSE.md) before hosting a modified
version for others, redistributing a build or offering a commercial service.
Contributions require the [CLA](CLA.md) before merge.
