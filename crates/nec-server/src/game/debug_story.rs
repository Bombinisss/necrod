//! 42.23 DebugStoryPacket uses the registered display name, independent of
//! normal scene weights and the map's once-only selection markers.
use super::{zone_stories::Kind, Game};
use nec_game::vehicle_content::RoadKind;
use nec_proto::Reader;
use std::io;

const ZONE: [(&str, Kind); 41] = [
    ("Attached Animal", Kind::AttachedAnimal),
    ("BBQ Party", Kind::BBQParty),
    ("Baseball", Kind::Baseball),
    ("Beach Party", Kind::BeachParty),
    ("Burnt Wreck", Kind::BurntWreck),
    ("Burying Camp", Kind::BuryingCamp),
    ("Campsite", Kind::Campsite),
    ("Charcoal Burner", Kind::CharcoalBurner),
    ("Dean", Kind::Dean),
    ("Duke", Kind::Duke),
    ("Escaped Animal", Kind::EscapedAnimal),
    ("Escaped Herd", Kind::EscapedHerd),
    ("Fishing Trip", Kind::FishingTrip),
    ("Basic Forest Camp", Kind::ForestCamp),
    ("Forest Camp Eaten", Kind::ForestCampEaten),
    ("Frank Hemingway", Kind::FrankHemingway),
    ("Hermit Campsite", Kind::HermitCamp),
    ("Hillbilly Hoedown", Kind::HillbillyHoedown),
    ("Hog Wild", Kind::HogWild),
    ("Hunter Forest Camp", Kind::HunterCamp),
    ("JackieJaye", Kind::JackieJaye),
    ("Kirsty Cormick", Kind::KirstyKormick),
    ("Murder Scene", Kind::MurderScene),
    ("Music Festival", Kind::MusicFest),
    ("Music Festival Stage", Kind::MusicFestStage),
    ("Nasty Mattress", Kind::NastyMattress),
    ("Occult Activity", Kind::OccultActivity),
    ("Old Firepit", Kind::OldFirepit),
    ("OldShelter", Kind::OldShelter),
    ("Orphaned Fawn", Kind::OrphanedFawn),
    ("Ranger Smith", Kind::RangerSmith),
    ("Rocker Kids Partying", Kind::RockerParty),
    ("Sad Campsite", Kind::SadCamp),
    ("Sexy Time", Kind::SexyTime),
    ("SirTwiggy", Kind::SirTwiggy),
    ("Survivalist Campsite", Kind::SurvivalistCamp),
    ("Tragic Picnic", Kind::TragicPicnic),
    ("Trappers Forest Camp", Kind::TrapperCamp),
    ("Van Camp", Kind::VanCamp),
    ("Waste Dump", Kind::WasteDump),
    ("Water Pump", Kind::WaterPump),
];
const VEHICLE: [(&str, RoadKind); 23] = [
    ("Utility Vehicle", RoadKind::UtilityVehicle),
    ("Construction Site", RoadKind::ConstructionSite),
    ("Burnt Car", RoadKind::BurntCar),
    ("Police Blockade Shooting", RoadKind::PoliceBlockadeShooting),
    ("Police Blockade", RoadKind::PoliceBlockade),
    ("Basic Car Crash", RoadKind::CarCrash),
    ("Ambulance Crash", RoadKind::AmbulanceCrash),
    ("Basic Car Crash Corpse", RoadKind::CarCrashCorpse),
    ("Changing Tire", RoadKind::ChangingTire),
    ("Flipped Crash", RoadKind::FlippedCrash),
    ("Bandits on Road", RoadKind::BanditRoad),
    ("Trailer Crash", RoadKind::TrailerCrash),
    ("Crash Horde", RoadKind::CrashHorde),
    ("Car Crash Deer", RoadKind::CarCrashDeer),
    ("Dead End", RoadKind::DeadEnd),
    ("Regional Profession Vehicle - Will not always spawn a vehicle due to unique vehicle control", RoadKind::RegionalProfessionVehicle),
    ("Roadkill - Large Farm Animal Struck By Vehicle", RoadKind::RoadKill),
    ("Roadkill - Small Animal Run Over By Vehicle", RoadKind::RoadKillSmall),
    ("Animal On Road", RoadKind::AnimalOnRoad),
    ("Herd On Road", RoadKind::HerdOnRoad),
    ("Livestock Trailer On Road", RoadKind::AnimalTrailerOnRoad),
    ("Rich Jerk", RoadKind::RichJerk),
    ("Plonkies", RoadKind::Plonkies),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Story {
    Road(RoadKind),
    Zone(Kind),
}

fn parse(payload: &[u8]) -> Option<((i32, i32, i32), Story)> {
    let mut r = Reader::new(payload);
    let pos = [r.f32().ok()?, r.f32().ok()?, r.f32().ok()?];
    if !pos.iter().all(|v| v.is_finite()) {
        return None;
    }
    let [x, y, z] = pos.map(|v| v.floor() as i32);
    let ty = r.i32().ok()?;
    let name = r.utf().ok()?;
    r.finish().ok()?;
    let story = match ty {
        0 => Story::Road(
            VEHICLE
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(&name))?
                .1,
        ),
        1 => Story::Zone(ZONE.iter().find(|(n, _)| n.eq_ignore_ascii_case(&name))?.1),
        _ => return None,
    };
    Some(((x, y, z), story))
}

impl Game {
    pub(crate) fn on_debug_story(&mut self, actor: i16, payload: &[u8]) -> io::Result<()> {
        if !self.has_capability(actor, "CreateStory") {
            return Ok(());
        }
        let Some((at @ (x, y, z), story)) = parse(payload) else {
            return Ok(());
        };
        // Street Nav zones are ground-only. DebugStoryPacket instead
        // creates a temporary zone at the selected floor for zone stories.
        if (z != 0 && matches!(story, Story::Road(_)))
            || i8::try_from(z).is_err()
            || !self.server_cell_loaded(x, y)
            || self.site(at).is_none()
        {
            return Ok(());
        }
        let category = match story {
            Story::Road(_) => "road",
            Story::Zone(_) => "zone",
        };
        // Preserve existing ground-floor markers and their random seeds.
        let level = if z == 0 { String::new() } else { format!(":{z}") };
        let mut serial = 0u64;
        let key = loop {
            let key = format!("story:{category}:debug:{x}:{y}{level}:{serial}");
            if !self.resume_outdoor(&key).map_err(io::Error::other)? {
                break key;
            }
            serial += 1;
        };
        let seed = key.bytes().fold(self.zombie_seed, |acc, b| {
            acc.wrapping_mul(31).wrapping_add(b.into())
        });
        let rng = nec_game::loot::Rng::new(seed);
        match story {
            Story::Road(kind) => self.debug_road(x, y, kind, &key, rng),
            Story::Zone(kind) => self.debug_zone(at, kind, key, rng),
        }
    }
}

#[test]
fn debug_story_wire_names_are_scoped_and_case_insensitive() {
    let mut b = b"\x46\x1e\x30\x00\x46\x14\xd8\x00\0\0\0\0\0\0\0\0\0\x09bUrNt CaR".to_vec();
    assert_eq!(
        parse(&b),
        Some(((10124, 9526, 0), Story::Road(RoadKind::BurntCar)))
    );
    for n in 0..b.len() {
        assert!(parse(&b[..n]).is_none());
    }
    for ty in [1, 2, 255] {
        b[15] = ty;
        assert!(parse(&b).is_none());
    }
    b[15] = 0;
    b.extend([0]);
    assert!(parse(&b).is_none());
    b.pop();
    b[..4].copy_from_slice(&f32::NAN.to_be_bytes());
    assert!(parse(&b).is_none());
}
