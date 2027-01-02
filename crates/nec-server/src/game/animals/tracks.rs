use super::{At, Deserialize, HashMap, Rng, Serialize, Track};

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub(super) enum TraceKind {
    #[default]
    Footstep,
    Dung,
    Twigs,
}

impl TraceKind {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Footstep => "footstep",
            Self::Dung => "poop",
            Self::Twigs => "brokentwigs",
        }
    }
}

pub(super) struct Evidence {
    pub item: String,
    pub minimum: u8,
    pub chance: f32,
}

pub(super) struct Walking {
    base: HashMap<String, u32>,
    weights: [u32; 3],
    items: HashMap<String, [Evidence; 2]>,
}

// Walk entries in stock HashMap bucket order. The first cumulative
// comparison in AnimalTracksDefinitions.getRandomTrack is inclusive.
const WALK: [TraceKind; 3] = [TraceKind::Twigs, TraceKind::Footstep, TraceKind::Dung];

impl Walking {
    pub(super) fn load<'a>(field: &impl Fn(&str) -> Option<&'a str>) -> Option<Self> {
        let mut base = HashMap::new();
        let mut items = HashMap::new();
        let mut weights = [0; 3];
        let path =
            |kind: TraceKind| format!("AnimalTracksDefinitions.trackType[\"{}\"]", kind.name());
        for (i, kind) in WALK.into_iter().enumerate() {
            weights[i] = field(&format!("{}.chanceToSpawn", path(kind)))?
                .parse()
                .ok()?;
        }
        for group in ["deer", "rabbit"] {
            let prefix = format!("AnimalTracksDefinitions.animallist[\"{group}\"]");
            let chance: f32 = field(&format!("{prefix}.chanceToFindTrack"))?
                .parse()
                .ok()?;
            let entry = |kind: TraceKind| {
                let key = format!("{prefix}.tracks[\"{}\"].item", kind.name());
                Some(Evidence {
                    item: field(&key)?.trim_matches('"').into(),
                    minimum: field(&format!("{}.minskill", path(kind)))?.parse().ok()?,
                    chance: chance
                        + field(&format!("{}.chanceToFindTrack", path(kind)))?
                            .parse::<f32>()
                            .ok()?,
                })
            };
            items.insert(
                group.into(),
                [entry(TraceKind::Dung)?, entry(TraceKind::Twigs)?],
            );
            base.insert(
                group.into(),
                field(&format!("{prefix}.trackChance[\"walk\"]"))?
                    .parse()
                    .ok()?,
            );
        }
        Some(Self {
            base,
            weights,
            items,
        })
    }

    pub(super) fn item(&self, track: &Track) -> Option<&Evidence> {
        match track.kind {
            TraceKind::Footstep => None,
            kind => Some(&self.items.get(&track.animal)?[usize::from(kind == TraceKind::Twigs)]),
        }
    }

    fn denominator(&self, group: &str, setting: u8) -> Option<u32> {
        let factor = match setting {
            2 => 500,
            3 => 300,
            4 => 150,
            5 => 50,
            6 => 15,
            _ => return None,
        };
        self.base.get(group)?.checked_mul(factor)
    }

    pub(super) fn roll(&self, group: &str, setting: u8, rng: &mut Rng) -> Option<TraceKind> {
        if rng.below(self.denominator(group, setting)?) != 0 {
            return None;
        }
        let draw = rng.below(self.weights.iter().sum());
        let mut threshold = 0;
        WALK.into_iter()
            .zip(self.weights)
            .find_map(|(kind, weight)| {
                threshold += weight;
                (draw <= threshold).then_some(kind)
            })
    }
}

impl Track {
    pub(super) fn moving(
        kind: TraceKind,
        animal: &str,
        mut at: At,
        direction: u8,
        age: f64,
        rng: &mut Rng,
    ) -> Self {
        at.0 += rng.below(4) as i32 - 2;
        at.1 += rng.below(4) as i32 - 2;
        Self {
            kind,
            at,
            direction,
            animal: animal.into(),
            age,
            revealed: false,
            stock_direction: true,
            item: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::animals::{ContainerId, Footstep, Game};
    use nec_proto::PacketType;

    #[test]
    fn stock_walk_odds_types_and_old_records() {
        let media = nec_game::find_media_dir().unwrap();
        let walking = Footstep::load(&media).unwrap().walking;
        for animal in ["deer", "rabbit"] {
            assert_eq!(walking.denominator(animal, 1), None);
            for (index, n) in [400000, 240000, 120000, 40000, 12000]
                .into_iter()
                .enumerate()
            {
                assert_eq!(walking.denominator(animal, index as u8 + 2), Some(n));
            }
        }
        let mut rng = Rng::new(340);
        let mut hits = [0; 3];
        for _ in 0..6_000_000 {
            if let Some(kind) = walking.roll("rabbit", 6, &mut rng) {
                hits[WALK.iter().position(|k| *k == kind).unwrap()] += 1;
            }
        }
        assert!(
            (200..310).contains(&hits[0])
                && (122..235).contains(&hits[1])
                && (35..100).contains(&hits[2]),
            "{hits:?}"
        );
        let legacy: Track =
            serde_json::from_str(r#"{"at":[3,4,0],"age":2.5,"direction":4,"animal":"deer"}"#)
                .unwrap();
        assert_eq!(legacy.kind, TraceKind::Footstep);
        assert!(legacy.item.is_none());
    }

    #[test]
    fn found_track_items_commit_before_broadcast_and_survive_reopen_once() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let path = std::env::temp_dir().join(format!("track-item-{}.db", crate::server_nanos()));
        let db = || Box::new(nec_persist::SqliteStore::open(&path).unwrap());
        let at = (10745, 9412, 0);
        let floor = ContainerId::Floor {
            x: at.0,
            y: at.1,
            z: 0,
            squares: vec![],
        };
        let setup = |store: Box<dyn nec_persist::Store>| {
            let mut game = Game::new(data.inventory(store, 41));
            game.set_world(data.world.clone());
            game.load_topology(Some(&media)).unwrap();
            game.load_animals(Some(&media), &data.game_map, Default::default())
                .unwrap();
            game.prepare_character(1, "tracker", 0, &[], &[], &[])
                .unwrap();
            game.positions.insert(1, (at.0 as f32, at.1 as f32, 0.0));
            game.set_animal_view_width(1, 9);
            game.bodies.get_mut(&1).unwrap().condition.tracking_xp = 23775.0;
            game.outbox.clear();
            game
        };
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(db());
        let mut game = setup(store);
        let mut tracks = vec![];
        for (kind, animal) in [(TraceKind::Dung, "rabbit"), (TraceKind::Twigs, "deer")] {
            tracks.push(Track {
                kind,
                animal: animal.into(),
                at,
                direction: 0,
                age: game.world_age,
                revealed: false,
                item: None,
                stock_direction: true,
            });
        }
        assert!(game.persist_animal_tracks(tracks));
        fail();
        game.reveal_animal_track(1);
        assert!(game.outbox.is_empty());
        assert!(game.inventory.items_in(&floor).unwrap().is_empty());
        assert!(game.animals.tracks.iter().all(|t| !t.revealed));
        game.animals.last_track_search.clear();
        game.reveal_animal_track(1);
        let items = game.inventory.items_in(&floor).unwrap();
        assert_eq!(items.len(), 2);
        for track in &game.animals.tracks {
            let item = items.iter().find(|i| Some(i.id()) == track.item).unwrap();
            let mut bytes = vec![];
            track.encode(&mut bytes, game.start);
            assert!(item.as_bytes().windows(bytes.len()).any(|w| w == bytes));
            let mut packet = 1_i16.to_be_bytes().to_vec();
            packet.extend(bytes);
            packet.extend(item.id().to_be_bytes());
            assert!(game
                .outbox
                .iter()
                .any(|m| m.kind == PacketType::AnimalTracks && m.payload == packet));
        }
        drop(game);
        let mut game = setup(db());
        game.reveal_animal_track(1);
        assert_eq!(game.inventory.items_in(&floor).unwrap(), items);
        assert_eq!(
            game.outbox
                .iter()
                .filter(|m| m.kind == PacketType::AnimalTracks)
                .count(),
            2
        );
        game.inventory
            .apply_item_edits(
                &[nec_game::inventory::ItemEdit {
                    container: floor.clone(),
                    remove: Some(items[0].id()),
                    insert: None,
                }],
                vec![],
            )
            .unwrap();
        game.outbox.clear();
        game.reveal_animal_track(1);
        assert_eq!(game.inventory.items_in(&floor).unwrap(), items[1..]);
        let left: Vec<_> = game
            .outbox
            .iter()
            .filter(|m| m.kind == PacketType::AnimalTracks)
            .collect();
        assert_eq!(left.len(), 1);
        assert!(left[0].payload.ends_with(&items[1].id().to_be_bytes()));
        drop(game);
        std::fs::remove_file(path).unwrap();
    }
}
