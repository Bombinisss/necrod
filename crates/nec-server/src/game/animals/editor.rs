use super::{growth_day, Game, Place, Record};
use nec_proto::table::{Command, Value};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::animals::{animal_chunk_at, AnimalRules, Target};
    use nec_proto::animal::Location;

    fn edit(verb: &str, value: f64) -> Command {
        let pair = |key: &str, n| (Value::Text(key.into()), Value::Number(n));
        let mut args = vec![pair("id", 1.)];
        if verb == "acceptance" {
            args.extend([pair("player", 1.), pair("acceptance", value)]);
        } else {
            args.push(pair("value", value));
        }
        Command {
            slot: 0,
            module: "animal".into(),
            verb: verb.into(),
            args,
        }
    }

    fn fixture() -> (Game, impl Fn()) {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 55));
        game.set_world(data.world.clone());
        game.load_animals(Some(&media), "", AnimalRules::default())
            .unwrap();
        for (actor, name) in [(1, "keeper"), (2, "watcher")] {
            game.console_command(&format!("adduser {name} necrod-fixture"));
            let login = nec_proto::Login {
                username: name.into(),
                password: crate::game::services::FIXTURE_VERIFIER.into(),
                client_version: "42.23.0".into(),
                auth_type: 1,
            };
            game.login_account(actor, "127.0.0.1".parse().unwrap(), &login)
                .unwrap();
            game.prepare_character(actor, name, 0, &[], &[], &[])
                .unwrap();
            game.player_ready(actor, (10704.5, 9254.5, 0.));
            game.mark_services_joined(actor);
            game.set_animal_view_width(actor, 13);
            let (x, y) = animal_chunk_at(10705, 9254);
            game.note_animal_chunk(actor, x, y);
            game.animals.known.entry(actor).or_default().insert(1);
        }
        (game, fail)
    }

    fn spawn(kind: &str, breed: &str) -> Command {
        Command {
            slot: 0,
            module: "animal".into(),
            verb: "add".into(),
            args: [
                ("type", Value::Text(kind.into())),
                ("breed", Value::Text(breed.into())),
                ("x", Value::Number(10705.)),
                ("y", Value::Number(9254.)),
                ("z", Value::Number(0.)),
                ("skeleton", Value::Bool(false)),
            ]
            .into_iter()
            .map(|(k, v)| (Value::Text(k.into()), v))
            .collect(),
        }
    }

    fn grant(verb: &str, id: i16) -> Command {
        let mut c = edit(verb, 0.);
        c.args.truncate(1);
        c.args[0].1 = Value::Number(f64::from(id));
        c
    }

    #[test]
    fn behavior_controls_require_authority_and_share_one_native_animation() {
        let (mut game, _) = fixture();
        game.console_command("setrole keeper admin");
        game.on_animal_command(1, &spawn("hen", "leghorn"));
        game.on_animal_command(1, &spawn("lamb", "suffolk"));
        for actor in [1, 2] {
            game.animals.known.get_mut(&actor).unwrap().insert(2);
        }
        let cmds = [
            grant("forceSit", 1),
            grant("forceWander", 1),
            grant("randomIdle", 1),
            grant("happy", 2),
        ];
        let wire_command = |c: &Command, slot: u8| {
            let mut payload = vec![slot];
            payload.extend(c.encode_server());
            payload
        };
        game.outbox.clear();
        for c in &cmds {
            game.on_client_command(2, &wire_command(c, 255));
            game.on_client_command(1, &wire_command(c, 1));
            game.on_client_command(1, &wire_command(c, 254));
        }
        game.on_animal_command(1, &grant("happy", 1));
        game.on_animal_command(1, &edit("forceSit", 1.));
        assert!(game.outbox.is_empty());
        // Console commands can advance the world clock. Compare the save
        // images at the same instant, including the last update field.
        let at = game.world_age;
        let record = &game.animals.records[&1];
        let snap = record.view(
            1,
            &game.animals.species["hen"],
            Location::Ground,
            game.world_age,
            false,
        );
        let mut wire = vec![];
        snap.network(false, &mut wire);
        assert_eq!(wire[1] & 7, 1);
        let mut animated = vec![];
        snap.network_with_idle(false, false, Some("idle3"), &mut animated);
        assert_eq!(animated[1] & 7, 3);
        // After the prediction only the idle packet has UTF + square.
        assert_eq!(&animated[31..38], b"\x00\x05idle3");
        assert_eq!(&animated[47..], &wire[31..]);
        let saved = snap.save();
        for (i, prefix) in [(0, "sit"), (2, "idle"), (3, "happy1")] {
            game.outbox.clear();
            let slot = if i == 3 { 0 } else { 255 };
            game.on_client_command(1, &wire_command(&cmds[i], slot));
            let mut animations = vec![];
            for actor in [1, 2] {
                let p = game
                    .outbox
                    .iter()
                    .find(|p| p.target == Target::Player(actor))
                    .unwrap();
                let start = p
                    .payload
                    .windows(prefix.len())
                    .position(|v| v == prefix.as_bytes())
                    .unwrap();
                let len = if i == 2 { 5 } else { prefix.len() };
                animations.push(&p.payload[start..start + len]);
            }
            assert_eq!(animations[0], animations[1]);
            if i == 0 {
                assert!(game.animals.idle[&1].sitting);
                game.on_client_command(1, &wire_command(&cmds[0], 255));
                assert!(!game.animals.idle[&1].sitting);
            } else if i == 2 {
                assert!((b'1'..=b'5').contains(&animations[0][4]));
            }
        }
        game.console_command("setrole keeper user");
        game.outbox.clear();
        for c in &cmds {
            game.on_client_command(1, &wire_command(c, 255));
        }
        assert!(game.outbox.is_empty());
        assert!(!game.animals.idle[&1].sitting);
        assert_eq!(
            game.animals.records[&1]
                .view(1, &game.animals.species["hen"], Location::Ground, at, false)
                .save(),
            saved
        );
    }

    #[test]
    fn hutch_dirt_edits_check_power_and_commit_before_broadcast_and_nest_progress() {
        use nec_proto::PacketType;
        let (mut game, fail) = fixture();
        let media = nec_game::find_media_dir().unwrap();
        game.load_topology(Some(&media)).unwrap();
        let at = (10713, 9392, 0);
        let (wx, wy) = animal_chunk_at(at.0, at.1);
        for actor in [1, 2] {
            game.positions.insert(actor, (10713.5, 9394.5, 0.));
            game.note_animal_chunk(actor, wx, wy);
            game.slots.insert(actor, 0);
        }
        // edit101 nestSetup and nestInstant, mapped to connection slot zero.
        let decode = |hex: &str| (0..hex.len()).step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i+2],16).unwrap()).collect::<Vec<_>>();
        let floor = decode("00000568757463680004646972740100000004000001780140c4ec8000000000000001790140c25800000000000000017a01000000000000000000000464697274014059000000000000");
        let clean = decode("0a010000001049534875746368436c65616e4e65737400000000000301000963686172616374657208000000010005687574636807010001000029d9000024b000010006626c656163681b");
        game.console_command("setrole keeper admin");
        let toggle = |g: &mut Game, flag| {
            g.on_role_packet(1, PacketType::Cheats, &[0, 0, 0, 0, 0, 1, flag]);
        };
        toggle(&mut game, 13);
        let original = game.hutch_floor_dirt(at);
        game.on_client_command(1, &floor);
        assert_eq!(game.hutch_floor_dirt(at), original);
        toggle(&mut game, 22);
        game.outbox.clear();
        game.on_client_command(2, &floor);
        fail();
        game.on_client_command(1, &floor);
        assert_eq!(game.hutch_floor_dirt(at), original);
        assert!(game.outbox.is_empty());
        game.on_client_command(1, &floor);
        assert_eq!(game.hutch_floor_dirt(at), 100.);
        assert_eq!(game.outbox.len(), 1);
        let msg = &game.outbox[0];
        assert_eq!(msg.target, Target::Near);
        assert_eq!(msg.kind, PacketType::ClientCommand);
        assert_eq!(msg.payload, floor[1..]);

        let mut nest = Command::decode(&floor).unwrap();
        nest.verb = "nestBoxDirt".into();
        for value in [-1., 101., f64::NAN, f64::INFINITY] {
            nest.args[3].1 = Value::Number(value);
            assert!(game.editor_hutch_dirt(1, &nest).is_none());
        }
        nest.args[3].1 = Value::Number(8.);
        game.positions.insert(1, (10713.5, 9410.5, 0.));
        assert!(game.editor_hutch_dirt(1, &nest).is_none());
        game.positions.insert(1, (10713.5, 9394.5, 0.));
        game.editor_hutch_dirt(1, &nest).unwrap();
        let start = |g: &mut Game| {
            g.on_net_timed_action("127.0.0.1:23456".parse().unwrap(), 1, &clean);
        };
        start(&mut game);
        let due = game.timed[0].due_ms;
        game.finish_after_animals(due);
        assert_eq!(game.hutch_nest_dirt(at), 7.);
        game.stop_timed_actions(1, Some(10));
        game.finish_after_animals(due + 2000);
        assert_eq!(game.hutch_nest_dirt(at), 7.);
        toggle(&mut game, 13);
        start(&mut game);
        let due = game.timed[0].due_ms;
        game.finish_after_animals(due);
        assert_eq!(game.hutch_nest_dirt(at), 0.);
        assert_eq!(game.hutch_floor_dirt(at), 100.);
        assert!(game.timed.is_empty());
        start(&mut game);
        assert!(game.timed.is_empty());
        assert!(game.editor_hutch_dirt(1, &nest).is_none());
    }

    #[test]
    fn hutch_editor_uses_the_master_reserves_slots_and_transfers_one_egg_atomically() {
        use nec_proto::inventory::ContainerId;
        let (mut game, fail) = fixture();
        game.console_command("setrole keeper admin");
        let media = nec_game::find_media_dir().unwrap();
        game.load_topology(Some(&media)).unwrap();
        let at = (10713, 9392, 0);
        assert!(game.hutch_identity(at).is_some());
        let (wx, wy) = animal_chunk_at(at.0, at.1);
        let mut add = spawn("hen", "rhodeisland");
        add.verb = "hutch".into();
        add.args.truncate(5);
        add.args[2].1 = Value::Number(at.0 as f64);
        add.args[3].1 = Value::Number(at.1 as f64);
        let mut roost = Command {
            args: add.args.clone(),
            ..spawn("hen", "rhodeisland")
        };
        roost.verb = "hutch".into();
        roost
            .args
            .push((Value::Text("index".into()), Value::Number(6.)));
        game.on_animal_command(1, &add);
        for actor in [1, 2] {
            game.positions.insert(actor, (10713.5, 9394.5, 0.));
            game.note_animal_chunk(actor, wx, wy);
        }
        roost.args[5].1 = Value::Number(20.);
        game.on_animal_command(1, &roost);
        roost.args[5].1 = Value::Number(6.);
        game.on_animal_command(2, &roost);
        fail();
        game.on_animal_command(1, &roost);
        assert_eq!(game.hutch_occupants(at), 0);
        game.on_animal_command(1, &roost);
        assert_eq!(game.animals.records[&1].hutch_slot, Some(6));
        game.on_animal_command(1, &add);
        assert_eq!(game.animals.records[&2].nesting.unwrap().index, 0);
        game.animals.known.get_mut(&1).unwrap().insert(1);
        game.on_animal_command(1, &grant("forceEgg", 1));
        assert_eq!(game.animals.records[&1].nesting.unwrap().index, 1);
        let mut hen = game.animals.records[&1].clone();
        let species = game.animals.species["hen"].clone();
        game.world_age += 1.;
        let (_, state) = game
            .tick_nesting(&mut hen, &species, true, false)
            .unwrap()
            .unwrap();
        game.commit_animal(1, hen, &[], vec![state.write(at).unwrap()])
            .unwrap();
        game.publish_hutch_state(at, state);
        let eggs = game.hutch_eggs(at);
        assert_eq!(eggs[1].len(), 1);
        let mut take = add;
        take.verb = "removeEggFromNestBox".into();
        take.args.drain(0..2);
        take.args
            .push((Value::Text("nestIdx".into()), Value::Number(1.)));
        let bag = ContainerId::PlayerInventory { player: 1 };
        let before = game.inventory.items_in(&bag).unwrap();
        let xp = game.bodies[&1].condition.husbandry_xp;
        game.outbox.clear();
        game.on_animal_command(2, &take);
        fail();
        game.on_animal_command(1, &take);
        assert!(game.outbox.is_empty());
        assert_eq!(game.hutch_eggs(at), eggs);
        assert_eq!(game.inventory.items_in(&bag).unwrap(), before);
        game.on_animal_command(1, &take);
        game.on_animal_command(1, &take);
        assert!(game.hutch_eggs(at)[1].is_empty());
        let after = game.inventory.items_in(&bag).unwrap();
        assert_eq!(after.len(), before.len() + 1);
        assert!(after.iter().any(|a| a.id() == eggs[1][0].id()));
        assert_eq!(game.bodies[&1].condition.husbandry_xp, xp);
        let mut kill = grant("kill", 1);
        for (k, v) in [("x", at.0), ("y", at.1), ("z", 0), ("index", 6)] {
            kill.args
                .push((Value::Text(k.into()), Value::Number(v as f64)));
        }
        game.outbox.clear();
        game.on_animal_command(2, &kill);
        kill.args[4].1 = Value::Number(7.);
        game.on_animal_command(1, &kill);
        kill.args[4].1 = Value::Number(6.);
        fail();
        game.on_animal_command(1, &kill);
        assert!(game.animals.records[&1].health > 0.);
        assert!(game.outbox.is_empty());
        game.on_animal_command(1, &kill);
        let occupant = &game.animals.records[&1];
        assert_eq!(occupant.health, 0.);
        assert_eq!(occupant.place, Place::Hutch(at));
        assert!(occupant.carcass.is_none());
        game.outbox.clear();
        game.on_animal_command(1, &kill);
        assert!(game.outbox.is_empty());
        game.console_command("setrole keeper user");
        game.on_animal_command(1, &grant("removeFromHutch", 1));
        assert_eq!(game.hutch_occupants(at), 2);

        use crate::game::animals::maturity::tests::{hutch_argument, request};
        let object = hutch_argument(&game, at);
        let grab = |actor: u8, slot: f64| {
            request("ISHutchGrabCorpseAction", &[
                ("character", 8, &[0, actor, 0]),
                ("index", 2, &slot.to_be_bytes()),
                ("hutch", 7, &object),
            ])
        };
        game.animals.known.entry(2).or_default().insert(1);
        assert!(game.prepare_animal_action(2, &grab(1, 6.)).is_err());
        assert!(game.prepare_animal_action(2, &grab(2, 7.)).is_err());
        let first = game.prepare_animal_action(2, &grab(2, 6.)).unwrap();
        let second = game.prepare_animal_action(1, &grab(1, 6.)).unwrap();
        assert_eq!(first.duration, 2000);
        game.outbox.clear();
        game.positions.insert(2, (10723.5, 9394.5, 0.));
        assert!(game.finish_animal_action(2, first.clone()).is_err());
        game.positions.insert(2, (10713.5, 9394.5, 0.));
        fail();
        assert!(game.finish_animal_action(2, first.clone()).is_err());
        assert!(game.outbox.is_empty());
        assert_eq!(game.hutch_occupants(at), 2);
        game.finish_animal_action(2, first.clone()).unwrap();
        assert!(game.finish_animal_action(1, second).is_err());
        assert!(game.finish_animal_action(2, first).is_err());
        let Place::CarcassItem(item) = game.animals.records[&1].place else {
            panic!("missing roost carcass");
        };
        assert_eq!(game.hands[&2], (item, item));
        assert_eq!(game.inventory.corpses_on(at.0, at.1, at.2), 0);
        assert_eq!(game.hutch_occupants(at), 1);
        assert!(!game.animals.known.values().any(|ids| ids.contains(&1)));
        for actor in [1, 2] {
            let mut messages = game.outbox.iter().filter(|m| {
                m.target == Target::Player(actor)
                    && m.kind == nec_proto::PacketType::AnimalUpdateReliable
                    && m.ordered_with_profile
            });
            let departure = &messages.next().unwrap().payload;
            assert_eq!(&departure[..14], &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1]);
            assert_eq!(departure[18], 3); // location = carried
            assert_eq!(messages.next().unwrap().payload, nec_proto::animal::update_deleted(&[1]));
        }
        game.console_command("setrole keeper admin");
        game.on_animal_command(1, &roost);
        assert_eq!(game.hutch_occupants(at), 2);
        game.animals.known.get_mut(&1).unwrap().insert(3);
        game.on_animal_command(1, &grant("removeFromHutch", 3));
        assert_eq!(game.hutch_occupants(at), 1);
    }

    #[test]
    fn genome_edits_preserve_the_roster_and_only_relay_to_other_knowers() {
        use crate::game::animals::PacketType;
        use nec_proto::{animal::AnimalGene, Reader};
        let (mut game, fail) = fixture();
        game.console_command("setrole keeper admin");
        game.on_animal_command(1, &spawn("ewe", "suffolk"));
        let original = game.animals.records[&1].genome.clone();
        let mut genes: Vec<_> = original
            .iter()
            .map(|b| AnimalGene::read(&mut Reader::new(b)).unwrap())
            .collect();
        genes.reverse();
        let index = genes
            .iter()
            .position(|g| g.name.eq_ignore_ascii_case("maxmilk"))
            .unwrap();
        let packet = |genes: &[AnimalGene]| {
            let mut out = vec![14, 0, 0, 1];
            out.extend((genes.len() as i32).to_be_bytes());
            for gene in genes {
                gene.write(&mut out);
            }
            out
        };
        genes[index].set_expressed(0);
        genes[index].alleles[0].value = 0.77;
        let update = packet(&genes);
        game.outbox.clear();
        game.on_animal_genome(2, &update);
        game.animals.known.get_mut(&1).unwrap().remove(&1);
        game.on_animal_genome(1, &update);
        game.animals.known.get_mut(&1).unwrap().insert(1);
        game.on_animal_genome(1, &packet(&[]));
        game.on_animal_genome(1, &packet(&genes[1..]));
        let mut bad = genes.clone();
        bad[0].name.push('x');
        game.on_animal_genome(1, &packet(&bad));
        bad[0] = bad[1].clone();
        game.on_animal_genome(1, &packet(&bad));
        bad = genes.clone();
        bad[index].alleles[1].used = true;
        game.on_animal_genome(1, &packet(&bad));
        bad[index].alleles[1].used = false;
        bad[index].alleles[0].value = f32::NAN;
        game.on_animal_genome(1, &packet(&bad));
        fail();
        game.on_animal_genome(1, &update);
        assert!(game.outbox.is_empty());
        assert_eq!(game.animals.records[&1].genome, original);
        for i in [0, 1] {
            genes[index].set_expressed(i);
            genes[index].alleles[1].dominant = true;
            genes[index].alleles[1].disorder = "brave".into();
            let bytes = packet(&genes);
            game.on_animal_genome(1, &bytes);
            let stored = &game.animals.records[&1];
            assert_eq!(
                game.animals.needs[&stored.id].max_milk,
                Some(genes[index].alleles[i].value)
            );
            assert_eq!(
                stored.genome,
                genes.iter().map(AnimalGene::encode).collect::<Vec<_>>()
            );
            assert_eq!(game.outbox.len(), 1);
            let sent = game.outbox.iter().next().unwrap();
            assert!(sent.target == Target::Player(2) && sent.kind == PacketType::AnimalCommand);
            assert_eq!(sent.payload, bytes);
            game.outbox.clear();
        }
        let prior = game.animals.records[&1].genome.clone();
        game.console_command("setrole keeper user");
        game.on_animal_genome(1, &update);
        assert_eq!(game.animals.records[&1].genome, prior);
    }

    #[test]
    fn attack_player_routes_to_caller_without_creating_a_combat_target() {
        let (mut game, _) = fixture();
        game.console_command("setrole keeper admin");
        game.on_animal_command(1, &spawn("ram", "suffolk"));
        let mut command = edit("attackPlayer", 2.);
        game.positions.insert(1, (10700.5, 9254.5, 0.));
        game.on_animal_command(1, &command);
        command.args.truncate(1);
        game.on_animal_command(2, &command);
        game.dead.insert(1);
        game.on_animal_command(1, &command);
        game.dead.remove(&1);
        game.animals.leads.insert(1, 2);
        game.on_animal_command(1, &command);
        game.animals.leads.remove(&1);
        let goal = |g: &Game| g.animals.idle.get(&1).and_then(|idle| idle.destination);
        assert_eq!(goal(&game), None);
        game.outbox.clear();
        game.on_animal_command(1, &command);
        assert_eq!(goal(&game), Some((10700, 9254)));
        assert!(game.animals.pursuing.is_empty() && game.outbox.is_empty());
        assert_eq!(game.animals.records[&1].at().0, 10705);
        game.animals.idle.clear();
        game.console_command("setrole keeper user");
        game.on_animal_command(1, &command);
        assert_eq!(goal(&game), None);
    }

    #[test]
    fn editor_meta_day_changes_one_animal_and_never_replays_or_accelerates_gestation() {
        let (mut game, fail) = fixture();
        game.console_command("setrole keeper admin");
        game.on_animal_command(1, &spawn("ewe", "suffolk"));
        // A newly spawned ewe is 180 days old. Fleece production starts
        // at 200 days. Match the live editor fixture.
        game.on_animal_command(1, &edit("setAge", 211.));
        let mut pregnant = edit("pregnant", 0.);
        pregnant.args[1].1 = Value::Bool(true);
        game.on_animal_command(1, &pregnant);
        let now = game.world_age;
        let before = game.animals.records[&1].clone();
        let command = edit("updateStatsAway", 24.);
        game.outbox.clear();
        game.on_animal_command(2, &command);
        for value in [-1., 0., 23., 24.5, 25., 1.0e9] {
            game.on_animal_command(1, &edit("updateStatsAway", value));
        }
        fail();
        game.on_animal_command(1, &command);
        assert!(game.outbox.is_empty());
        assert_eq!(game.animals.records[&1].born, before.born);
        game.on_animal_command(1, &command);
        let first = game.animals.records[&1].clone();
        assert_eq!(first.age_days(now), before.age_days(now) + 1);
        assert_eq!(first.updated, now);
        assert_eq!(first.pregnancy.as_ref().unwrap().elapsed_days, 1);
        assert!(first.hunger > before.hunger);
        assert!(first.thirst > before.thirst);
        assert!(first.wool > before.wool);
        let mut unchanged = first.clone();
        game.hourly_needs(
            &mut unchanged,
            &game.animals.species["ewe"],
            true,
            game.animal_speed(),
            now,
            false,
        );
        assert_eq!(unchanged.wool, first.wool);
        game.animals.rules.age_rate = 5;
        game.on_animal_command(1, &command);
        let second = &game.animals.records[&1];
        assert_eq!(second.age_days(now), first.age_days(now) + 5);
        assert_eq!(second.pregnancy.as_ref().unwrap().elapsed_days, 2);
        assert_eq!(game.world_age, now);
        assert_eq!(second.egg_day, Some(growth_day(now, second.born)));
        let born = second.born;
        game.console_command("setrole keeper user");
        game.on_animal_command(1, &command);
        assert_eq!(game.animals.records[&1].born, born);
    }

    #[test]
    fn animal_world_noise_requires_known_live_source_and_debug_authority() {
        use crate::game::animals::PacketType;
        let (mut game, _) = fixture();
        game.console_command("setrole keeper admin");
        game.on_animal_command(1, &spawn("ewe", "suffolk"));
        let mut packet = vec![];
        for field in [10705_i32, 9254, 0, 40, 30] {
            packet.extend(field.to_be_bytes());
        }
        packet.push(0);
        packet.extend(0f32.to_be_bytes());
        packet.extend(1f32.to_be_bytes());
        packet.extend([0, 0, 0, 1, 0, 1, 3]);
        let send =
            |g: &mut Game, who, p: &[u8]| g.on_sound_packet(who, PacketType::WorldSoundPacket, p);
        game.outbox.clear();
        send(&mut game, 2, &packet);
        for (byte, value) in [(3, 0), (19, 31), (34, 99)] {
            let mut bad = packet.clone();
            bad[byte] = value;
            send(&mut game, 1, &bad);
        }
        game.animals.known.get_mut(&1).unwrap().remove(&1);
        send(&mut game, 1, &packet);
        assert!(game.outbox.is_empty());
        game.animals.known.get_mut(&1).unwrap().insert(1);
        send(&mut game, 1, &packet);
        assert_eq!(game.outbox.len(), 1);
        let pulse = game.outbox.iter().next().unwrap();
        assert!(pulse.target == Target::Player(2));
        assert_eq!(pulse.kind, PacketType::WorldSoundPacket);
        assert_eq!(pulse.payload, packet);
        game.console_command("setrole keeper user");
        game.outbox.clear();
        send(&mut game, 1, &packet);
        assert!(game.outbox.is_empty());
    }

    #[test]
    fn invincible_is_a_runtime_health_guard_not_a_saved_stat_or_permission() {
        let (mut game, fail) = fixture();
        game.console_command("setrole keeper admin");
        game.on_animal_command(1, &spawn("ewe", "suffolk"));
        let toggle = grant("invincible", 1);
        let kill = grant("kill", 1);
        game.on_animal_command(2, &toggle);
        game.on_animal_command(1, &edit("invincible", 1.));
        assert!(!game.animals.records[&1].invincible);
        let original = serde_json::to_vec(&game.animals.records[&1]).unwrap();
        game.on_animal_command(1, &toggle);
        let dam = game.animals.records[&1].clone();
        assert!(dam.invincible);
        assert_eq!(serde_json::to_vec(&dam).unwrap(), original);
        assert!(
            !serde_json::from_slice::<Record>(&original)
                .unwrap()
                .invincible
        );
        let mut hungry = dam.clone();
        hungry.hunger = 0.9;
        hungry.thirst = 0.9;
        hungry.stress = 0.5;
        game.hourly_needs(
            &mut hungry,
            &game.animals.species["ewe"],
            true,
            game.animal_speed(),
            dam.updated + 1.,
            false,
        );
        assert_eq!(
            (hungry.hunger, hungry.thirst, hungry.health),
            (0.9, 0.9, dam.health)
        );
        game.change_animal_stress(&mut hungry, -1.);
        assert_eq!(hungry.stress, 0.5);
        game.change_animal_stress(&mut hungry, 1.);
        assert!(hungry.stress > 0.5);
        game.on_animal_command(1, &grant("addBaby", 1));
        assert!(game.animals.records[&2].invincible);
        game.on_animal_command(1, &kill);
        game.damage_animal(1, 2, 2.);
        assert_eq!(game.animals.records[&1].health, dam.health);
        assert_eq!(game.animals.records[&1].place, Place::Ground);
        let hit = |game: &mut Game| {
            game.commit_projectile_animal_damage(dam.id, 791, 2, 0.1, None, 1., false)
        };
        fail();
        assert!(hit(&mut game).is_err());
        hit(&mut game).unwrap();
        game.console_command("setrole keeper user");
        game.on_animal_command(1, &toggle);
        assert!(game.animals.records[&1].invincible);
        game.console_command("setrole keeper admin");
        game.on_animal_command(1, &toggle);
        assert!(!game.animals.records[&1].invincible);
        hit(&mut game).unwrap();
        assert_eq!(game.animals.records[&1].health, dam.health);
        game.damage_animal(1, 2, 0.05);
        assert!(game.animals.records[&1].health < dam.health);
    }

    #[test]
    fn debug_animal_grants_persist_only_authorized_items_and_laying_state() {
        use crate::game::animals::ContainerId;
        let (mut game, fail) = fixture();
        game.console_command("setrole keeper admin");
        game.on_animal_command(1, &spawn("ewe", "suffolk"));
        game.on_animal_command(1, &spawn("hen", "leghorn"));
        for actor in [1, 2] {
            game.animals.known.get_mut(&actor).unwrap().insert(2);
        }
        let bag = |player| ContainerId::PlayerInventory { player };
        let floor = ContainerId::Floor {
            x: 10705,
            y: 9254,
            z: 0,
            squares: vec![],
        };
        let grants = [
            grant("addBucketMilk", 1),
            grant("dung", 1),
            grant("addEgg", 2),
            grant("forceEgg", 2),
        ];
        let milk = game.animals.records[&1].milk;
        game.outbox.clear();
        for c in &grants {
            game.on_animal_command(2, c);
            fail();
            game.on_animal_command(1, c);
        }
        game.on_animal_command(1, &grant("addEgg", 1));
        game.on_animal_command(1, &edit("dung", 1.));
        assert!(game.outbox.is_empty());
        assert_eq!(game.animals.records[&2].eggs, 0);
        assert!(game.inventory.items_in(&floor).unwrap().is_empty());
        assert!(game.inventory.items_in(&bag(1)).unwrap().is_empty());
        assert!(game.inventory.items_in(&bag(2)).unwrap().is_empty());
        for c in &grants[..3] {
            game.on_animal_command(1, c);
        }
        let items = game.inventory.items_in(&bag(1)).unwrap();
        assert_eq!(items.len(), 1);
        let f = game.inventory_fluid(&items[0]).unwrap();
        assert_eq!((f.amount(), f.capacity()), (10., 10.));
        assert!(f.ingredients().all(|(name, _)| name == Some("SheepMilk")));
        assert_eq!(game.animals.records[&1].milk, milk);
        assert_eq!(game.animals.records[&2].eggs, 0);
        let mut fertile = grant("fertilized", 2);
        fertile.args.extend([
            (Value::Text("value".into()), Value::Bool(true)),
            (Value::Text("male".into()), Value::Number(-1.)),
        ]);
        game.on_animal_command(1, &fertile);
        game.on_animal_command(1, &grants[3]);
        assert_eq!(game.animals.records[&2].eggs, 1);
        game.console_command("setrole keeper user");
        for c in &grants {
            game.on_animal_command(1, c);
        }
        assert_eq!(game.inventory.items_in(&bag(1)).unwrap().len(), 1);
        let drops = game.inventory.items_in(&floor).unwrap();
        assert_eq!(drops.len(), 3);
        let eggs: Vec<_> = drops
            .iter()
            .filter_map(|i| i.food())
            .filter(|f| f.fertilized.is_some())
            .collect();
        assert_eq!(eggs.len(), 1);
        let info = eggs[0].fertilized.as_ref().unwrap();
        assert_eq!(info.mother_id, 2);
        assert_eq!(info.fertilized_time, 0);
        assert_eq!(info.time_to_hatch, 504);
        assert_eq!(info.animal_hatch_breed, "leghorn");
        assert!(!info.genome.is_empty());
    }

    #[test]
    fn breeding_timers_use_native_toggles_and_filter_the_receiver() {
        let (mut game, fail) = fixture();
        game.console_command("setrole keeper admin");
        for (kind, breed) in [
            ("ewe", "suffolk"),
            ("hen", "leghorn"),
            ("cockerel", "leghorn"),
            ("ram", "suffolk"),
        ] {
            game.on_animal_command(1, &spawn(kind, breed));
        }
        for actor in [1, 2] {
            game.animals
                .known
                .get_mut(&actor)
                .unwrap()
                .extend([2, 3, 4]);
        }
        let cmd = |id: i16, verb: &str, val: Value, male: Option<i16>| {
            let mut c = edit(verb, 0.);
            c.args[0].1 = Value::Number(f64::from(id));
            c.args[1].1 = val;
            if let Some(male) = male {
                c.args
                    .push((Value::Text("male".into()), Value::Number(f64::from(male))))
            }
            c
        };
        let pregnant = |on| cmd(1, "pregnant", Value::Bool(on), None);
        let fertile = |on, male| cmd(2, "fertilized", Value::Bool(on), Some(male));
        game.on_animal_command(2, &pregnant(true));
        game.on_animal_command(1, &fertile(true, 4));
        game.on_animal_command(1, &fertile(true, 1));
        game.on_animal_command(1, &fertile(true, 99));
        assert!(game.animals.records[&1].pregnancy.is_none());
        assert!(game.animals.records[&2].fertility.is_none());
        game.outbox.clear();
        fail();
        game.on_animal_command(1, &pregnant(true));
        assert!(game.outbox.is_empty());
        assert!(game.animals.records[&1].pregnancy.is_none());
        game.on_animal_command(1, &pregnant(true));
        game.on_animal_command(1, &edit("pregnancyTime", 7.));
        game.on_animal_command(1, &pregnant(false));
        assert!(game.animals.records[&1].pregnancy.is_none());
        game.on_animal_command(1, &pregnant(true));
        game.on_animal_command(1, &edit("pregnancyTime", -1.));
        assert_eq!(
            game.animals.records[&1]
                .pregnancy
                .as_ref()
                .unwrap()
                .elapsed_days,
            7
        );
        game.on_animal_command(1, &fertile(true, -1));
        game.on_animal_command(1, &cmd(2, "fertilizedTime", Value::Number(12.), None));
        game.on_animal_command(1, &fertile(false, -1));
        assert!(game.animals.records[&2].fertility.is_none());
        game.on_animal_command(1, &fertile(true, 3));
        let f = game.animals.records[&2].fertility.as_ref().unwrap();
        assert_eq!(f.elapsed_hours, 12);
        assert!(!f.father_genome.is_empty());
        assert_eq!(f.father_genome, game.animals.records[&3].genome);
        for (id, flag, level) in [(1, 16, 3), (2, 2048, 3), (3, 4096, 4)] {
            let a = &game.animals.records[&id];
            let raw = a
                .view(
                    id,
                    &game.animals.species[&a.kind],
                    Location::Ground,
                    game.world_age,
                    false,
                )
                .save();
            for (near, staff, skill, shown) in [
                (true, false, level - 1, false),
                (true, false, level, true),
                (false, false, 10, false),
                (true, true, 0, true),
            ] {
                let mut view = a.view(
                    id,
                    &game.animals.species[&a.kind],
                    Location::Ground,
                    game.world_age,
                    false,
                );
                view.acceptance = near.then_some(9);
                game.animal_detail_flags(&mut view, staff, skill);
                let mut out = Vec::new();
                view.network(false, &mut out);
                assert_eq!(u16::from_be_bytes([out[0], out[1]]) & flag != 0, shown);
                assert_eq!(view.save(), raw);
            }
        }
        game.console_command("setrole keeper user");
        game.on_animal_command(1, &pregnant(false));
        game.on_animal_command(1, &fertile(false, -1));
        assert!(game.animals.records[&1].pregnancy.is_some());
        assert!(game.animals.records[&2].fertility.is_some());
    }

    #[test]
    fn editor_skeleton_is_a_live_animal_then_one_bone_yield_even_via_butcher() {
        let (mut game, fail) = fixture();
        let mut cmd = spawn("cow", "holstein");
        cmd.args.last_mut().unwrap().1 = Value::Bool(true);
        game.on_animal_command(2, &cmd);
        assert!(game.animals.records.is_empty());
        game.console_command("setrole keeper admin");
        fail();
        game.on_animal_command(1, &cmd);
        assert!(game.animals.records.is_empty());
        game.on_animal_command(1, &cmd);
        game.console_command("setrole keeper user");
        game.on_animal_command(1, &cmd);
        assert_eq!(game.animals.records.len(), 1);
        let fresh = &game.animals.records[&1];
        assert!(fresh.health > 0. && fresh.editor_skeleton);
        let saved: Record = serde_json::from_slice(
            &game.inventory.store().meta("m8:animal:1").unwrap()).unwrap();
        assert!(saved.editor_skeleton);
        game.kill_animal(1, 1).unwrap();
        let square = game.inventory.store().corpses_in_chunk(10705 / 8, 9254 / 8).pop().unwrap();
        let identity = nec_proto::lifecycle::DeadBody::saved_id(&square.appearance).unwrap();
        let dead = &game.animals.records[&1];
        let fields = dead.butchery_data(&game.animals.species["cow"], game.world_age);
        assert_eq!(Value::get(&fields, "skeleton"), Some(&Value::Text("true".into())));
        assert_eq!(Value::get(&fields, "parts"), Some(&Value::Bool(true)));
        game.outbox.clear();
        fail();
        assert!(game.butcher_animal(2, identity).is_err());
        assert!(game.outbox.is_empty());
        assert_eq!(game.inventory.corpses_on(10705, 9254, 0), 1);
        game.butcher_animal(2, identity).unwrap();
        assert!(game.take_animal_bones(1, identity).is_err());
        assert!(game.butcher_animal(2, identity).is_err());
        let items = game.inventory.player_inventory(2).unwrap().items;
        let count = |name| items.iter().filter(|i| {
            Some(i.registry_id()) == game.inventory.catalog().lookup(name)
        }).count();
        assert_eq!(count("Base.Cow_Skull"), 1);
        assert_eq!(count("Base.Cow_Head_Holstein") + count("Base.Steak"), 0);
        assert!(count("Base.AnimalBone") > 0 && count("Base.LargeAnimalBone") > 0);
        assert_eq!(game.inventory.corpses_on(10705, 9254, 0), 0);
    }

    #[test]
    fn admin_ground_spawn_age_fleece_and_single_birth_use_species_and_genes() {
        let (mut game, fail) = fixture();
        let add = spawn("ewe", "suffolk");
        game.on_animal_command(1, &add);
        assert!(game.animals.records.is_empty());
        game.console_command("setrole keeper admin");
        game.on_animal_command(1, &add);
        let a = &game.animals.records[&1];
        assert_eq!(a.age_days(game.world_age), 180);
        assert_eq!((a.milk, a.wool, a.hunger, a.thirst), (0., 0., 0., 0.));
        assert!(!a.genome.is_empty());
        let text = |verb, val: &str| {
            let mut cmd = edit(verb, 0.);
            cmd.args[1].1 = Value::Text(val.into());
            cmd
        };
        game.on_animal_command(1, &text("setAge", "17"));
        assert_eq!(game.animals.records[&1].age_days(game.world_age), 180);
        game.on_animal_command(1, &text("setAge", "211"));
        game.on_animal_command(1, &text("setAge", "NaN"));
        game.on_animal_command(1, &text("setWool", "100"));
        let a = &game.animals.records[&1];
        assert_eq!(a.age_days(game.world_age), 211);
        assert_eq!(a.wool, 20. * game.animals.needs[&1].max_wool.unwrap());
        game.on_animal_command(1, &text("setWool", "2.5"));
        assert_eq!(game.animals.records[&1].wool, 2.5);
        game.on_animal_command(1, &edit("setMilk", 3.5));
        assert_eq!(game.animals.records[&1].milk, 0.);
        let mut baby = edit("addBaby", 0.);
        baby.args.pop();
        game.on_animal_command(2, &baby);
        assert_eq!(game.animals.next, 1);
        fail();
        game.on_animal_command(1, &baby);
        assert_eq!(game.animals.next, 1);
        assert!(game.animals.records[&1].lactation.is_none());
        assert!(game.inventory.store().meta("m8:animal:2").is_none());
        game.on_animal_command(1, &baby);
        assert_eq!(game.animals.next, 2);
        let child = &game.animals.records[&2];
        assert_eq!(child.mother, Some(1));
        assert_eq!(child.kind, "lamb");
        assert_eq!(child.breed.as_deref(), Some("suffolk"));
        assert!(!child.genome.is_empty());
        assert!(game.inventory.store().meta("m8:animal:2").is_some());
        assert!(game.animals.records[&1].lactation.unwrap().active);
        game.on_animal_command(1, &edit("setMilk", 3.5));
        let a = &game.animals.records[&1];
        assert_eq!((a.milk, a.lactation.unwrap().capacity), (3.5, 3.5));
        game.on_animal_command(1, &edit("setMilk", 0.5));
        let a = &game.animals.records[&1];
        assert_eq!(a.milk, 0.5);
        assert!((0.51..=0.53).contains(&a.lactation.unwrap().capacity));
        game.console_command("setrole keeper user");
        game.on_animal_command(1, &baby);
        game.on_animal_command(1, &text("setAge", "18"));
        assert_eq!(game.animals.next, 2);
        assert_eq!(game.animals.records[&1].age_days(game.world_age), 211);
    }

    #[test]
    fn animal_stats_commit_before_delivery_and_acceptance_is_per_keeper() {
        let (mut game, fail) = fixture();
        let record = Record::newborn(101, "ewe".into(), (10705, 9254, 0), -5280.);
        game.commit_animal(1, record, &[], vec![]).unwrap();
        game.animals.acceptance.insert((1, 2), 18.6);
        let full = edit("acceptance", 100.);
        game.on_animal_command(1, &full);
        assert!(game.animals.records[&1].keeper_acceptance.is_empty());
        game.console_command("setrole keeper admin");
        game.outbox.clear();
        fail();
        game.on_animal_command(1, &full);
        for bad in [
            edit("acceptance", 101.),
            edit("setHunger", -1.),
            edit("setStress", f64::NAN),
            edit("setThirst", 1.01),
        ] {
            game.on_animal_command(1, &bad);
        }
        assert!(game.animals.records[&1].keeper_acceptance.is_empty());
        assert!(!game.animals.acceptance.contains_key(&(1, 1)));
        assert!(game.outbox.is_empty());
        game.on_animal_command(1, &full);
        let a = &game.animals.records[&1];
        assert_eq!(a.keeper_acceptance["0:keeper"], 100.);
        assert_eq!(game.outbox.len(), 2);
        for (who, level) in [(1, 100), (2, 19)] {
            let mut view = a.view(
                1,
                &game.animals.species["ewe"],
                Location::Ground,
                game.world_age,
                true,
            );
            view.acceptance = game.receiver_acceptance(who, 1, a, false);
            view.show_milk_capacity = who == 1;
            assert_eq!(view.acceptance, Some(level));
            let packet = game
                .outbox
                .iter()
                .find(|p| p.target == Target::Player(who))
                .unwrap();
            let mut wire = Vec::new();
            view.network(false, &mut wire);
            assert_eq!(wire[1] & 128, 128);
            assert!(packet.payload.windows(wire.len()).any(|w| w == wire));
            wire.clear();
            view.location = Location::Hidden;
            view.network(false, &mut wire);
            assert_eq!(wire[1] & 128, 0);
        }
        game.positions.insert(2, (10715.5, 9264.5, 0.));
        assert_eq!(game.receiver_acceptance(2, 1, a, false), Some(19));
        game.positions.insert(2, (10716., 9264.5, 0.));
        assert_eq!(game.receiver_acceptance(2, 1, a, false), None);
        assert_eq!(game.receiver_acceptance(2, 1, a, true), Some(19));
        for cmd in [
            edit("setStress", 37.),
            edit("setHunger", 1.),
            edit("setThirst", 0.42),
        ] {
            game.on_animal_command(1, &cmd);
        }
        game.console_command("setrole keeper user");
        game.on_animal_command(1, &edit("setStress", 0.));
        let a = &game.animals.records[&1];
        assert_eq!((a.stress, a.hunger, a.thirst), (0.37, 1., 0.42));
        game.animals.acceptance.clear();
        game.names.insert(1, "someone".into());
        game.restore_keeper_acceptance(1, &[1]);
        assert!(game.animals.acceptance.is_empty());
        game.names.insert(2, "keeper".into());
        game.restore_keeper_acceptance(2, &[1]);
        assert_eq!(game.animals.acceptance[&(1, 2)], 100.);
    }
}

impl Game {
    // Online IDs can change or be assigned to someone else after a restart.
    fn keeper_key(&self, actor: i16) -> Option<String> {
        Some(format!(
            "{}:{}",
            self.slots.get(&actor)?,
            self.names.get(&actor)?.to_ascii_lowercase()
        ))
    }

    pub(super) fn restore_keeper_acceptance(&mut self, actor: i16, full: &[i16]) {
        if full.is_empty() {
            return;
        }
        let Some(key) = self.keeper_key(actor) else {
            return;
        };
        for &id in full {
            if let Some(value) = self
                .animals
                .records
                .get(&id)
                .and_then(|a| a.keeper_acceptance.get(&key))
            {
                // An area reload must not discard gains made in this session.
                self.animals.acceptance.entry((id, actor)).or_insert(*value);
            }
        }
    }

    pub(super) fn receiver_acceptance(
        &self,
        actor: i16,
        id: i16,
        record: &Record,
        staff: bool,
    ) -> Option<u8> {
        // NetworkPlayerAI.set(AnimalPacket) checks 2D Manhattan distance.
        if !staff {
            let &(x, y, _) = self.positions.get(&actor)?;
            if (x - record.position[0]).abs() + (y - record.position[1]).abs() > 20. {
                return None;
            }
        }
        let level = self
            .animals
            .acceptance
            .get(&(id, actor))
            .copied()
            .unwrap_or_default();
        Some(level.round().clamp(0., 100.) as u8)
    }

    // ClientCommands.lua uses the role capability checked by on_animal_command.
    // The local cheat switches only control which menu/overlays are shown.
    pub(super) fn edit_animal_stats(&mut self, actor: i16, command: &Command) {
        let Some(id) = command.integer("id").and_then(|v| i16::try_from(v).ok()) else {
            return;
        };
        let Some(record) = self.animals.records.get(&id) else {
            return;
        };
        let at = record.at();
        if record.health <= 0.
            || record.place != Place::Ground
            || !self.near_site(actor, at, 24.)
            || !self.house_interaction_allowed(actor, at.0, at.1)
            || !self
                .animals
                .known
                .get(&actor)
                .is_some_and(|ids| ids.contains(&id))
        {
            return;
        }
        if command.verb == "attackPlayer" {
            // ClientCommands calls goAttack(player) without assigning
            // fightingOpponent. Follow the path request, but don't inject
            // an opponent into the separate stress/contact damage path.
            if command.args.len() == 1
                && record.tied.is_none()
                && self.seated_position(actor).is_none()
                && !self.animals.leads.contains_key(&id)
                && !self.animals.pursuing.contains_key(&id)
                && !self.animals.flights.contains_key(&id)
                && !self.animals.nursing.contains_key(&id)
            {
                let (x, y, _) = self.positions[&actor];
                let goal = (x.floor() as i32, y.floor() as i32);
                let idle = self.animals.idle.entry(id).or_default();
                *idle = Default::default();
                idle.destination = (goal != (at.0, at.1)).then_some(goal);
            }
            return;
        }
        if command.verb == "updateStatsAway" {
            // The context menu has one fixed operation. Do not let a
            // client supply an unbounded catch-up loop or a negative age.
            if command.args.len() == 2 && command.integer("value") == Some(24) {
                self.editor_meta_day(id, record.clone());
            }
            return;
        }
        if command.verb == "invincible" {
            if command.args.len() == 1 {
                let value = !record.invincible;
                self.animals.records.get_mut(&id).unwrap().invincible = value;
            }
            return;
        }
        if matches!(
            command.verb.as_str(),
            "forceSit" | "forceWander" | "randomIdle" | "happy"
        ) {
            if command.args.len() == 1 {
                self.edit_animal_idle(id, &command.verb);
            }
            return;
        }
        if matches!(
            command.verb.as_str(),
            "pregnant" | "pregnancyTime" | "fertilized" | "fertilizedTime"
        ) {
            self.edit_breeding(actor, id, record.clone(), command);
            return;
        }
        if matches!(
            command.verb.as_str(),
            "addBucketMilk" | "addEgg" | "forceEgg" | "dung"
        ) {
            if command.args.len() == 1 {
                self.editor_yield(actor, id, record.clone(), &command.verb);
            }
            return;
        }
        if command.verb == "addBaby" {
            if command.args.len() == 1 {
                self.editor_birth(id, record.clone());
            }
            return;
        }
        let relationship = command.verb == "acceptance";
        if command.args.len() != if relationship { 3 } else { 2 } {
            return;
        }
        let field = if relationship { "acceptance" } else { "value" };
        let verb = command.verb.as_str();
        let value = match Value::get(&command.args, field) {
            Some(Value::Number(v)) => *v,
            // These two ISTextBox callbacks send the original text.
            Some(Value::Text(s)) if matches!(verb, "setAge" | "setWool") => {
                let Ok(v) = s.trim().parse::<f64>() else {
                    return;
                };
                v
            }
            _ => return,
        };
        let max = match verb {
            "acceptance" | "setStress" => 100.,
            "setAge" => f64::from(i32::MAX / 24),
            "setWool" | "setMilk" => f64::from(f32::MAX),
            _ => 1.,
        };
        if !(0.0..=max).contains(&value) || (verb == "setAge" && value.fract() != 0.) {
            return;
        }
        let Some(species) = self.animals.species.get(&record.kind) else {
            return;
        };
        let genes = self
            .animals
            .needs
            .get(&record.id)
            .copied()
            .unwrap_or_default();
        let days = (value as i32).max(species.min_age);
        let value = value as f32;
        let mut next = record.clone();
        let mut keeper = None;
        match command.verb.as_str() {
            "acceptance" => {
                let Some(who) = command
                    .integer("player")
                    .and_then(|v| i16::try_from(v).ok())
                else {
                    return;
                };
                if !self.positions.contains_key(&who)
                    || self.dead.contains(&who)
                    || self.pending_player_deaths.contains_key(&who)
                {
                    return;
                }
                let Some(key) = self.keeper_key(who) else {
                    return;
                };
                next.keeper_acceptance.insert(key, value);
                keeper = Some(who);
            }
            "setStress" => next.stress = value / 100.,
            "setHunger" => next.hunger = value,
            "setThirst" => next.thirst = value,
            "setWool" if species.wool > 0. => {
                next.wool = value.min(species.wool * genes.max_wool.unwrap_or(1.));
            }
            "setMilk" if next.producing_milk(species) => {
                let mut state = next.milk_state(species, genes);
                state.capacity = value;
                if value < next.milk {
                    state.grow_capacity(
                        species.milk * genes.max_milk.unwrap_or(1.),
                        &mut self.craft_wear_rng,
                    );
                    state.last = self.world_age;
                }
                next.milk = value;
                next.lactation = Some(state);
            }
            "setAge" => {
                // setAgeDebug reinitializes size and weight. Moving the age
                // clock must not also fast-forward gestation or egg laying.
                next.born = self.world_age - f64::from(days) * 24.;
                next.age_bonus = None;
                next.initial_age_days = 0;
                next.size_day = Some(days);
                next.egg_day = Some(i64::from(days));
                if let Some(p) = next.pregnancy.as_mut() {
                    p.boundary = i64::from(days);
                }
                next.body_size = None;
                next.body_weight = None;
                let previous = next.updated;
                next.updated = self.world_age;
                next.clamp_size(species, genes);
                next.updated = previous;
            }
            _ => return,
        }
        if self.commit_animal(id, next, &[], Vec::new()).is_ok() {
            if let Some(who) = keeper {
                self.animals.acceptance.insert((id, who), value);
            }
            self.publish_animal(id, true);
        }
    }

    fn editor_meta_day(&mut self, id: i16, mut animal: Record) {
        let species = &self.animals.species[&animal.kind];
        if animal.is_wild(species) {
            return;
        }
        // IsoAnimal.updateStatsAway advances age at the sandbox rate, but
        // invokes hourGrow(true) only 24 times and growUp(true) once.
        // End the synthetic interval at now so the next live update neither
        // repeats it nor stalls waiting for the world clock to catch up.
        let now = self.world_age;
        self.advance_animal_age(&mut animal, species, true);
        animal.born -= 24. * f64::from(self.animals.rules.age_rate);
        animal.updated = now - 24.;
        let sitting = self.animals.idle.get(&id).is_some_and(|s| s.sitting);
        self.hourly_needs(
            &mut animal,
            species,
            false,
            self.animal_speed(),
            now,
            sitting,
        );
        if animal.health <= 0. {
            let _ = self.commit_animal_body(id, animal, -1, None, vec![]);
            return;
        }
        if self.predator_strikes(&animal, species, now, 24) {
            let _ = self.commit_predator_death(id, animal, now);
            return;
        }
        animal.updated = now;
        animal.unloaded_hour = None;
        animal.pen_left_hour = None;
        let boundary = growth_day(now, animal.born);
        animal.eggs = 0;
        animal.egg_day = Some(boundary);
        if let Some(p) = &mut animal.pregnancy {
            p.elapsed_days = p.elapsed_days.saturating_add(1);
            p.boundary = boundary;
        }
        if let Some(f) = &mut animal.fertility {
            f.elapsed_hours = f.elapsed_hours.saturating_add(24);
        }
        animal.advance_fertility(species, now);
        if self.commit_animal(id, animal, &[], vec![]).is_ok() {
            self.publish_animal(id, true);
        }
    }

    fn editor_birth(&mut self, id: i16, mut dam: Record) {
        let Some(s) = self.animals.species.get(&dam.kind) else {
            return;
        };
        if !dam.is_female(s) || s.eggs.is_some() || s.juvenile {
            return;
        }
        let day = growth_day(self.world_age, dam.born);
        let Some(mut young) = self.stage_animal_litter(&dam, s, self.world_age, day, 1) else {
            return;
        };
        let Some((new_id, child)) = young.pop() else {
            return;
        };
        self.start_lactation(&mut dam, s, self.world_age);
        if s.pregnancy_interval > 0 {
            let factor = [0.01_f32, 0.2, 0.7, 1., 2., 3.]
                [usize::from(self.sandbox.animal_pregnancy_time.clamp(1, 6) - 1)];
            dam.next_pregnancy = Some(
                self.world_age + 24. * f64::from((s.pregnancy_interval as f32 * factor) as i32),
            );
        }
        dam.fertility = None;
        if let Some(p) = dam.pregnancy.as_mut() {
            p.father_genome.clear();
        }
        let mut writes = Vec::new();
        let Ok(birth) = self.prepare_animal_change(new_id, child, &mut writes) else {
            return;
        };
        if self.commit_animal(id, dam, &[], writes).is_err() {
            return;
        }
        self.install_animal_change(birth);
        self.animals.next_relevance = 0;
        self.publish_animal(id, true);
    }
}
