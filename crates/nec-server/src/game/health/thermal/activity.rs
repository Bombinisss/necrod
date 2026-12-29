use super::Game;
use nec_game::scripts::WeaponScript;
use nec_game::{condition, thermal};
use nec_proto::health::{INTOXICATION, UNHAPPINESS};

impl Game {
    pub(in crate::game) fn sample_attack_heat(&mut self, actor: i16) {
        let (main, off) = self.hands.get(&actor).copied().unwrap_or((-1, -1));
        let held = (main > 0)
            .then(|| {
                let item = self
                    .inventory
                    .player_inventory(actor)?
                    .items
                    .into_iter()
                    .find(|item| item.id() == main)?;
                let info = self.inventory.catalog().info(item.registry_id())?;
                (info.script.kind == "weapon").then_some((
                    &info.script.weapon,
                    info.full_type.rsplit('.').next().unwrap_or_default(),
                ))
            })
            .flatten();
        let target = held.map_or(3.9, |(weapon, name)| weapon_met(weapon, name, main == off));
        if let Some(state) = self
            .bodies
            .get_mut(&actor)
            .and_then(|body| body.condition.body.thermal.as_mut())
        {
            state.metabolic_target = state.metabolic_target.max(target);
        }
    }

    pub(in crate::game) fn thermal_timed_scale(
        &self,
        actor: i16,
        kind: &str,
        duration: i64,
    ) -> f64 {
        if duration <= nec_proto::timed_action::DURATION_UNIT_MS {
            return 1.0;
        }
        self.timed_action_modifier(actor, kind)
    }

    pub(in crate::game) fn timed_action_modifier(&self, actor: i16, kind: &str) -> f64 {
        let Some(body) = self.bodies.get(&actor) else {
            return 1.0;
        };
        let condition = &body.condition;
        let moodle = |value: f32, edges: [f32; 4]| {
            edges.iter().take_while(|&&edge| value > edge).count() as f64
        };
        let unhappy = moodle(condition.stats[UNHAPPINESS], [20.0, 45.0, 60.0, 80.0]);
        let drunk = moodle(condition.stats[INTOXICATION], [10.0, 30.0, 50.0, 70.0]);
        let ignore_wounds = matches!(
            kind,
            "ISDrinkFluidAction"
                | "ISEatFoodAction"
                | "ISEquipWeaponAction"
                | "ISOpenCloseDoor"
                | "ISOpenCloseWindow"
                | "ISOpenCloseVehicleWindow"
                | "ISOpenVehicleDoor"
                | "ISRadioAction"
                | "ISReadABook"
                | "ISResearchRecipe"
                | "ISToggleHutchDoor"
                | "ISUnequipAction"
        );
        let pain = if ignore_wounds {
            0.0
        } else {
            condition.body.parts[..4]
                .iter()
                .map(|part| condition::wound_pain(part, self.sandbox.injury_severity))
                .map(f64::from)
                .sum::<f64>()
        };
        (1.0 + unhappy / 4.0)
            * (1.0 + drunk / 4.0)
            * (1.0 + pain / 300.0)
            * f64::from(thermal::action_time_modifier(
                condition.body.thermal.as_ref(),
            ))
    }
}

fn weapon_met(weapon: &WeaponScript, name: &str, both_hands: bool) -> f32 {
    let swing = weapon.swing_animation.as_deref().unwrap_or_default();
    if swing.eq_ignore_ascii_case("Stab") {
        return 3.2; // LightWork
    }
    if swing.eq_ignore_ascii_case("Heavy") {
        return 9.5; // Running15kmh
    }
    if swing.eq_ignore_ascii_case("Throw") {
        return 3.9; // MediumWork
    }
    let two_handed = both_hands && weapon.two_handed;
    if weapon.ranged {
        return if two_handed { 3.2 } else { 2.5 };
    }
    if two_handed && !swing.eq_ignore_ascii_case("Spear") {
        return if name == "Chainsaw" { 9.5 } else { 6.0 };
    }
    3.9
}
