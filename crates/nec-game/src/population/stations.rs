use super::{table_after, OutfitEntry, Outfits, Population, Rng};
use crate::loot::locations::Shape;

#[derive(Clone, Debug)]
pub struct Station {
    name: String,
    level: i32,
    shape: Shape,
}

pub(super) fn extend(stations: &mut Vec<Station>, source: &str) {
    for line in source
        .lines()
        .filter(|s| s.contains("ZombiesType") && (s.contains("Police") || s.contains("FireDept")))
    {
        let Some(t) = table_after(line.trim(), "") else {
            continue;
        };
        if t.string("type") != Some("ZombiesType") {
            continue;
        }
        let Some(name @ ("Police" | "PoliceState" | "FireDept")) = t.string("name") else {
            continue;
        };
        if let Some(shape) = Shape::parse(&t) {
            stations.push(Station {
                name: name.to_owned(),
                level: t.number("z").unwrap_or(0.) as i32,
                shape,
            });
        }
    }
}

impl Population {
    pub(super) fn station_at(&self, x: i32, y: i32, z: i32) -> Option<&str> {
        self.stations
            .iter()
            .rev()
            .find(|s| s.level == z && s.shape.contains(x, y))
            .map(|s| s.name.as_str())
    }
}

impl Outfits {
    // ZombiesZoneDefinition.pickDefinition filters by gender and room before
    // drawing. Any weight left below 100 falls through to the default pool.
    pub(super) fn station_pick(
        &self,
        name: &str,
        room: Option<&str>,
        female: bool,
        rng: &mut Rng,
    ) -> Option<&OutfitEntry> {
        let entries = self.station_entries.get(name)?.iter().filter(|e| {
            !e.mandatory
                && e.room
                    .as_ref()
                    .is_none_or(|rooms| room.is_some_and(|r| rooms.contains(r)))
                && e.gender
                    .as_deref()
                    .is_none_or(|g| g.eq_ignore_ascii_case(if female { "female" } else { "male" }))
        });
        let total: f64 = entries.clone().map(|e| e.chance.unwrap_or_default()).sum();
        let mut roll = f64::from(rng.below(1 << 24)) / f64::from(1 << 24) * total.max(100.);
        for entry in entries {
            roll -= entry.chance.unwrap_or_default();
            if roll < 0. {
                return Some(entry);
            }
        }
        None
    }
}

#[test]
fn station_map_and_frequencies() {
    let media = crate::find_media_dir().unwrap();
    let mut pop = Population::load(&media);
    pop.load_spawn_origins(&media, "Muldraugh, KY");
    assert_eq!(pop.stations.len(), 79);
    assert_eq!(pop.station_at(8122, 11726, 0), Some("FireDept"));
    assert_eq!(pop.station_at(8122, 11726, 1), None);
    assert_eq!(pop.station_at(8122, 11727, 1), Some("FireDept"));
    assert_eq!(pop.station_at(8164, 11726, 0), None);
    assert_eq!(pop.station_at(10635, 10439, 0), Some("Police"));
    assert_eq!(pop.station_at(10666, 10439, 0), None);
    for (xy, name, expected) in [
        ((8044, 11715), "Police", 4000),
        ((8128, 11729), "Fireman", 8000),
    ] {
        let mut rng = Rng::new(3221);
        let mut hits = 0;
        for id in 0..10000 {
            let packet = pop.zombie_at(&pop.sandbox, id, xy, None, &mut rng);
            let (_, index, _) = crate::outfit_table::unpack(packet.outfit_id);
            hits += i32::from(pop.table.name_at(index as usize) == Some(name));
        }
        println!("{name}: {hits}/10000");
        assert!((hits - expected).abs() < 200);
    }
}
