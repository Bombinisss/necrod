use super::{animal, vermin::Flight, At, ContainerId, Game, PacketType, Record, Target};

pub(super) struct Follow {
    due: f64,
    route: Option<Flight>,
}

impl Game {
    pub(super) fn available_lead(&mut self, actor: i16) -> Option<i32> {
        let ropes = self
            .inventory
            .items_in(&ContainerId::PlayerInventory { player: actor })
            .ok()?;
        let mut ids = ropes
            .iter()
            .filter(|item| {
                self.inventory
                    .catalog()
                    .info(item.registry_id())
                    .is_some_and(|info| info.full_type == "Base.Rope")
            })
            .map(|i| i.id());
        let first = ids.next()?;
        // Stock leaves the first rope equipped and reserves one per attached animal.
        let used = self
            .animals
            .leads
            .values()
            .filter(|&&who| who == actor)
            .count();
        (used == 0 || ids.count() >= used).then_some(first)
    }

    pub(super) fn send_lead(&mut self, recipient: i16, id: i16, owner: i16, remove: bool) {
        self.outbox.push(crate::game::Outgoing {
            target: Target::Player(recipient),
            kind: PacketType::AnimalCommand,
            payload: animal::player_lead(id, owner, remove),
            ordered_with_profile: true,
        });
    }

    pub(super) fn change_lead(&mut self, id: i16, owner: Option<i16>) {
        let previous = self.animals.leads.remove(&id);
        self.animals.follow.remove(&id);
        if let Some(actor) = owner {
            self.animals.leads.insert(id, actor);
        }
        if previous == owner {
            return;
        }
        for recipient in self.known_animal_recipients(id) {
            if let Some(old) = previous {
                self.send_lead(recipient, id, old, true);
            }
            if let Some(actor) = owner {
                self.send_lead(recipient, id, actor, false);
            }
        }
    }

    // Resolve separation before relevance drops the last observer.
    pub(super) fn expire_leads(&mut self) {
        let released: Vec<_> = self
            .animals
            .leads
            .iter()
            .filter_map(|(&id, &actor)| {
                let pair = self
                    .animals
                    .records
                    .get(&id)
                    .zip(self.positions.get(&actor));
                let active = pair.is_some_and(|(a, &(x, y, _))| {
                    !self.dead.contains(&actor)
                        && a.health > 0.
                        && a.place == super::Place::Ground
                        && (x - a.position[0]).hypot(y - a.position[1]) < 15.
                });
                (!active).then_some(id)
            })
            .collect();
        for id in released {
            self.change_lead(id, None);
        }
    }

    pub(super) fn lead_step(&mut self, id: i16, actor: i16, a: &Record, now: u64) -> Option<At> {
        let &(x, y, z) = self.positions.get(&actor)?;
        let dx = x - a.position[0];
        let dy = y - a.position[1];
        let distance = dx.hypot(dy);
        let mut follow = self.animals.follow.remove(&id).unwrap_or(Follow {
            due: 0.,
            route: None,
        });
        // BaseAnimalBehavior.followChr checks the rope at intervals. Once
        // started, the path can continue even after the player stops.
        if self.world_age >= follow.due {
            follow.due = self.world_age + 150. / (120. * self.sandbox.minutes_per_day());
            let moving = self
                .animals
                .player_motion_ms
                .get(&actor)
                .is_some_and(|&last| now.saturating_sub(last) < 1000);
            if distance >= 4. || (moving && distance > 2.) {
                follow.route = Some(Flight::new((
                    (x - dx / distance).floor() as i32,
                    (y - dy / distance).floor() as i32,
                )));
            }
        }
        let pos = a.at();
        let step = if distance <= 1.5 || z.floor() as i32 != pos.2 {
            None
        } else {
            follow.route.as_mut().and_then(|route| {
                route.step(pos, |from, to| {
                    !self.water_tile(to)
                        && self.site(to).is_some_and(|s| s.room.is_none())
                        && self.animal_topology_obstacle(from, to).is_none()
                        && self.animal_topology_allows_standing(to)
                })
            })
        };
        if step.is_none() {
            follow.route = None;
        }
        self.animals.follow.insert(id, follow);
        step
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::animals::{AnimalRules, Job, Operation, Place};
    use std::collections::HashSet;

    #[test]
    fn reordered_refreshes_do_not_duplicate_or_revive_a_lead() {
        let mut game = crate::game::animals::tests::with_hen();
        game.change_lead(1, Some(2));
        game.outbox.clear();
        // Deleted IDs, then repeated requests including a missing animal.
        let req = [0, 0, 0, 1, 0, 1, 0, 0, 0, 3, 0, 1, 0, 9, 0, 1];
        game.on_animal_packet(1, PacketType::AnimalUpdateUnreliable, &req);
        assert_eq!(game.outbox.len(), 2);
        assert_eq!(game.outbox[0].kind, PacketType::AnimalUpdateReliable);
        assert_eq!(game.outbox[1].payload, animal::player_lead(1, 2, false));
        assert!(game
            .outbox
            .iter()
            .all(|m| m.ordered_with_profile && m.target == Target::Player(1)));
        game.outbox.clear();
        game.on_animal_packet(1, PacketType::AnimalUpdateReliable, &req);
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox[0].kind, PacketType::AnimalUpdateReliable);
        game.change_lead(1, None);
        assert_eq!(game.outbox[1].payload, animal::player_lead(1, 2, true));
        game.outbox.clear();
        for kind in [
            PacketType::AnimalUpdateUnreliable,
            PacketType::AnimalUpdateReliable,
        ] {
            game.on_animal_packet(1, kind, &req);
            game.on_animal_packet(1, kind, &req[..11]);
            game.on_animal_packet(
                1,
                PacketType::AnimalCommand,
                &animal::player_lead(1, 2, false),
            );
        }
        assert_eq!(game.outbox.len(), 2);
        assert!(game
            .outbox
            .iter()
            .all(|m| m.kind == PacketType::AnimalUpdateReliable));
        assert!(game.animals.leads.is_empty());
        assert_eq!(game.animals.records[&1].place, Place::Ground);
    }

    #[test]
    fn separated_lead_releases_once_at_fifteen_tiles() {
        let mut game = crate::game::animals::tests::with_hen();
        let a = game.animals.records[&1].clone();
        game.animals.known.insert(1, HashSet::from([1]));
        game.change_lead(1, Some(1));
        game.outbox.clear();
        game.positions
            .insert(1, (a.position[0] + 3., a.position[1], 0.));
        assert!(game.lead_step(1, 1, &a, 0).is_none());
        assert!(game.animals.leads.contains_key(&1));
        game.positions
            .insert(1, (a.position[0] + 15., a.position[1], 0.));
        game.expire_leads();
        game.expire_leads();
        assert!(game.animals.leads.is_empty());
        assert!(game.animals.follow.is_empty());
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox[0].payload, animal::player_lead(1, 1, true));
    }

    #[test]
    fn matched_lead_commands_reserve_ropes_and_release_on_disconnect() {
        // Stock frames 2192 and 4251.
        let mut expected = [0u8; 28];
        expected[..12].copy_from_slice(&[5, 0, 0x28, 0xe7, 0, 4, 0, 0, 0, 255, 255, 4]);
        expected[24..].fill(255);
        assert_eq!(animal::player_lead(10471, 4, false), expected);
        expected[1] = 1;
        assert_eq!(animal::player_lead(10471, 4, true), expected);
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 55));
        game.load_animals(Some(&media), "", AnimalRules::default())
            .unwrap();
        for actor in [1, 2] {
            let name = format!("keeper{actor}");
            let desc = nec_proto::default_survivor_desc(&name, "test");
            game.prepare_character(actor, &name, 0, &[], &desc, &[])
                .unwrap();
            game.positions.insert(actor, (10.5, 10.5, 0.));
            game.animals.known.insert(actor, HashSet::from([1, 2, 3]));
        }
        for id in 1..=3 {
            let a = Record::newborn(
                100 + id,
                if id == 3 { "hen" } else { "ewe" }.into(),
                (11, 10, 0),
                -5280.,
            );
            game.commit_animal(id, a, &[], vec![]).unwrap();
        }
        let job = |id, remove| Job {
            id,
            target: None,
            operation: Operation::Lead(remove),
            duration: 600,
        };
        let give = |game: &mut Game, actor, name: &str| {
            let edit = game.animal_reward(actor, name).unwrap();
            let item = edit.insert.as_ref().unwrap().id();
            game.inventory.apply_item_edits(&[edit], vec![]).unwrap();
            item
        };
        give(&mut game, 1, "Base.Twine");
        assert!(game.finish_animal_action(1, job(1, false)).is_err());
        let first = give(&mut game, 1, "Base.Rope");
        give(&mut game, 2, "Base.Rope");
        game.outbox.clear();
        game.finish_animal_action(1, job(1, false)).unwrap();
        assert_eq!(game.hands[&1].0, first);
        assert!(game.finish_animal_action(1, job(1, false)).is_err());
        assert!(game.finish_animal_action(1, job(2, false)).is_err());
        assert!(game.finish_animal_action(2, job(1, false)).is_err());
        assert!(game.finish_animal_action(2, job(1, true)).is_err());
        assert!(game.finish_animal_action(2, job(3, false)).is_err());
        let recipients = |game: &Game, remove| {
            let mut ids = game
                .outbox
                .iter()
                .filter_map(|m| match m.target {
                    Target::Player(id)
                        if m.kind == PacketType::AnimalCommand
                            && m.payload == animal::player_lead(1, 1, remove) =>
                    {
                        Some(id)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            ids.sort();
            ids
        };
        assert_eq!(recipients(&game, false), vec![1, 2]);
        // Late and reordered client reports cannot move the lead to another player.
        for remove in [true, false, true] {
            game.on_animal_packet(
                2,
                PacketType::AnimalCommand,
                &animal::player_lead(1, 2, remove),
            );
        }
        assert_eq!(game.animals.leads[&1], 1);
        give(&mut game, 1, "Base.Rope");
        game.finish_animal_action(1, job(2, false)).unwrap();
        game.finish_animal_action(1, job(1, true)).unwrap();
        assert_eq!(recipients(&game, true), vec![1, 2]);
        assert_eq!(game.hands[&1].0, first);
        assert_eq!(game.animals.records[&1].place, Place::Ground);
        game.finish_animal_action(1, job(1, false)).unwrap();
        game.outbox.clear();
        game.leave_animals(1);
        assert_eq!(recipients(&game, true), vec![2]);
        assert!(game.animals.leads.is_empty());
    }
}
