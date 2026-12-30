//! IsoDeadBody.updateBodies for human bodies on loaded squares.
use super::{Game, Target, CHARACTER_PLAYER, CHARACTER_ZOMBIE};
use nec_game::{condition::random_unit, inventory::ItemEdit};
use nec_persist::{CorpseSquare, StoreWrite};
use nec_proto::{inventory::ContainerId, lifecycle::DeadBody, PacketType};
use std::collections::HashMap;

// HumanVisual.pickRandomZombieRotStage. Establish the initial stage before
// ZombieDeath so the first expiry tick cannot race the client death animation.
pub(super) fn initial_stage(day: u32, roll: u32) -> u8 {
    let t = (day.saturating_sub(20) as f32 / 70.).min(1.);
    let (one, two) = if day >= 180 { (0., 10.) } else { (20., 30.) };
    let first = 100. + (one - 100.) * t;
    let second = 10. + (two - 10.) * t;
    if (roll as f32) < first { 1 } else if (roll as f32) < first + second { 2 } else { 3 }
}

#[derive(Default)]
pub(super) struct Expiry {
    next_check: u64,
    // Character online IDs are session-local and aren't saved in IsoDeadBody.
    characters: HashMap<i16, i16>,
    // Stock lastPlayerGrabbed is scoped to the released body and live session.
    released_by: HashMap<i16, i16>,
    zombie_bodies: HashMap<i16, (i16, CorpseSquare)>,
}

impl Expiry {
    pub(super) fn remember(&mut self, body: i16, character: i16) {
        self.released_by.remove(&body);
        self.characters.insert(body, character);
    }

    pub(super) fn remember_zombie(&mut self, body: i16, zombie: i16, square: CorpseSquare) {
        self.remember(body, zombie);
        self.zombie_bodies.insert(zombie, (body, square));
    }

    pub(super) fn has_zombie_body(&self, zombie: i16) -> bool {
        self.zombie_bodies.contains_key(&zombie)
    }

    pub(super) fn released(&mut self, body: i16, actor: i16) {
        self.released_by.insert(body, actor);
    }

    pub(super) fn released_by(&self, body: i16, actor: i16) -> bool {
        self.released_by.get(&body) == Some(&actor)
    }

    pub(super) fn clear_releases(&mut self, actor: i16) {
        self.released_by.retain(|_, owner| *owner != actor);
    }

    pub(super) fn forget(&mut self, body: i16) -> Option<i16> {
        self.released_by.remove(&body);
        let character = self.characters.remove(&body)?;
        if self.zombie_bodies.get(&character).is_some_and(|(id, _)| *id == body) {
            self.zombie_bodies.remove(&character);
        }
        Some(character)
    }
}

impl Game {
    /// ZombieFall is a late animation event. The character ID is session-local.
    pub(super) fn apply_zombie_fall(&mut self, zombie: i16, front: bool) -> Option<[f32; 3]> {
        let &(id, at) = self.corpse_expiry.zombie_bodies.get(&zombie)?;
        // Another body may already have been removed from the same stack.
        let mut record = self.inventory.store()
            .corpses_in_chunk(at.x.div_euclid(8), at.y.div_euclid(8))
            .into_iter()
            .find(|r| DeadBody::saved_id(&r.appearance).is_ok_and(|(body, _)| body == id))?;
        let body = DeadBody::saved_human(&record.appearance).ok()??;
        if !body.was_zombie {
            return None;
        }
        let position = DeadBody::saved_position(&record.appearance).ok()?;
        if body.fall_on_front != front {
            DeadBody::set_saved_fall_on_front(&mut record.appearance, front).ok()?;
            let write = StoreWrite::update_corpse(record.square, record.appearance);
            self.inventory.apply_item_edits(&[], vec![write]).ok()?;
        }
        Some(position)
    }

    pub(super) fn tick_corpse_expiry(&mut self, now: u64) {
        let hours = self.sandbox.hours_for_corpse_removal;
        if hours <= 0.0 || now < self.corpse_expiry.next_check {
            return;
        }
        self.corpse_expiry.next_check = now.saturating_add(1000);
        let bodies = self.loaded_corpses();
        for (square, appearance) in bodies {
            self.age_corpse(square, appearance, hours);
        }
    }

    pub(super) fn loaded_corpses(&self) -> Vec<(CorpseSquare, Vec<u8>)> {
        let mut bodies = Vec::new();
        for &(cx, cy) in &self.loaded_server_cells {
            bodies.extend(self.inventory.store().corpse_appearances_in_cell(cx, cy));
        }
        // Deleting an earlier body shifts all later indices on that square.
        bodies.sort_unstable_by_key(|(square, _)| std::cmp::Reverse(*square));
        bodies
    }

    pub(super) fn remove_local_corpses(
        &mut self,
        centers: &[(f32, f32, f32)],
        range: f32,
    ) -> Result<(), &'static str> {
        for (square, appearance) in self.loaded_corpses() {
            let (id, kind) = DeadBody::saved_id(&appearance).map_err(|_| "Invalid corpse ID")?;
            let body = DeadBody::saved_human(&appearance).map_err(|_| "Invalid corpse data")?;
            let [x, y, z] =
                DeadBody::saved_position(&appearance).map_err(|_| "Invalid position")?;
            if !centers.iter().any(|&(px, py, pz)| {
                (x - px).abs() < range && (y - py).abs() < range && (z - pz).abs() < range
            }) {
                continue;
            }
            let character = match &body {
                Some(human) if human.was_zombie => CHARACTER_ZOMBIE,
                Some(_) => CHARACTER_PLAYER,
                None => 0,
            };
            self.retire_selected_body(square, id, body.is_none())?;
            self.publish_retired_body(square, id, kind, character);
        }
        Ok(())
    }

    // Both Remove Item Tool (corpses) and DeadBody > Remove send one
    // RemoveCorpseFromMap per body. Character IDs are transient and may be
    // absent after reload. Authorize from the saved body, not the wire hint.
    pub(crate) fn on_remove_corpse(&mut self, actor: i16, bytes: &[u8]) {
        let [a, b, kind, _, _, 0..=3] = *bytes else { return };
        if self.dead.contains(&actor) || self.pending_player_deaths.contains_key(&actor)
            || !["ManipulateZombie", "ConnectWithDebug", "AnimalCheats"]
                .iter().any(|cap| self.has_capability(actor, cap))
        {
            return;
        }
        let id = i16::from_be_bytes([a, b]);
        let Some(record) = self.nearby_body(actor, (id, kind), 24.0) else { return };
        let (capability, character) = match DeadBody::saved_human(&record.appearance) {
            Ok(Some(human)) if human.was_zombie => ("ManipulateZombie", CHARACTER_ZOMBIE),
            Ok(Some(_)) => ("ConnectWithDebug", CHARACTER_PLAYER),
            Ok(None) => ("AnimalCheats", 3),
            Err(_) => return,
        };
        let square = record.square;
        if !self.has_capability(actor, capability)
            || self.retire_selected_body(square, id, character == 3).is_err()
        {
            return;
        }
        let payload = self.retired_body_payload(square, id, kind, character);
        self.announce_m8_square(
            (square.x, square.y, square.z), PacketType::RemoveCorpseFromMap, payload,
        );
    }

    fn retire_selected_body(
        &mut self, square: CorpseSquare, id: i16, animal: bool,
    ) -> Result<(), &'static str> {
        if animal {
            return self.retire_ground_carcass(square, id);
        }
        let next = self.reanimations.cancel_waiting(id);
        let mut writes = vec![self.world_age_write()];
        if let Some(state) = &next {
            writes.push(state.write());
        }
        self.inventory.retire_corpse(square, writes).map_err(|_| "Corpse save failed")?;
        if let Some(state) = next {
            self.reanimations = state;
        }
        Ok(())
    }

    pub(super) fn publish_retired_body(&mut self, square: CorpseSquare, id: i16, kind: u8, character: u8) {
        let payload = self.retired_body_payload(square, id, kind, character);
        self.push(Target::Near, PacketType::RemoveCorpseFromMap, payload);
    }

    fn retired_body_payload(&mut self, square: CorpseSquare, id: i16, kind: u8, character: u8) -> Vec<u8> {
        let source = self.corpse_expiry.forget(id).unwrap_or(-1);
        let mut payload = id.to_be_bytes().to_vec();
        payload.push(kind);
        payload.extend(source.to_be_bytes());
        payload.push(character);
        self.cancel_corpse_transactions(square);
        payload
    }

    fn cancel_corpse_transactions(&mut self, square: CorpseSquare) {
        for (owner, reply) in self.transactions.corpse_removed(square) {
            self.push(
                Target::Player(owner as i16),
                PacketType::ItemTransaction,
                reply.encode(),
            );
        }
    }

    fn age_corpse(&mut self, square: CorpseSquare, mut appearance: Vec<u8>, hours: f32) {
        let Ok((id, kind)) = DeadBody::saved_id(&appearance) else {
            return;
        };
        let body = match DeadBody::saved_human(&appearance) {
            Ok(Some(body)) => body,
            Ok(None) => return self.age_ground_carcass(square, id, hours),
            Err(_) => return,
        };
        if !body.death_time.is_finite() {
            return;
        }
        let current = self.world_age as f32;
        let death = body.death_time.min(current);
        let eligible = body.was_zombie || self.remove_player_corpses();
        let age = current - death;
        if body.fake_dead
            && !body.skeleton
            && age >= 0.5
            && self.sandbox.disable_fake_dead != 3
            && self.fake_dead_player_nearby(body.position)
        {
            if self.wake_fake_dead(square, id, &body) {
                self.corpse_expiry.forget(id);
            }
            // Retry failed conversions without ageing the source out underneath them.
            return;
        }
        let step = hours / 3.0;
        let stages = (age / step) as u32;
        let initial = body.initial_rot.clamp(1, 3);
        let mut stage = if death != body.death_time {
            initial
        } else {
            body.rot
        };
        let mut skin = None;
        if eligible && !body.skeleton {
            if stages < 3 {
                stage = (initial + stages as u8).min(3);
            } else if stages == 3 && random_unit(&mut self.appearance_rng) < 1.0 / 7.0 {
                skin = Some(if random_unit(&mut self.appearance_rng) < 0.5 {
                    1
                } else {
                    2
                });
            }
        }
        let remove = eligible
            && age
                >= hours
                    + if body.skeleton || skin.is_some() {
                        step
                    } else {
                        0.0
                    };
        if !remove && skin.is_none() && stage == body.rot && death == body.death_time {
            return;
        }
        let mut writes = vec![self.world_age_write()];
        let next = if remove || skin.is_some() {
            self.reanimations.cancel_waiting(id)
        } else {
            None
        };
        if let Some(state) = &next {
            writes.push(state.write());
        }
        if remove {
            if self.inventory.retire_corpse(square, writes).is_err() {
                return;
            }
            if let Some(state) = next {
                self.reanimations = state;
            }
            let character = if body.was_zombie {
                CHARACTER_ZOMBIE
            } else {
                CHARACTER_PLAYER
            };
            self.publish_retired_body(square, id, kind, character);
            return;
        }
        let (packet, payload) = {
            if DeadBody::decay_human(&mut appearance, death, stage, skin).is_err() {
                return;
            }
            writes.push(StoreWrite::update_corpse(square, appearance));
            let mut edits = Vec::new();
            if skin.is_some() {
                let container = ContainerId::DeadBody {
                    x: square.x,
                    y: square.y,
                    z: square.z as i8,
                    index: square.index,
                };
                let Ok(items) = self.inventory.items_in(&container) else {
                    return;
                };
                edits.extend(items.into_iter().map(|item| ItemEdit {
                    container: container.clone(),
                    remove: Some(item.id()),
                    insert: None,
                }));
            }
            if self.inventory.apply_item_edits(&edits, writes).is_err() {
                return;
            }
            let mut change = vec![4]; // ObjectChange static moving object
            for v in [square.x, square.y, square.z] {
                change.extend((v as f32).to_be_bytes());
            }
            change.extend(i32::from(square.index).to_be_bytes());
            change.push(if skin.is_some() { 14 } else { 16 });
            change.extend(i32::from(skin.unwrap_or(stage)).to_be_bytes());
            (PacketType::ObjectChange, change)
        };
        if let Some(state) = next {
            self.reanimations = state;
        }
        if skin.is_some() {
            self.cancel_corpse_transactions(square);
        }
        self.push(Target::Near, packet, payload);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::{fixtures::World, loot::Rng, population::Sandbox};
    use nec_persist::Key;
    use nec_proto::{
        item::{ItemContainerData, ItemRecord},
        lifecycle::{visual_with_outfit, OutfitHair},
    };

    fn add(game: &mut Game, zombie: bool, death: f32) -> CorpseSquare {
        add_at(game, zombie, death, [65.5, 1.5, 0.0], None)
    }

    fn add_at(
        game: &mut Game,
        zombie: bool,
        death: f32,
        position: [f32; 3],
        fake: Option<bool>,
    ) -> CorpseSquare {
        let (square, object_id) = game.next_corpse(position).unwrap();
        let mut inventory = ItemContainerData::new("inventory", 20);
        inventory
            .items
            .push(ItemRecord::plain(7, 4000 + i32::from(object_id.0)));
        let visual = visual_with_outfit(
            3,
            &OutfitHair {
                color: Some([7, 22, 38]),
                model: Some("Short".into()),
                beard: Some("Long".into()),
            },
        );
        let body = DeadBody {
            position,
            female: false,
            descriptor: None,
            was_zombie: zombie,
            persistent_outfit_id: 0,
            visual: &visual,
            object_id,
            container_id: 1,
            inventory: &inventory,
            worn: &[("Hat".to_owned(), 0)],
            attached: &[],
            fall_on_front: false,
            angle: 0.5,
            death_time: death,
            reanimate_time: -1.0,
        };
        if let Some(crawling) = fake {
            game.inventory
                .add_encoded_corpse(
                    square,
                    body.encode_appearance_with_pose(crawling, true),
                    object_id.0,
                    &inventory,
                    vec![],
                )
                .unwrap();
        } else {
            game.inventory.add_corpse(square, &body, None).unwrap();
        }
        game.corpse_expiry.remember(object_id.0, 42);
        square
    }

    #[test]
    fn burn_corpse_validates_slot_and_distance_then_retires_stacks_once() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 81));
        game.set_world(data.world.clone());
        game.load_topology(Some(&assets)).unwrap();
        game.load_fires("FireSpread=false").unwrap();
        game.prepare_character(1, "tester", 0, &[], &[], &[]).unwrap();
        let at = (10755, 9411, 0);
        let pos = [10755.5, 9411.5, 0.0];
        let first = add_at(&mut game, true, 0., pos, None);
        add_at(&mut game, false, 0., pos, None);
        let bytes = game.inventory.store().get(&Key::CorpseAppearance(first)).unwrap();
        let (id, kind) = DeadBody::saved_id(&bytes).unwrap();
        let [a, b] = id.to_be_bytes();
        let request = [0, 0, a, b, kind];
        game.positions.insert(1, (10757.4, 9411.5, 0.0));
        game.outbox.clear();
        game.on_burn_corpse(1, &request);
        game.positions.insert(1, (10757.2, 9411.5, 0.0));
        game.on_burn_corpse(1, &[0, 1, a, b, kind]);
        game.on_burn_corpse(1, &[0, 0, a, b, 0]);
        game.on_burn_corpse(1, &request[..4]);
        assert!(game.outbox.is_empty());
        // This floor can roll a 300-tick fire that expires before the 10.1 s
        // sample. Seed ignition for 401 ticks of uninterrupted exposure.
        game.bite_rng = Rng::new(1);
        game.on_burn_corpse(1, &request);
        assert!(game.outbox.iter().any(|p| p.kind == PacketType::StartFire));
        game.tick_fires(0);
        let second = 1.0 / (game.sandbox.minutes_per_day() * 2.5);
        game.world_age += 9.0 * second;
        game.tick_fires(9000);
        assert_eq!(game.inventory.corpses_on(at.0, at.1, at.2), 2);
        game.world_age += 1.1 * second;
        assert!(game.live_flame_contact(at), "fixture fire expired before the final tick");
        game.tick_fires(10100);
        assert_eq!(game.inventory.corpses_on(at.0, at.1, at.2), 0);
        assert_eq!(game.object_rows(at).iter().filter(|r| r.name == "burnedCorpse").count(), 1);
        assert_eq!(game.outbox.iter().filter(|p| p.kind == PacketType::RemoveCorpseFromMap).count(), 2);
    }

    #[test]
    fn editor_posture_requires_negotiation_and_role_and_preserves_links_on_failure() {
        use nec_proto::table::{Command, Value};
        let mut game = super::super::tests::game();
        let mut backing = World::new();
        std::mem::swap(&mut game.inventory, &mut backing.inventory);
        game.setup_m7_options("", None, None).unwrap();
        game.load_services().unwrap();
        let login = nec_proto::Login {
            username: "editor".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(0, std::net::Ipv4Addr::LOCALHOST.into(), &login).unwrap();
        game.prepare_character(0, "editor", 0, &[], &[], &[]).unwrap();
        game.mark_services_joined(0);
        game.positions.insert(0, (65.5, 1.5, 0.));
        let square = add(&mut game, true, 10.);
        let appearance = |g: &Game| g.inventory.store().get(&Key::CorpseAppearance(square)).unwrap();
        let original = appearance(&game);
        let id = DeadBody::saved_id(&original).unwrap().0;
        let edit = |g: &mut Game, field: &str, crawl: bool| g.negotiate_world_edit(0, &Command {
            slot: 0, module: "NecrodWorldEdit".into(), verb: "EditBodyV1".into(),
            args: vec![
                (Value::Text("x".into()), Value::Number(65.)),
                (Value::Text("y".into()), Value::Number(1.)),
                (Value::Text("z".into()), Value::Number(0.)),
                (Value::Text("id".into()), Value::Number(id.into())),
                (Value::Text("field".into()), Value::Text(field.into())),
                (Value::Text("crawling".into()), Value::Bool(crawl)),
                (Value::Text("fake".into()), Value::Bool(false)),
            ],
        });
        let toggle = |g: &mut Game| edit(g, "DeadBodyToggleCrawling", false);
        game.console_command("setrole editor admin");
        toggle(&mut game);
        assert_eq!(appearance(&game), original);
        game.negotiate_world_edit(0, &Command {
            slot: 0, module: "NecrodWorldEdit".into(), verb: "RequestPropertiesV1".into(), args: vec![],
        });
        game.console_command("setrole editor user");
        assert!(!game.has_capability(0, "UseDebugContextMenu"));
        toggle(&mut game);
        game.console_command("setrole editor admin");
        game.positions.insert(0, (91., 1., 0.));
        toggle(&mut game);
        game.positions.insert(0, (65.5, 1.5, 0.));
        backing.fail_next_store_commit();
        toggle(&mut game);
        assert_eq!(appearance(&game), original);
        toggle(&mut game);
        toggle(&mut game);
        let current = appearance(&game);
        assert!(DeadBody::saved_human(&current).unwrap().unwrap().crawling);
        assert_eq!(DeadBody::saved_links(&current).unwrap(), DeadBody::saved_links(&original).unwrap());
        backing.fail_next_store_commit();
        edit(&mut game, "ReanimateCorpse", true);
        assert_eq!(appearance(&game), current);
        assert!(game.zombies.is_empty());
        edit(&mut game, "ReanimateCorpse", true);
        edit(&mut game, "ReanimateCorpse", true);
        assert_eq!(game.inventory.corpses_on(65, 1, 0), 0);
        assert_eq!(game.zombies.len(), 1);
        let restored = Game::new(game.inventory);
        let raised = restored.reanimations.raised_for_source(id).unwrap();
        assert_eq!(restored.zombies.packet(raised).unwrap().boolean_variables, Some(0x12a));
    }

    #[test]
    fn editor_body_removal_authorizes_saved_type_and_resolves_shifted_stacks() {
        let mut game = super::super::tests::game();
        let mut backing = World::new();
        std::mem::swap(&mut game.inventory, &mut backing.inventory);
        game.setup_m7_options("", None, None).unwrap();
        game.load_services().unwrap();
        let login = nec_proto::Login {
            username: "editor".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(0, std::net::Ipv4Addr::LOCALHOST.into(), &login).unwrap();
        game.prepare_character(0, "editor", 0, &[], &[], &[]).unwrap();
        game.mark_services_joined(0);
        let first = add(&mut game, true, 10.);
        let second = add(&mut game, false, 10.);
        let request = |square| {
            let data = game.inventory.store().get(&Key::CorpseAppearance(square)).unwrap();
            let (id, kind) = DeadBody::saved_id(&data).unwrap();
            let [a, b] = id.to_be_bytes();
            [a, b, kind, 255, 255, CHARACTER_ZOMBIE]
        };
        let zombie = request(first);
        let spoof = request(second);
        game.positions.insert(0, (65.5, 1.5, 0.));
        game.on_remove_corpse(0, &zombie);
        assert_eq!(game.inventory.corpses_on(65, 1, 0), 2);
        game.console_command("setrole editor moderator");
        assert!(game.has_capability(0, "ManipulateZombie"));
        assert!(!game.has_capability(0, "ConnectWithDebug"));
        game.outbox.clear();
        game.on_remove_corpse(0, &spoof);
        game.on_remove_corpse(0, &zombie[..5]);
        game.positions.insert(0, (96., 1.5, 0.));
        game.on_remove_corpse(0, &zombie);
        game.positions.insert(0, (65.5, 1.5, 0.));
        backing.fail_next_store_commit();
        game.on_remove_corpse(0, &zombie);
        assert!(game.outbox.is_empty());
        assert_eq!(game.inventory.corpses_on(65, 1, 0), 2);
        game.on_remove_corpse(0, &zombie);
        game.on_remove_corpse(0, &zombie);
        game.on_remove_corpse(0, &spoof);
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox[0].payload[3..], [0, 42, CHARACTER_ZOMBIE]);
        assert_eq!(game.inventory.corpses_on(65, 1, 0), 1);
        game.console_command("setrole editor admin");
        game.outbox.clear();
        game.on_remove_corpse(0, &spoof);
        assert_eq!(game.outbox[0].payload[5], CHARACTER_PLAYER);
        assert_eq!(game.inventory.corpses_on(65, 1, 0), 0);
    }

    #[test]
    fn remove_corpses_includes_players_and_stacks_but_excludes_unloaded_and_boundary() {
        let mut game = super::super::tests::game();
        game.positions.clear();
        game.positions.insert(1, (65.5, 1.5, 0.));
        game.loaded_server_cells.clear();
        game.loaded_server_cells.extend([(1, 0), (2, 0)]);
        add(&mut game, false, 10.);
        add(&mut game, true, 10.);
        add_at(&mut game, true, 10., [185.5, 1.5, 0.], None);
        add_at(&mut game, true, 10., [63.5, 1.5, 0.], None);
        assert_eq!(
            game.service_command(None, "remove corpses").as_deref(),
            Some("Corpses removed")
        );
        assert_eq!(game.inventory.corpses_on(65, 1, 0), 2);
        game.remove_local_corpses(&[(65.5, 1.5, 0.)], 120.).unwrap();
        assert_eq!(game.inventory.corpses_on(65, 1, 0), 0);
        assert_eq!(game.inventory.corpses_on(185, 1, 0), 1);
        assert_eq!(game.inventory.corpses_on(63, 1, 0), 1);
        assert_eq!(
            game.outbox
                .iter()
                .filter(|m| m.kind == PacketType::RemoveCorpseFromMap)
                .count(),
            2
        );
    }

    #[test]
    fn fake_dead_wakes_only_in_sight_and_retains_inventory_across_failed_save_and_reload() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let mut backup = World::new();
        let mut game = super::super::tests::game();
        std::mem::swap(&mut game.inventory, &mut backup.inventory);
        game.set_world(std::sync::Arc::new(
            nec_game::WorldMap::open(&media, "Muldraugh, KY").unwrap(),
        ));
        let square = add_at(&mut game, true, 10., [10633., 9467., 0.], Some(true));
        let data = game
            .inventory
            .store()
            .get(&Key::CorpseAppearance(square))
            .unwrap();
        let source = DeadBody::saved_id(&data).unwrap().0;
        game.loaded_server_cells
            .insert((square.x / 64, square.y / 64));
        game.sandbox =
            Sandbox::parse("HoursForCorpseRemoval = 216,\nZombieLore = {\nDisableFakeDead = 3,\n}");
        assert_eq!(game.sandbox.disable_fake_dead, 3);
        game.positions.clear();
        game.positions.insert(1, (10635., 9467., 0.));
        game.world_age = 10.5;
        game.tick_corpse_expiry(0);
        assert!(game.zombies.is_empty());
        game.sandbox.disable_fake_dead = 1;
        game.world_age = 10.49;
        game.tick_corpse_expiry(1000);
        assert!(game.zombies.is_empty());
        game.world_age = 10.5;
        for (i, dx) in [1.99, 4.01].into_iter().enumerate() {
            game.positions.insert(1, (10633. + dx, 9467., 0.));
            game.tick_corpse_expiry(2000 + i as u64 * 1000);
            assert!(game.zombies.is_empty());
        }
        game.positions.insert(1, (10635., 9467., 0.));
        game.dead.insert(1);
        game.tick_corpse_expiry(4000);
        assert!(game.zombies.is_empty());
        game.dead.remove(&1);
        assert!(game.fake_dead_player_nearby([10633., 9467., 0.]));
        backup.fail_next_store_commit();
        game.tick_corpse_expiry(5000);
        assert!(game.zombies.is_empty());
        assert_eq!(game.inventory.corpses_on(10633, 9467, 0), 1);
        game.tick_corpse_expiry(6000);
        assert_eq!(game.inventory.corpses_on(10633, 9467, 0), 0);
        assert_eq!(game.zombies.len(), 1);
        let mut restored = Game::new(game.inventory);
        let id = restored.reanimations.raised_for_source(source).unwrap();
        assert!(!restored.zombies.zombie(id).unwrap().reanimated_player);
        assert_eq!(restored.load_ordinary_zombies().unwrap(), 0);
        assert_eq!(restored.player_zombie_descriptors(), [0, 0]);
        let packet = restored.zombies.packet(id).unwrap();
        assert_eq!(packet.reanimated_body.unwrap().id, source);
        assert_eq!(packet.boolean_variables, Some(264));
        assert!((1800..2100).contains(&packet.health));
        let (items, links, _) = restored.reanimations.death_item_set(id).unwrap();
        assert_eq!(items.items[0].id(), 4000 + i32::from(source));
        assert_eq!(links[0], [("Hat".to_owned(), 0)]);
        restored.positions.insert(1, (10635., 9467., 0.));
        restored.service_command(None, "removezombies -x 10633 -y 9467 -z 0 -radius 0");
        assert!(Game::new(restored.inventory).zombies.is_empty());
    }

    #[test]
    fn expiry_respects_disabled_unloaded_and_player_exemption_and_compacts_indices() {
        let mut game = super::super::tests::game();
        game.setup_m7_options("", None, None).unwrap();
        let first = add(&mut game, true, 10.0);
        let second = add(&mut game, false, 10.0);
        let saved = game
            .inventory
            .store()
            .get(&Key::CorpseAppearance(second))
            .unwrap();
        add(&mut game, true, 10.0);
        game.world_age = 20.0;
        game.loaded_server_cells.insert((1, 0));
        for value in [-1, 0] {
            game.sandbox = Sandbox::parse(&format!("HoursForCorpseRemoval = {value},"));
            game.tick_corpse_expiry(0);
            assert_eq!(game.inventory.corpses_on(65, 1, 0), 3);
        }
        game.sandbox = Sandbox::parse("HoursForCorpseRemoval = 0.06,");
        assert_eq!(game.sandbox.hours_for_corpse_removal, 0.06);
        game.loaded_server_cells.clear();
        game.tick_corpse_expiry(1000);
        assert_eq!(game.inventory.corpses_on(65, 1, 0), 3);
        game.loaded_server_cells.insert((1, 0));
        game.tick_corpse_expiry(2000);
        assert_eq!(game.inventory.corpses_on(65, 1, 0), 1);
        assert_eq!(
            game.inventory.store().get(&Key::CorpseAppearance(first)),
            Some(saved)
        );
        assert_eq!(game.outbox.len(), 2);
        assert!(game
            .outbox
            .iter()
            .all(|m| m.kind == PacketType::RemoveCorpseFromMap && m.payload[3..] == [0, 42, 2]));
        game.setup_m7_options("RemovePlayerCorpsesOnCorpseRemoval=true", None, None)
            .unwrap();
        game.tick_corpse_expiry(3000);
        assert_eq!(game.inventory.corpses_on(65, 1, 0), 0);
        assert_eq!(game.outbox.last().unwrap().payload[3..], [0, 42, 1]);
    }

    #[test]
    fn decay_and_skeleton_clear_links_and_items_until_the_extra_stage() {
        let mut game = super::super::tests::game();
        game.sandbox.hours_for_corpse_removal = 3.0;
        game.loaded_server_cells.insert((1, 0));
        let square = add(&mut game, true, 10.0);
        for stage in 1..=3 {
            game.world_age = 9.0 + stage as f64;
            game.tick_corpse_expiry(stage * 1000);
            let a = game
                .inventory
                .store()
                .get(&Key::CorpseAppearance(square))
                .unwrap();
            let body = DeadBody::saved_human(&a).unwrap().unwrap();
            assert_eq!(body.rot, stage as u8);
            assert_eq!(body.death_time, 10.0);
            assert_eq!(
                game.outbox.last().unwrap().payload[17..],
                [16, 0, 0, 0, stage as u8]
            );
        }
        let seed = (0..1000)
            .find(|seed| random_unit(&mut Rng::new(*seed)) < 1.0 / 7.0)
            .unwrap();
        game.appearance_rng = Rng::new(seed);
        game.world_age = 13.0;
        game.tick_corpse_expiry(4000);
        let a = game
            .inventory
            .store()
            .get(&Key::CorpseAppearance(square))
            .unwrap();
        let body = DeadBody::saved_human(&a).unwrap().unwrap();
        assert!(body.skeleton && (1..=2).contains(&body.skin_texture_index));
        assert_eq!(body.visual[0] & (16 | 32), 0);
        assert_eq!(body.angle, 0.5);
        assert!(DeadBody::saved_links(&a).unwrap().iter().all(Vec::is_empty));
        assert_eq!(game.outbox.last().unwrap().payload[17], 14);
        let items = game
            .inventory
            .store()
            .get(&Key::CorpseInventory(square))
            .unwrap();
        assert!(ItemContainerData::decode(&items).unwrap().items.is_empty());
        game.world_age = 14.0;
        game.tick_corpse_expiry(5000);
        assert_eq!(game.inventory.corpses_on(65, 1, 0), 0);
    }

    #[test]
    fn initial_zombie_rot_follows_world_age_thresholds() {
        for (day, first, second) in [(0, 100, 0), (20, 100, 0), (55, 60, 20),
                                    (90, 20, 30), (179, 20, 30), (180, 0, 10)] {
            let mut counts = [0; 3];
            for roll in 0..100 {
                counts[usize::from(super::initial_stage(day, roll) - 1)] += 1;
            }
            assert_eq!(counts, [first, second, 100 - first - second]);
        }
    }

    #[test]
    fn newly_dead_zombie_uses_world_hours_and_original_character_id() {
        let mut game = super::super::tests::game();
        game.sandbox.hours_for_corpse_removal = 3.0;
        game.loaded_server_cells.insert((1, 0));
        game.world_age = 850.25;
        game.zombies
            .insert(nec_proto::zombie::ZombiePacket::new(77, 65.5, 1.5));
        game.zombie_died(77, (65.5, 1.5, 0), 1, 0.0);
        let corpses = game.inventory.store().corpse_appearances_in_cell(1, 0);
        assert_eq!(corpses.len(), 1);
        let appearance = &corpses[0].1;
        let body = DeadBody::saved_human(appearance).unwrap().unwrap();
        assert!(body.was_zombie);
        assert_eq!(body.death_time, 850.25);
        assert!((1..=3).contains(&body.rot));
        assert_eq!(body.initial_rot, body.rot);
        game.tick_corpse_expiry(0);
        assert!(!game.outbox.iter().any(|m| m.kind == PacketType::ObjectChange));
        let (id, kind) = DeadBody::saved_id(appearance).unwrap();
        game.world_age += 2.5;
        game.tick_corpse_expiry(1000);
        assert_eq!(game.inventory.corpses_on(65, 1, 0), 1);
        game.world_age += 2.0;
        game.tick_corpse_expiry(2000);
        assert_eq!(game.inventory.corpses_on(65, 1, 0), 0);
        let removal = game.outbox.last().unwrap();
        assert_eq!(removal.kind, PacketType::RemoveCorpseFromMap);
        let mut expected = id.to_be_bytes().to_vec();
        expected.extend([kind, 0, 77, CHARACTER_ZOMBIE]);
        assert_eq!(removal.payload, expected);
    }

    #[test]
    fn failed_expiry_retries_without_early_removal() {
        let mut backup = World::new();
        let mut game = super::super::tests::game();
        std::mem::swap(&mut game.inventory, &mut backup.inventory);
        add(&mut game, true, 5.0);
        game.sandbox.hours_for_corpse_removal = 3.0;
        game.loaded_server_cells.insert((1, 0));
        game.world_age = 10.0;
        backup.fail_next_store_commit();
        game.tick_corpse_expiry(0);
        assert!(game.outbox.is_empty());
        assert_eq!(game.inventory.corpses_on(65, 1, 0), 1);
        game.tick_corpse_expiry(1000);
        assert_eq!(game.inventory.corpses_on(65, 1, 0), 0);
        assert_eq!(game.outbox.len(), 1);
    }
}
