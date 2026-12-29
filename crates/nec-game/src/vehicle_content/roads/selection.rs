use super::{Rng, Road};
#[derive(Clone, Copy, Debug, Default)]
pub struct RoadContext {
    pub day: f32,
    pub paved: bool,
    pub municipal: bool,
    pub farm: bool,
    pub vegetation: bool,
    pub town: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RoadKind {
    CarCrash,
    BurntCar,
    UtilityVehicle,
    ConstructionSite,
    PoliceBlockadeShooting,
    PoliceBlockade,
    AmbulanceCrash,
    CarCrashCorpse,
    ChangingTire,
    FlippedCrash,
    BanditRoad,
    TrailerCrash,
    CrashHorde,
    CarCrashDeer,
    DeadEnd,
    RegionalProfessionVehicle,
    RoadKill,
    RoadKillSmall,
    AnimalOnRoad,
    HerdOnRoad,
    AnimalTrailerOnRoad,
    RichJerk,
    Plonkies,
}
use RoadKind::*;
// Stock 42.22.2 registrations. Each row is weight, width, length.
// Stock uses a HashMap for the actual draw; only the ticket ratios matter.
const ROWS: [(RoadKind, u32, i32, i32); 23] = [
    (CarCrash, 250, 5, 7),
    (BurntCar, 130, 2, 5),
    (UtilityVehicle, 70, 8, 9),
    (ConstructionSite, 30, 6, 6),
    (PoliceBlockadeShooting, 10, 8, 8),
    (PoliceBlockade, 30, 8, 8),
    (AmbulanceCrash, 50, 5, 7),
    (CarCrashCorpse, 100, 6, 11),
    (ChangingTire, 30, 5, 5),
    (FlippedCrash, 40, 8, 8),
    (BanditRoad, 30, 7, 9),
    (TrailerCrash, 45, 5, 12),
    (CrashHorde, 10, 8, 8),
    (CarCrashDeer, 10, 5, 11),
    (DeadEnd, 10, 5, 5),
    (RegionalProfessionVehicle, 30, 2, 5),
    (RoadKill, 10, 5, 11),
    (RoadKillSmall, 10, 4, 11),
    (AnimalOnRoad, 10, 2, 2),
    (HerdOnRoad, 10, 4, 4),
    (AnimalTrailerOnRoad, 45, 5, 12),
    (RichJerk, 10, 5, 5),
    (Plonkies, 1, 5, 5),
];
impl RoadKind {
    pub fn length(self) -> f32 {
        ROWS.iter().find(|r| r.0 == self).unwrap().3 as f32
    }
    fn eligible(self, site: RoadContext, polyline: bool) -> bool {
        match self {
            AnimalOnRoad | HerdOnRoad | RoadKill => site.day >= 30. && site.farm,
            RoadKillSmall | CarCrashDeer => site.vegetation && !site.town,
            RegionalProfessionVehicle => site.municipal,
            ConstructionSite => site.paved,
            PoliceBlockadeShooting => !polyline && site.day <= 30.,
            PoliceBlockade => site.day <= 30.,
            BanditRoad => site.day >= 30.,
            CrashHorde => site.day >= 60.,
            _ => true,
        }
    }
}
impl Road {
    /// Named debug stories skip date and biome selection, but their
    /// spawner still requires the road to fit the chosen layout.
    pub fn fits_story(&self, kind: RoadKind) -> bool {
        ROWS.iter().any(|&(candidate, _, w, h)| candidate == kind && self.fits(w, h))
    }

    pub fn candidates(&self, ctx: RoadContext) -> impl Iterator<Item = (RoadKind, u32)> + '_ {
        ROWS.into_iter()
            .filter(move |&(kind, _, width, length)| {
                self.fits(width, length) && kind.eligible(ctx, self.segment.is_some())
            })
            .map(|(kind, weight, _, _)| (kind, weight))
    }
    pub fn choose(&self, ctx: RoadContext, rng: &mut Rng) -> Option<RoadKind> {
        let total = self.candidates(ctx).map(|p| p.1).sum();
        let mut ticket = rng.below(total);
        for (kind, weight) in self.candidates(ctx) {
            if ticket < weight {
                return Some(kind);
            }
            ticket -= weight;
        }
        None
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn road_pool_checks_date_width_and_environment_before_draw() {
        let mut road = Road {
            key: String::new(),
            bounds: [1, 1, 40, 8],
            horizontal: true,
            segment: None,
        };
        let mut site = RoadContext {
            day: 30.,
            paved: true,
            municipal: true,
            farm: true,
            vegetation: true,
            town: false,
        };
        let pool = |r: &Road, s| {
            r.candidates(s)
                .map(|p| p.0)
                .collect::<std::collections::HashSet<_>>()
        };
        let first = pool(&road, site);
        assert_eq!(first.len(), 22);
        assert!(!first.contains(&CrashHorde));
        site.day = 60.;
        let second = pool(&road, site);
        assert!(!second.contains(&PoliceBlockade) && !second.contains(&PoliceBlockadeShooting));
        assert_eq!(first.union(&second).count(), 23);
        site.town = true;
        assert!(!pool(&road, site).contains(&CarCrashDeer));
        assert!(!PoliceBlockadeShooting.eligible(RoadContext::default(), true));
        road.bounds = [0, 0, 2, 31];
        assert_eq!(
            road.candidates(RoadContext::default()).collect::<Vec<_>>(),
            vec![(BurntCar, 130)]
        );
        site.day = 29.99;
        assert!(!pool(&road, site).contains(&AnimalOnRoad));
    }
}
