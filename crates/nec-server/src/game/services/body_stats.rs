//! Debug > General > Stats and Body. The Fitness slider uses /addxp instead.
use super::{Game, Reader};
use nec_game::condition::{WeightProgress, REFERENCE_UPDATE_MULTIPLIER};
use nec_proto::health::{
    BOREDOM, DISCOMFORT, FITNESS, FOOD_SICKNESS, INTOXICATION, NICOTINE_WITHDRAWAL,
    NICOTINE_WITHDRAWAL_MAX, PAIN, PANIC, POISON, TEMPERATURE, UNHAPPINESS, WETNESS, ZOMBIE_FEVER,
    ZOMBIE_INFECTION,
};

fn value(r: &mut Reader<'_>, min: f32, max: f32) -> Option<f32> {
    let v = r.f32().ok()?;
    v.is_finite().then(|| v.clamp(min, max))
}

impl Game {
    pub(super) fn edit_body_stats(&mut self, sender: i16, bytes: &[u8]) -> Option<()> {
        let mut r = Reader::new(bytes);
        let id = r.i16().ok()?;
        if self.dead.contains(&id)
            || !self.services.online.get(&id)?.joined
            || self.effective_role(id).position > self.effective_role(sender).position
        {
            return None;
        }
        let current = self.bodies.get(&id)?;
        let mut body = current.clone();
        let mask = r.i32().ok()?;
        if mask == -1 {
            // Nutrition.save writes all five fields together. The native slider
            // calls setWeight before sending, so even a click at 30 sends 35.
            let n = &mut body.condition.nutrition;
            n[0] = value(&mut r, -2200.0, 3700.0)?;
            for v in &mut n[1..4] {
                *v = value(&mut r, -500.0, 1000.0)?;
            }
            let weight = r.f32().ok()?;
            if !(35.0..=130.0).contains(&weight) && weight != n[4] {
                return None;
            }
            n[4] = weight;
        } else {
            // CharacterStat.ORDERED_STATS, in ascending bit order.
            let stats = &mut body.condition.stats;
            if mask <= 0 || mask >> stats.len() != 0 {
                return None;
            }
            for (i, v) in stats.iter_mut().enumerate() {
                if mask & (1 << i) == 0 {
                    continue;
                }
                let (min, max) = match i {
                    BOREDOM | DISCOMFORT | FOOD_SICKNESS | INTOXICATION | PAIN | PANIC | POISON
                    | UNHAPPINESS | WETNESS | ZOMBIE_FEVER | ZOMBIE_INFECTION => (0.0, 100.0),
                    FITNESS => (-1.0, 1.0),
                    TEMPERATURE => (20.0, 40.0),
                    NICOTINE_WITHDRAWAL => (0.0, NICOTINE_WITHDRAWAL_MAX),
                    _ => (0.0, 1.0),
                };
                *v = value(&mut r, min, max)?;
            }
        }
        r.finish().ok()?;
        // Creating the native panel fires callbacks for every slider.
        if current.condition.stats == body.condition.stats
            && current.condition.nutrition == body.condition.nutrition
        {
            return Some(());
        }
        let old_weight = current.condition.nutrition[4];
        let weight = body.condition.nutrition[4];
        let write = self.profile_write(id, &body)?;
        self.inventory.store_mut().commit(&[write]).ok()?;
        if weight != old_weight {
            // Keep the high-precision accumulator and its update cadence in sync.
            self.weight_progress
                .entry(id)
                .or_insert_with(|| WeightProgress::new(old_weight))
                .set_weight(&mut body, f64::from(weight), REFERENCE_UPDATE_MULTIPLIER);
        }
        self.bodies.insert(id, body);
        self.sync_carry_change(id);
        // As on stock, periodic private PlayerStats carries the authoritative
        // values. Echoing each slider callback would undo later local edits.
        Some(())
    }
}
