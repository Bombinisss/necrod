use super::*;
use nec_game::{loot::Rng, vehicle_content::Fixer};

pub(super) struct Attempt {
    pub method: Fixer,
    pub index: usize,
    pub modifier: f32,
    pub part: String,
}

impl Attempt {
    // FixingManager.getChanceOfFail and getCondRepaired both use the
    // number of prior successful repairs, not the number of attempts.
    fn chances(&self, prior: i16, mut level: impl FnMut(&str) -> u8) -> (i32, f64) {
        let attempts = 1 + i32::from(prior.max(0));
        let mut failure = 3 + 2 * attempts;
        let mut restore = match self.index {
            0 => 50.,
            1 => 20.,
            _ => 10.,
        } / f64::from(attempts);
        for (skill, required) in &self.method.skills {
            let diff = i32::from(level(skill)) - i32::from(*required);
            if diff < 0 {
                failure -= 30 * diff;
                restore += f64::from(15 * diff);
            } else {
                failure -= 5 * diff;
                restore += f64::from((5 * diff).min(25));
            }
        }
        (
            failure.clamp(0, 100),
            (restore * f64::from(self.modifier)).clamp(0., 100.),
        )
    }
}
impl Game {
    pub(super) fn resolve_fix(
        &self,
        actor: i16,
        result: &mut VehicleActionResult,
        rng: &mut Rng,
    ) -> Result<bool, &'static str> {
        let Some(attempt) = result.fix.take() else {
            return Ok(false);
        };
        let part = result
            .saved
            .parts
            .get_mut(&attempt.part)
            .ok_or("missing repair part")?;
        let mut item = installed_item(part).ok_or("missing repair item")?;
        let mut body = self
            .bodies
            .get(&actor)
            .ok_or("missing repair profile")?
            .clone();
        let prior = item.repairs().ok_or("missing repair counter")?.max(0);
        let (failure, _) = attempt.chances(prior, |name| body.condition.skill_level(name));
        let failed = rng.below(100) < failure as u32;
        if failed {
            part.condition = (part.condition - 1).max(0);
        } else {
            for (name, _) in &attempt.method.skills {
                self.award_xp(actor, &mut body.condition, name, (3 + rng.below(3)) as f32);
            }
            // Stock awards XP before computing the restoration percentage.
            let (_, percent) = attempt.chances(prior, |name| body.condition.skill_level(name));
            let amount = (f64::from(100 - part.condition) * percent / 100.).round() as i32;
            part.condition = (part.condition + amount.max(1)).min(100);
            item = item
                .with_repairs(prior.saturating_add(1))
                .ok_or("invalid repair counter")?;
            result.writes.push(
                self.profile_write(actor, &body)
                    .ok_or("missing repair profile")?,
            );
            result.body = Some(body);
        }
        item.set_condition(part.condition as u8)
            .ok_or("cannot encode repaired part")?;
        part.item = Some(item.into_bytes());
        Ok(failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stock_hood_methods_use_both_skills_and_success_history() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let content = VehicleContent::load(&media, "");
        let rules = &content.repairs["Base.EngineDoor1"];
        let method = |i: usize, j: usize| Attempt {
            method: rules[i].fixers[j].clone(),
            index: j,
            modifier: rules[i].modifier,
            part: "EngineDoor".into(),
        };
        let level = |name: &str| u8::from(name == "Mechanics");
        assert_eq!(method(1, 0).chances(0, level), (35, 17.5));
        assert_eq!(method(1, 0).chances(1, level), (37, 5.));
        let (risk, restore) = method(0, 0).chances(0, level);
        assert_eq!(risk, 65);
        assert!((restore - 24.).abs() < 0.001);
        assert_eq!(method(0, 1).chances(0, level), (65, 0.));
        assert_eq!(method(0, 0).chances(0, |_| 10), (0, 100.));
        assert_eq!(method(1, 0).chances(100, |_| 0), (100, 0.));
    }
}
