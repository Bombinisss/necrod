//! Dedicated 42.23.0 editor operations. The cursor requests an edit. Only
//! committed topology rows determine what nearby players and late joiners see.
use super::{
    Argument, Arguments, At, BuildJob, Form, Game, Object, PacketType, Reader, SpecialBuild, Target,
};
use nec_persist::{Key, StoreWrite};
use nec_proto::table::{Command, Value};
use std::io;

const EDITOR_TILES: &str = "map:editor-tiles:";

#[derive(Clone, Copy)]
pub(super) struct Ramp {
    base: i32,
    remove: bool,
}

impl Ramp {
    // ISBuildRampCursor always anchors the run at its maximum coordinate.
    fn segments(self, (x, y, z): At) -> impl Iterator<Item = (At, i32)> {
        (0..20).map(move |i| {
            let d = if self.base % 48 == 0 { i } else { 19 - i };
            (
                if self.base < 48 {
                    (x, y - d, z)
                } else {
                    (x - d, y, z)
                },
                self.base + i,
            )
        })
    }
}

pub(super) fn plain(id: i32, sprite: i32, name: String) -> Object {
    Object {
        id,
        sprite,
        name,
        health: 100,
        max_health: 100,
        form: Form::Furniture { storage: None },
    }
}

impl Game {
    pub(super) fn load_editor_tiles(&mut self) -> io::Result<()> {
        let Some(map) = self.map.as_ref() else {
            return Ok(());
        };
        for (_, bytes) in self.inventory.store().meta_entries(EDITOR_TILES)? {
            let (at, names): (At, Vec<String>) = serde_json::from_slice(&bytes)?;
            let sprites = names
                .iter()
                .map(|name| {
                    map.tiles().sprite_id(name).ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("missing editor sprite {name}"),
                        )
                    })
                })
                .collect::<io::Result<Vec<_>>>()?;
            map.set_editor_tiles(at, sprites);
            self.topology.editor_tiles.insert(at, names);
        }
        Ok(())
    }

    // The chunk, collision map, lock/health state and native timed actions
    // must all resolve the same object. A generic built prop is insufficient.
    fn place_editor_object(&mut self, at: At, name: String, slot: usize, bytes: &[u8]) {
        use nec_game::object_state;
        use nec_proto::{
            inventory::{DoorSync, SyncIsoObject},
            map_object::{WindowSync, CLASS_DOOR, CLASS_WINDOW},
        };
        use nec_world::ObjectClass;
        let Some(map) = self.map.clone() else {
            return;
        };
        let Ok(index) = i8::try_from(slot) else {
            return;
        };
        let i = i16::from(index);
        let mut names = self
            .topology
            .editor_tiles
            .get(&at)
            .cloned()
            .unwrap_or_default();
        if names.len() >= 1024 {
            return;
        }
        names.push(name);
        let Some(sprites) = names
            .iter()
            .map(|name| map.tiles().sprite_id(name))
            .collect::<Option<Vec<_>>>()
        else {
            return;
        };
        let (x, y, z) = at;
        let Ok(payload) = serde_json::to_vec(&(at, &names)) else {
            return;
        };
        let write = StoreWrite::put(Key::Meta(format!("{EDITOR_TILES}{x}:{y}:{z}")), payload);
        let mut writes = vec![write];
        // Client brush placement builds an object locally. Send the actual
        // initial lock state rather than leaving each client's random roll
        // in effect until the square is streamed again.
        let sprite = sprites[names.len() - 1];
        let sync = match map.tiles().class_of(sprite) {
            Some(ObjectClass::Door(door)) => {
                let Ok(Some(state)) = self.prepare_building_door(&map, at, i, door) else {
                    return;
                };
                writes.push(object_state::door_with_sheet(
                    at,
                    i,
                    state,
                    Some(door.health),
                    0,
                ));
                let (open, locked, locked_by_key, _) = state;
                let body = DoorSync {
                    open,
                    locked,
                    locked_by_key,
                    was_trying_toggle_locked: false,
                    was_trying_toggle_barricaded: false,
                    health: door.health,
                    last_player: -1,
                    has_parts: false,
                };
                Some((CLASS_DOOR, body.encode()))
            }
            Some(ObjectClass::Window(tile)) => {
                let damage = tile.authored_damage(sprite);
                let locked = self.aperture_rng(at, i).below(100)
                    < crate::game::building_keys::window_lock_chance(self.sandbox.locked_houses);
                let state = WindowSync {
                    open: false,
                    locked,
                    destroyed: damage.is_some(),
                    perma_locked: tile.perma_locked,
                    glass_removed: damage.unwrap_or(false),
                    health: nec_game::map_objects::WINDOW_HEALTH,
                };
                writes.push(object_state::window_sync_write(at, i, &state));
                Some((CLASS_WINDOW, state.encode()))
            }
            _ => None,
        };
        if self.inventory.apply_item_edits(&[], writes).is_err() {
            return;
        }
        map.set_editor_tiles(at, sprites);
        self.topology.editor_tiles.insert(at, names);
        self.invalidate_redistribution_collision(at);
        self.announce_m8_square(at, PacketType::AddObjectToMap, bytes.to_owned());
        if let Some((class_id, body)) = sync {
            let packet = SyncIsoObject {
                x,
                y,
                z,
                index,
                class_id,
                exist: 1,
                state: 0,
                body,
            };
            self.announce_m8_square(at, PacketType::SyncIsoObject, packet.encode());
        }
        self.publish_region_changes(&[at]);
    }

    pub(in crate::game) fn negotiate_world_edit(&mut self, actor: i16, command: &Command) {
        if command.verb == "EditZombieV1" {
            self.editor_zombie(actor, command);
            return;
        }
        if command.verb == "SetAlarmV1" {
            self.editor_set_alarm(actor, command);
            return;
        }
        if command.verb == "EditBodyV1" {
            self.editor_body(actor, command);
            return;
        }
        if command.verb == "CreateMannequinV1" {
            self.create_editor_mannequin(actor, command);
            return;
        }
        if command.verb == "SetPropertyV1" {
            self.editor_property(actor, command);
            return;
        }
        if !command.args.is_empty() {
            return;
        }
        // Capability negotiation is per connection, independent of role. An
        // administrator can be promoted or demoted after joining.
        let mut baseline = false;
        let response = match command.verb.as_str() {
            "RequestZombieV1" => {
                self.topology.zombie_editors.insert(actor);
                "EnableZombieV1"
            }
            "RequestRampV1" => {
                self.topology.ramp_editors.insert(actor);
                "EnableRampV1"
            }
            "RequestPropertiesV1" => {
                baseline = self.topology.property_editors.insert(actor);
                "EnablePropertiesV1"
            }
            _ => return,
        };
        let mut args = vec![(Value::Text("version".into()), Value::Number(1.0))];
        if response == "EnablePropertiesV1" {
            args.push((Value::Text("panels".into()), Value::Number(1.0)));
            args.push((Value::Text("doorKeys".into()), Value::Number(1.0)));
            args.push((Value::Text("compost".into()), Value::Number(1.0)));
            args.push((Value::Text("bodies".into()), Value::Number(1.0)));
            args.push((Value::Text("alarms".into()), Value::Number(1.0)));
            if !self.topology.mannequins.is_empty() {
                args.push((Value::Text("mannequins".into()), Value::Number(1.0)));
            }
        }
        let reply = Command {
            slot: 0,
            module: "NecrodWorldEdit".into(),
            verb: response.into(),
            args,
        };
        self.push(
            Target::Player(actor),
            PacketType::ClientCommand,
            reply.encode_server(),
        );
        if baseline {
            self.editor_alarm_baseline(actor);
        }
    }

    // Stock's debug setters only change a Lua user's local IsoObject. Take
    // absolute field values (safe to repeat), never a client-supplied state
    // blob. Resolve the real slot and retain unrelated fields on the server.
    fn editor_property(&mut self, actor: i16, command: &Command) -> Option<()> {
        use nec_game::object_state;
        use nec_proto::{
            inventory::{DoorSync, SyncIsoObject},
            map_object::{CLASS_DOOR, CLASS_WINDOW},
        };
        use nec_world::{DoorKind, ObjectClass};
        if command.args.len() != 7
            || !self.topology.property_editors.contains(&actor)
            || !self.has_capability(actor, "UseDebugContextMenu")
            || self.dead.contains(&actor)
            || self.pending_player_deaths.contains_key(&actor)
        {
            return None;
        }
        let at = (
            command.integer("x")?,
            command.integer("y")?,
            command.integer("z")?,
        );
        let (x, y, z) = at;
        let index = u8::try_from(command.integer("index")?).ok()?;
        if index > 127
            || !(-32..32).contains(&z)
            || !self.near_site(actor, at, 24.0)
            || !self.house_interaction_allowed(actor, x, y)
            || self.fires.burnt_sprite(at, index.into()).is_some()
        {
            return None;
        }
        let field = command.text("field")?;
        if field == "MannequinSetScript" {
            return self.edit_mannequin(at, index.into(), command.text("sprite")?, command.text("value")?);
        }
        if field == "SetCompost" {
            let &Value::Number(amount) = Value::get(&command.args, "value")? else { return None };
            return self.set_editor_compost(at, index.into(), command.text("sprite")?, amount);
        }
        let site = self.site(at)?;
        let sprite = *site.sprites.get(usize::from(index))?;
        let tiles = self.map.as_ref()?.tiles();
        let visible = tiles.sprite_id(command.text("sprite")?)?;
        if matches!(field, "SetDoorKeyID" | "SetDoorKeyIDBuilding" | "SetDoorKeyIDRandom") {
            let ObjectClass::Door(door) = tiles.class_of(sprite)? else { return None };
            if door.kind != DoorKind::Plain || self.dynamic_object(at, index.into()).is_some() {
                return None;
            }
            return self.assign_editor_key(at, index.into(), door.clone(), visible, field, command.integer("value")?);
        }
        if field.starts_with("WindowAdd") || field.starts_with("WindowRemove") {
            let north=match tiles.class_of(sprite)? {
                ObjectClass::Window(tile) if visible==tile.closed_sprite || [tile.open_sprite,tile.smashed_sprite,tile.glass_removed_sprite].contains(&Some(visible))=>tile.north,
                ObjectClass::WindowFrame{north} if visible==sprite && !site.sprites.iter().any(|&s|matches!(tiles.class_of(s),Some(ObjectClass::Window(w)) if w.north==*north)) => *north,
                _=>return None,
            };
            return self.editor_barricade(actor, at, north, field, command.integer("value")?);
        }
        let Value::Bool(value) = Value::get(&command.args, "value")? else {
            return None;
        };
        let i = i16::from(index);
        let (write, class_id, body) = match tiles.class_of(sprite)? {
            ObjectClass::Door(door) if field == "DoorLock" && door.kind == DoorKind::Plain => {
                let (open, _, _, key) = self.door_state(at, i, door);
                if visible
                    != if open {
                        door.open_sprite
                    } else {
                        door.closed_sprite
                    }
                {
                    return None;
                }
                let store = self.inventory.store();
                let health = object_state::door_health_of(store, at, i).unwrap_or(door.health);
                let by_key = *value && key != -1;
                let write = object_state::door_with_sheet(
                    at,
                    i,
                    (open, *value, by_key, key),
                    Some(health),
                    object_state::door_flags(store, at, i),
                );
                let body = DoorSync {
                    open,
                    locked: *value,
                    locked_by_key: by_key,
                    health,
                    was_trying_toggle_locked: false,
                    was_trying_toggle_barricaded: false,
                    last_player: -1,
                    has_parts: false,
                };
                (write, CLASS_DOOR, body.encode())
            }
            ObjectClass::Window(tile) => {
                let mut state = self.authored_window_state(at, i, tile.perma_locked);
                let expected = if state.glass_removed {
                    tile.glass_removed_sprite
                } else if state.destroyed {
                    tile.smashed_sprite
                } else if state.open {
                    tile.open_sprite
                } else {
                    Some(tile.closed_sprite)
                };
                if visible != expected.unwrap_or(tile.closed_sprite) {
                    return None;
                }
                match field {
                    "WindowLock" => state.locked = *value,
                    "WindowPermLock" => state.perma_locked = *value,
                    "WindowSmash" if !*value || tile.smashed_sprite.is_some() => {
                        state.destroyed = *value;
                        state.glass_removed = false;
                        if !*value {
                            state.health = nec_game::map_objects::WINDOW_HEALTH;
                        }
                    }
                    "WindowGlassRemoved"
                        if state.destroyed && (!*value || tile.glass_removed_sprite.is_some()) =>
                    {
                        state.glass_removed = *value
                    }
                    _ => return None,
                }
                (
                    object_state::window_sync_write(at, i, &state),
                    CLASS_WINDOW,
                    state.encode(),
                )
            }
            _ => return None,
        };
        self.inventory.apply_item_edits(&[], vec![write]).ok()?;
        self.invalidate_redistribution_collision(at);
        let packet = SyncIsoObject {
            x,
            y,
            z,
            index: index as i8,
            class_id,
            exist: 1,
            state: 0,
            body,
        };
        self.announce_m8_square(at, PacketType::SyncIsoObject, packet.encode());
        self.publish_region_changes(&[at]);
        Some(())
    }

    pub(super) fn ramp_request(
        &self,
        actor: i16,
        id: u8,
        at: At,
        args: &Arguments,
    ) -> Option<BuildJob> {
        let Argument::Table(fields) = Argument::named(args, "Arguments")? else {
            return None;
        };
        if fields.len() != 2
            || !matches!(Argument::named(fields,"character")?, Argument::Player(p,0) if *p==actor)
        {
            return None;
        }
        let Argument::Text(direction) = Argument::named(fields, "which")? else {
            return None;
        };
        let base = match direction.as_str() {
            "north20" => 0,
            "south20" => 24,
            "west20" => 48,
            "east20" => 72,
            _ => return None,
        };
        // BuildAction.write transmits the cursor's optional name alongside
        // constructor arguments. Vanilla has no name and sends no Shift bit.
        let remove = match Argument::named(args, "Name") {
            None if args.len() == 2 => false,
            Some(Argument::Text(name)) if name == "Necrod.RemoveRampV1" && args.len() == 3 => true,
            _ => return None,
        };
        Some(BuildJob {
            actor,
            id,
            at,
            recipe: String::new(),
            north: base < 48,
            sprite: self
                .map
                .as_ref()?
                .tiles()
                .sprite_id(&format!("ramps_01_{base}"))?,
            open_sprite: None,
            due: 0,
            material_sources: Vec::new(),
            entity_recipe: false,
            special: Some(SpecialBuild::Ramp(Ramp { base, remove })),
        })
    }

    pub(super) fn ramp_allowed(&self, job: &BuildJob, ramp: &Ramp) -> bool {
        !self.dead.contains(&job.actor)
            && self.has_capability(job.actor, "UseDebugContextMenu")
            && (!ramp.remove || self.topology.ramp_editors.contains(&job.actor))
            && self.near_site(job.actor, job.at, 24.0)
            && ramp
                .segments(job.at)
                .all(|((x, y, _), _)| self.house_interaction_allowed(job.actor, x, y))
    }

    pub(super) fn finish_ramp(&mut self, job: &BuildJob, ramp: &Ramp) -> Result<(), &'static str> {
        if !self.ramp_allowed(job, ramp) {
            return Err("ramp permission or position changed");
        }
        let map = self.map.as_ref().ok_or("no map")?.clone();
        let tiles = map.tiles();
        let mut next = self.topology.next;
        let mut changes = Vec::new();
        let mut removed = Vec::new();
        let mut added = Vec::new();
        for (at, segment) in ramp.segments(job.at) {
            let site = self.site(at).ok_or("missing ramp square")?;
            let mut rows = self.objects_on_site(at);
            let name = format!("ramps_01_{segment}");
            let sprite = tiles.sprite_id(&name).ok_or("unknown ramp tile")?;
            let is_ramp = |row: &Object| {
                row.name.starts_with("ramps_01_")
                    && matches!(
                        row.form,
                        Form::Furniture { storage: None } | Form::Fixture { class: 0, .. }
                    )
                    && tiles.sprite_id(&row.name) == Some(row.sprite)
            };
            let mut indices: Vec<_> = rows
                .iter()
                .enumerate()
                .filter(|(_, r)| is_ramp(r))
                .map(|(i, _)| i)
                .collect();
            if !ramp.remove && indices.len() == 1 && rows[indices[0]].sprite == sprite {
                continue;
            }
            if ramp.remove && indices.is_empty() {
                continue;
            }
            while let Some(i) = indices.pop() {
                removed.push((at, site.dynamic_index(i)));
                rows.remove(i);
            }
            if !ramp.remove {
                next = next.checked_add(1).ok_or("object ids exhausted")?;
                let row = plain(next, sprite, name);
                added.push((at, site.dynamic_index(rows.len()), row.clone()));
                rows.push(row);
            }
            changes.push((at, rows));
        }
        if changes.is_empty() {
            return Ok(());
        }
        // One ordered write group, including intersecting runs. A failed
        // validation or submission must never publish a partial flight.
        self.commit_topologies(changes, &[], Vec::new())?;
        for (at, index) in removed {
            self.tell_topology_removed(at, index)
        }
        for (at, index, row) in added {
            self.tell_topology_added(at, index, &row)
        }
        Ok(())
    }

    // The packet index addresses the current object list. Storage uses the
    // original map slot even after other objects have been removed.
    pub(super) fn destroy_authored_tile(&mut self, at: At, index: i16, bytes: &[u8]) {
        let Ok(i) = usize::try_from(index) else {
            return;
        };
        let Some(site) = self.site(at) else { return };
        let Some(&sprite) = site.sprites.get(i) else {
            return;
        };
        let Some(map) = self.map.as_ref() else { return };
        let tiles = map.tiles();
        if site.dynamic_slot(i).is_some()
            || ((tiles.class_of(sprite).is_some() || tiles.containers_of(sprite).is_some())
                && !self.topology.editor_tiles.get(&at).is_some_and(|names| {
                    let end = site.legacy_object_index(site.sprites.len());
                    let slot = site.legacy_object_index(i);
                    slot < end
                        && end - slot <= names.len()
                        && tiles.sprite_id(&names[names.len() - (end - slot)]) == Some(sprite)
                }))
            || tiles.is_floor(sprite)
            || self.fires.burnt_sprite(at, i).is_some()
        {
            return;
        }
        let changes_region = tiles.region_properties(sprite) != 0;
        if self
            .commit_authored_object_removal(
                at,
                index,
                site.legacy_object_index(i),
                &[],
                Vec::new(),
                None,
            )
            .is_ok()
        {
            self.publish_editor_removal(at, i, bytes);
            if changes_region {
                self.publish_region_changes(&[at]);
            }
        }
    }

    pub(super) fn publish_editor_removal(&mut self, at: At, i: usize, bytes: &[u8]) {
        self.announce_m8_square(at, PacketType::SledgehammerDestroy, bytes.to_owned());
        for (owner, reply) in self.transactions.object_removed(at, i) {
            self.push(
                Target::Player(owner as i16),
                PacketType::ItemTransaction,
                reply.encode(),
            );
        }
    }

    pub(super) fn brush_tile(&mut self, actor: i16, bytes: &[u8]) {
        if !self.has_capability(actor, "AddItem") {
            return;
        }
        let mut r = Reader::new(bytes);
        let (Ok(x), Ok(y), Ok(z), Ok(name), Ok(())) =
            (r.f32(), r.f32(), r.f32(), r.utf(), r.finish())
        else {
            return;
        };
        if [x, y, z]
            .iter()
            .any(|v| !v.is_finite() || v.fract() != 0.0 || v.abs() > 100_000.0)
            || !(-32.0..32.0).contains(&z)
        {
            return;
        }
        let at = (x as i32, y as i32, z as i32);
        if !self.near_site(actor, at, 24.0) || !self.house_interaction_allowed(actor, at.0, at.1) {
            return;
        }
        let Some(map) = &self.map else { return };
        let tiles = map.tiles();
        let Some(sprite) = tiles.sprite_id(&name) else {
            return;
        };
        // Match the exact named sprite lookup, including rejecting numeric
        // aliases. Never downgrade a stateful object to a plain tile.
        if name.rsplit_once('_').is_none_or(|(_, i)| {
            i.parse::<u32>().is_err() || i.starts_with('+') || (i.starts_with('0') && i.len() > 1)
        }) {
            return;
        }
        let Some(site) = self.site(at) else { return };
        let mut rows = self.objects_on_site(at);
        if site.sprites.contains(&sprite) || rows.iter().any(|row| row.visible_sprite() == sprite) {
            return;
        }
        if let Some((script, direction)) = super::editor_mannequins::initial(&name) {
            let Some(id) = self.next_object_id() else { return };
            let Ok(index) = i16::try_from(site.dynamic_index(rows.len())) else { return };
            rows.push(plain(id, sprite, name));
            self.store_mannequin(at, index, rows, script, direction, Some(bytes));
            return;
        }
        if tiles.class_of(sprite).is_some() || tiles.containers_of(sprite).is_some() {
            // 130 appends on each client. Do not shift existing built or
            // generated objects underneath their in-use network indices.
            if rows.is_empty() && site.generated_nature == 0 && !site.sprites.is_empty() {
                self.place_editor_object(at, name, site.sprites.len(), bytes);
            }
            return;
        }
        let Some(id) = self.next_object_id() else {
            return;
        };
        rows.push(plain(id, sprite, name));
        if self.commit_topology(at, rows, &[], Vec::new()).is_ok() {
            self.announce_m8_square(at, PacketType::AddObjectToMap, bytes.to_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::fixtures::store_with_failure_injection;
    use nec_persist::SqliteStore;
    use std::path::Path;

    // 42.23.0, captured in 20261229-180335-edit-before, client slot 0, actor 0.
    fn packet(hex: &str) -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn native_editor_authority_atomicity_and_reload() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let db = std::env::temp_dir().join(format!(
            "necrod-editor-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let open = || {
            let (store, fail) =
                store_with_failure_injection(Box::new(SqliteStore::open(&db).unwrap()));
            let mut game = Game::new(data.inventory(store, 42));
            game.set_world(data.world.clone());
            game.load_topology(Some(&assets)).unwrap();
            game.setup_m7_options("", None, None).unwrap();
            game.load_services().unwrap();
            let login = nec_proto::Login {
                username: "brushuser".into(),
                password: crate::game::services::FIXTURE_VERIFIER.into(),
                client_version: "42.23.0".into(),
                auth_type: 1,
            };
            game.login_account(0, std::net::Ipv4Addr::LOCALHOST.into(), &login)
                .unwrap();
            game.prepare_character(0, "brushuser", 0, &[], &[], &[])
                .unwrap();
            game.mark_services_joined(0);
            game.slots.insert(0, 0);
            game.positions.insert(0, (10624.5, 10284.5, 0.0));
            (game, fail)
        };
        let (mut game, fail) = open();
        // Packet 130 from the native manager, 20261229-181750-edit2-restart.
        let fixtures = [
            packet("4625f4004620a80000000000000f63617270656e7472795f30315f3136"),
            packet("462600004620a80000000000001366697874757265735f646f6f72735f30315f30"),
            packet("462608004620a80000000000001566697874757265735f77696e646f77735f30315f30"),
            packet("462600004620b8000000000000166675726e69747572655f73746f726167655f30315f30"),
        ];
        let check_fixtures = |g: &Game| {
            for (p, kind, cap) in [
                ((10621, 10282, 0), "crate", 60),
                ((10624, 10286, 0), "wardrobe", 25),
            ] {
                let sq = g.site(p).unwrap();
                assert_eq!(sq.sprites.len(), 2);
                assert_eq!(
                    g.furniture_storage(sq.sprites[1]),
                    Some((kind.to_string(), cap))
                );
            }
            for (x, name) in [
                (10624, "fixtures_doors_01_0"),
                (10626, "fixtures_windows_01_0"),
            ] {
                let sq = g.site((x, 10282, 0)).unwrap();
                assert_eq!(sq.sprites.len(), 2);
                assert_eq!(Some(sq.sprites[1]), data.world.tiles().sprite_id(name));
            }
        };
        for bytes in &fixtures {
            game.brush_tile(0, bytes)
        }
        assert!(game.topology.editor_tiles.is_empty());
        assert!(game.object_rows((10621, 10282, 0)).is_empty());
        let north=packet("010100004625fc004620b00000000000000000000000020100045479706501001149534275696c6452616d70437572736f72010009417267756d656e747304000000020100096368617261637465720800000001000577686963680100076e6f7274683230");
        let mut erase = north.clone();
        erase[22] = 3;
        erase.push(1);
        nec_proto::services::put_utf(&mut erase, "Name");
        erase.push(1);
        nec_proto::services::put_utf(&mut erase, "Necrod.RemoveRampV1");
        let brush =
            packet("46260c004620b0000000000000177374726565745f6465636f726174696f6e5f30315f3135");
        let at = (10623, 10284, 0);
        let target = (10627, 10284, 0);
        let authored = (10625, 10283, 0);
        let destroy = packet("000029810000282b000001");
        let original = game.site(authored).unwrap().sprites;
        assert_eq!(
            original[1],
            data.world
                .tiles()
                .sprite_id("street_decoration_01_15")
                .unwrap()
        );
        game.on_thumpable_packet(0, PacketType::SledgehammerDestroy, &destroy);
        assert_eq!(game.site(authored).unwrap().sprites, original);
        let check = |g: &Game, present: bool| {
            for i in 0..20 {
                let rows = g.object_rows((at.0, at.1 - i, 0));
                assert_eq!(rows.len(), usize::from(present));
                if present {
                    assert_eq!(rows[0].name, format!("ramps_01_{i}"))
                }
            }
        };
        let request = |g: &mut Game, bytes: &[u8], state: u8| {
            g.outbox.clear();
            g.on_build_action(0, bytes);
            assert!(g
                .outbox
                .iter()
                .any(|p| p.kind == PacketType::BuildAction && p.payload[1] == state));
        };
        request(&mut game, &north, 0);
        game.on_thumpable_packet(0, PacketType::AddObjectToMap, &brush);
        assert!(game.object_rows(target).is_empty());
        // Stock 42.23.0, packet 205 from the first of six segments at
        // (10636,9454). The same message also appears on edit12.
        let bend = packet("0002e81000000000298c000024ee000000000000000100");
        let unbend = packet("00001c3b00000000298c000024ee000000000000000100");
        let run = |g: &Game| (9454..9460)
            .map(|y| g.site((10636, y, 0)).unwrap().sprites[1])
            .collect::<Vec<_>>();
        let before = run(&game);
        let bent: Vec<_> = (0x2e810..0x2e816).collect();
        let home = game.positions.insert(0, (10638., 9456., 0.)).unwrap();
        let display = (10639, 9454, 0);
        // Native brush 130 from edit14. Replacing a script must not leave
        // stale clothing in either the live inventory cache or the save.
        let mannequin = packet("46263c004613b8000000000000186c6f636174696f6e5f73686f705f6d616c6c5f30315f3635");
        game.set_outfits(data.outfit_items.clone(), data.population.table.clone());
        game.brush_tile(0, &mannequin);
        assert!(game.object_rows(display).is_empty());
        game.on_thumpable_packet(0, PacketType::UpdateItemSprite, &bend);
        assert_eq!(run(&game), before);
        game.console_command("setrole brushuser admin");
        assert!(game.has_capability(0, "UseDebugContextMenu"));
        let sprite = "location_shop_mall_01_65";
        fail();
        game.brush_tile(0, &mannequin);
        assert!(game.object_rows(display).is_empty());
        game.brush_tile(0, &mannequin);
        let durable = game.object_rows(display)[0].id;
        let clothes = |game: &mut Game| game.inventory.built_contents(durable).unwrap();
        assert_eq!(clothes(&mut game).kind, "mannequin");
        assert!(game.edit_mannequin(display, 1, sprite, "Invalid").is_none());
        assert!(game.edit_mannequin(display, 1, "other", "Wizard").is_none());
        game.edit_mannequin(display, 1, sprite, "MannequinSkeleton01").unwrap();
        assert!(clothes(&mut game).items.is_empty());
        fail();
        assert!(game.edit_mannequin(display, 1, sprite, "Wizard").is_none());
        assert!(clothes(&mut game).items.is_empty());
        game.edit_mannequin(display, 1, sprite, "Wizard").unwrap();
        let wizard = clothes(&mut game);
        assert!(!wizard.items.is_empty());
        let mut bad = bend.clone();
        bad[3] = 0xff;
        game.on_thumpable_packet(0, PacketType::UpdateItemSprite, &bad);
        game.on_thumpable_packet(0, PacketType::UpdateItemSprite, &bend[..22]);
        assert_eq!(run(&game), before);
        fail();
        game.on_thumpable_packet(0, PacketType::UpdateItemSprite, &bend);
        assert_eq!(run(&game), before);
        game.on_thumpable_packet(0, PacketType::UpdateItemSprite, &bend);
        game.on_thumpable_packet(0, PacketType::UpdateItemSprite, &bend);
        assert_eq!(run(&game), bent);
        game.on_thumpable_packet(0, PacketType::UpdateItemSprite, &unbend);
        assert_eq!(run(&game), before);
        assert!(game.topology.fence_sources.is_empty());
        let stage2 = packet("0002e83d00000000298c000024ee000000000000000100");
        let collapse = packet("0002e85d00000000298c000024ee000000000000000100");
        let pieces = |g: &Game| (10633..=10635)
            .flat_map(|x| [(x,9456,0),(x,9457,0)])
            .map(|at| g.object_rows(at).len()).sum::<usize>();
        game.on_thumpable_packet(0, PacketType::UpdateItemSprite, &bend);
        game.on_thumpable_packet(0, PacketType::UpdateItemSprite, &stage2);
        assert_eq!(run(&game)[0], 0x2e83d);
        fail();
        game.on_thumpable_packet(0, PacketType::UpdateItemSprite, &collapse);
        assert_eq!(run(&game)[0], 0x2e83d);
        assert_eq!(pieces(&game), 0);
        game.on_thumpable_packet(0, PacketType::UpdateItemSprite, &collapse);
        game.on_thumpable_packet(0, PacketType::UpdateItemSprite, &collapse);
        assert_eq!(run(&game)[0], 0x2e85d);
        assert_eq!(pieces(&game), 6);
        game.on_thumpable_packet(0, PacketType::UpdateItemSprite, &unbend);
        assert_eq!(pieces(&game), 0);
        assert_eq!(run(&game), before);
        game.on_thumpable_packet(0, PacketType::UpdateItemSprite, &bend);
        game.positions.insert(0, home);
        game.on_thumpable_packet(0, PacketType::UpdateItemSprite, &unbend);
        assert_eq!(run(&game), bent);
        fail();
        game.brush_tile(0, &fixtures[1]);
        assert!(game.topology.editor_tiles.is_empty());
        assert_eq!(game.site((10624, 10282, 0)).unwrap().sprites.len(), 1);
        for bytes in &fixtures {
            game.brush_tile(0, bytes);
            game.brush_tile(0, bytes);
        }
        check_fixtures(&game);
        let ask = Command {
            slot: 0,
            module: "NecrodWorldEdit".into(),
            verb: "RequestPropertiesV1".into(),
            args: vec![],
        };
        let mut prop = Command {
            verb: "SetPropertyV1".into(),
            args: vec![
                (Value::Text("x".into()), Value::Number(10626.)),
                (Value::Text("y".into()), Value::Number(10282.)),
                (Value::Text("z".into()), Value::Number(0.)),
                (Value::Text("index".into()), Value::Number(1.)),
                (
                    Value::Text("sprite".into()),
                    Value::Text("fixtures_windows_01_0".into()),
                ),
                (
                    Value::Text("field".into()),
                    Value::Text("WindowPermLock".into()),
                ),
                (Value::Text("value".into()), Value::Bool(true)),
            ],
            slot: 0,
            module: ask.module.clone(),
        };
        let win = (10626, 10282, 0);
        let native_key=packet("00000b6465627567416374696f6e000a676574446f6f724b65790100000004000001780140c4c00000000000000001790140c41500000000000000017a010000000000000000000005696e646578013ff0000000000000");
        let key_command = Command::decode(&native_key).unwrap();
        let door_at = (10624, 10282, 0);
        let lock = |g: &Game| {
            nec_game::object_state::door_of(g.inventory.store(), door_at, 1)
                .unwrap()
                .3
        };
        assert_eq!(lock(&game), -1);
        // Stock changeid frame 395. ObjectModData is a native edit, not a
        // negotiated client command. It must not be accepted from a user.
        let force = packet("010001000029800000282a00010000000100000a437573746f6d4c6f636b0301");
        let custom = |g: &Game| nec_game::object_state::custom_locked(g.inventory.store(), door_at, 1);
        assert!(game.editor_property(0, &prop).is_none());
        game.negotiate_world_edit(0, &ask);
        game.console_command("setrole brushuser user");
        assert!(!game.has_capability(0, "UseDebugContextMenu"));
        game.on_player_object_data(0, &force);
        assert!(!custom(&game));
        assert!(game.editor_key(0, &key_command).is_none());
        assert!(game.editor_property(0, &prop).is_none());
        game.console_command("setrole brushuser admin");
        prop.args[3].1 = Value::Number(-1.);
        game.outbox.clear();
        fail();
        assert!(game.editor_key(0, &key_command).is_none());
        assert!(game.outbox.is_empty());
        assert_eq!(lock(&game), -1);
        game.on_client_command(0, &native_key);
        let key = lock(&game);
        assert!((0..100_000_000).contains(&key));
        assert!(game.inventory.has_building_key(0, key));
        let mut bad = force.clone();
        bad.push(0);
        game.on_player_object_data(0, &bad);
        assert!(!custom(&game));
        fail();
        game.on_player_object_data(0, &force);
        assert!(!custom(&game));
        game.on_player_object_data(0, &force);
        assert!(custom(&game));
        let mut clear = force.clone();
        *clear.last_mut().unwrap() = 0;
        game.on_player_object_data(0, &clear);
        assert!(!custom(&game));
        game.on_player_object_data(0, &force);
        game.on_client_command(0, &native_key);
        assert_eq!(lock(&game), key);
        assert_eq!(
            game.outbox
                .iter()
                .filter(|p| p.kind == PacketType::AddInventoryItemToContainer)
                .count(),
            2
        );
        assert!(game.editor_property(0, &prop).is_none());
        prop.args[3].1 = Value::Number(1.);
        let mut rekey = Command {
            module: ask.module.clone(),
            verb: "SetPropertyV1".into(),
            slot: 0,
            args: prop.args.clone(),
        };
        rekey.args[0].1 = Value::Number(10624.);
        rekey.args[4].1 = Value::Text("fixtures_doors_01_0".into());
        rekey.args[5].1 = Value::Text("SetDoorKeyID".into());
        rekey.args[6].1 = Value::Number(554433.);
        game.console_command("setrole brushuser user");
        assert!(game.editor_property(0, &rekey).is_none());
        game.console_command("setrole brushuser admin");
        game.outbox.clear();
        fail();
        assert!(game.editor_property(0, &rekey).is_none());
        assert!(game.outbox.is_empty());
        assert_eq!(lock(&game), key);
        game.editor_property(0, &rekey).unwrap();
        assert!(game.outbox.iter().any(|m| m.kind == PacketType::ChunkObjectStateResponse));
        assert_eq!(lock(&game), 554433);
        assert!(custom(&game));
        // Native Tools > Door reports from stock10, normalized actor ID.
        let mut toggle = packet("000029800000282a00000000010100110001010000000001f4000000");
        let peer = "127.0.0.1:27151".parse().unwrap();
        let locked = |g: &Game| nec_game::object_state::door_of(g.inventory.store(),door_at,1).unwrap().1;
        let before = locked(&game);
        toggle[17] = u8::from(!before);
        toggle[18] = toggle[17];
        game.console_command("setrole brushuser user");
        assert!(game.editor_role_snapshot(0).is_none());
        game.on_sync_iso_object(peer,Some(0),&toggle);
        assert_eq!(locked(&game),before);
        game.console_command("setrole brushuser admin");
        assert!(game.editor_role_snapshot(0).is_some());
        fail();
        game.on_sync_iso_object(peer,Some(0),&toggle);
        assert_eq!(locked(&game),before);
        game.on_sync_iso_object(peer,Some(0),&toggle);
        assert_ne!(locked(&game),before);
        assert!(custom(&game));
        assert_eq!(lock(&game),554433);
        toggle[17] = u8::from(before);
        toggle[18] = toggle[17];
        game.on_sync_iso_object(peer,Some(0),&toggle);
        assert_eq!(locked(&game),before);
        rekey.args[5].1 = Value::Text("SetDoorKeyIDBuilding".into());
        // The road door has no adjacent building.
        assert!(game.editor_property(0, &rekey).is_none());
        rekey.args[5].1 = Value::Text("SetDoorKeyIDRandom".into());
        game.editor_property(0, &rekey).unwrap();
        assert_ne!(lock(&game), 554433);
        assert!(game.editor_property(0, &rekey).is_none());
        rekey.args[5].1 = Value::Text("SetDoorKeyID".into());
        rekey.args[6].1 = Value::Number(f64::from(key));
        game.editor_property(0, &rekey).unwrap();
        game.outbox.clear();
        fail();
        assert!(game.editor_property(0, &prop).is_none());
        assert!(!game.authored_window_state(win, 1, false).perma_locked);
        assert!(game.outbox.is_empty());
        game.editor_property(0, &prop).unwrap();
        assert!(game.authored_window_state(win, 1, false).perma_locked);
        let panel = (10625, 10282, 0);
        prop.args[5].1 = Value::Text("WindowAddPlank".into());
        prop.args[6].1 = Value::Number(0.);
        fail();
        assert!(game.editor_property(0, &prop).is_none());
        assert!(game.object_rows(panel).is_empty());
        for count in 0..4 {
            prop.args[6].1 = Value::Number(f64::from(count));
            game.editor_property(0, &prop).unwrap();
            assert!(game.editor_property(0, &prop).is_none());
            assert_eq!(game.object_rows(panel)[0].health, (count + 1) * 1000);
        }
        prop.args[6].1 = Value::Number(4.);
        assert!(game.editor_property(0, &prop).is_none());
        for count in (1..=4).rev() {
            prop.args[5].1 = Value::Text("WindowRemovePlank".into());
            prop.args[6].1 = Value::Number(f64::from(count));
            game.editor_property(0, &prop).unwrap();
        }
        assert!(game.object_rows(panel).is_empty());
        prop.args[5].1 = Value::Text("WindowAddMetalBar".into());
        prop.args[6].1 = Value::Number(0.);
        game.editor_property(0, &prop).unwrap();
        assert_eq!(game.object_rows(panel)[0].health, 3000);
        assert!(game
            .outbox
            .iter()
            .any(|packet| packet.kind == PacketType::SyncIsoObject));
        game.leave_topology(0);
        assert!(game.editor_property(0, &prop).is_none());
        fail();
        game.on_thumpable_packet(0, PacketType::SledgehammerDestroy, &destroy);
        assert_eq!(game.site(authored).unwrap().sprites, original);
        game.on_thumpable_packet(0, PacketType::SledgehammerDestroy, &destroy);
        assert_eq!(game.site(authored).unwrap().sprites, original[..1]);
        assert_eq!(run(&game), bent);
        assert_eq!(game.topology.fence_sources.len(), 6);
        let mut malformed = brush.clone();
        malformed.push(0);
        game.on_thumpable_packet(0, PacketType::AddObjectToMap, &malformed);
        assert!(game.object_rows(target).is_empty());
        for _ in 0..2 {
            game.on_thumpable_packet(0, PacketType::AddObjectToMap, &brush);
        }
        assert_eq!(game.object_rows(target).len(), 1);
        request(&mut game, &erase, 0);
        let mut wrong = north.clone();
        wrong[81] = 1;
        request(&mut game, &wrong, 0);
        request(&mut game, &north, 2);
        game.on_build_action(0, &[1, 0, 0, 0]);
        game.tick_topology(u64::MAX);
        check(&game, false);
        request(&mut game, &north, 2);
        game.console_command("setrole brushuser user");
        assert!(!game.has_capability(0, "UseDebugContextMenu"));
        game.tick_topology(u64::MAX);
        check(&game, false);
        game.console_command("setrole brushuser admin");
        request(&mut game, &north, 2);
        fail();
        game.tick_topology(u64::MAX);
        check(&game, false);
        assert!(!game
            .outbox
            .iter()
            .any(|p| p.kind == PacketType::AddItemToMap));
        request(&mut game, &north, 2);
        game.tick_topology(u64::MAX);
        check(&game, true);
        drop(game);
        let (mut game, fail) = open();
        assert_eq!(clothes(&mut game), wizard);
        assert!(matches!(game.object_rows(display)[0].form, Form::Mannequin(_)));
        assert_eq!(game.site(authored).unwrap().sprites, original[..1]);
        assert_eq!(run(&game), bent);
        assert_eq!(game.topology.fence_sources.len(), 6);
        check_fixtures(&game);
        assert!(game.authored_window_state(win, 1, false).perma_locked);
        let door = (10624, 10282, 0);
        assert_eq!(game.object_rows(panel)[0].health, 3000);
        assert_eq!(lock(&game), key);
        assert!(custom(&game));
        // The live slot omits the imported road overlay.
        let original_door_slot = game.site(door).unwrap().legacy_object_index(1);
        game.on_thumpable_packet(
            0,
            PacketType::SledgehammerDestroy,
            &packet("000029800000282a000001"),
        );
        assert_eq!(game.site(door).unwrap().sprites.len(), 1);
        game.brush_tile(0, &fixtures[1]);
        assert!(!custom(&game));
        assert_eq!(
            game.site(door).unwrap().legacy_object_index(1),
            original_door_slot + 1
        );
        assert_eq!(game.object_rows(target)[0].name, "street_decoration_01_15");
        check(&game, true);
        request(&mut game, &erase, 0);
        game.negotiate_world_edit(
            0,
            &Command {
                slot: 0,
                module: "NecrodWorldEdit".into(),
                verb: "RequestRampV1".into(),
                args: vec![],
            },
        );
        request(&mut game, &erase, 2);
        fail();
        game.tick_topology(u64::MAX);
        check(&game, true);
        request(&mut game, &erase, 2);
        game.tick_topology(u64::MAX);
        check(&game, false);
        game.leave_topology(0);
        request(&mut game, &erase, 0);
        drop(game);
        let restored = open().0;
        check(&restored, false);
        check_fixtures(&restored);
        assert_eq!(
            restored.site(door).unwrap().legacy_object_index(1),
            original_door_slot + 1
        );
        drop(restored);
        std::fs::remove_file(db).unwrap();
    }
}
