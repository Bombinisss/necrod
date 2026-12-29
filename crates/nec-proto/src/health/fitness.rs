use crate::writer::{put_f32, put_i32, put_i64, put_utf};
use crate::{DecodeError, Reader};

pub const EXERCISES: [&str; 7] = [
    "squats",
    "pushups",
    "situp",
    "burpees",
    "barbellcurl",
    "dumbbellpress",
    "bicepscurl",
];
pub const MUSCLE_GROUPS: [&str; 4] = ["legs", "arms", "chest", "abs"];

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ExerciseHistory {
    pub regularity: f32,
    pub last_repetition_ms: Option<i64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ExerciseSoreness {
    pub amount: f32,
    pub delay_ticks: u8,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Fitness {
    pub exercises: [ExerciseHistory; EXERCISES.len()],
    pub muscles: [ExerciseSoreness; MUSCLE_GROUPS.len()],
}

impl Fitness {
    pub(super) fn write_saved(&self, out: &mut Vec<u8>) {
        for exercise in self.exercises {
            put_f32(out, exercise.regularity);
            put_i64(out, exercise.last_repetition_ms.unwrap_or(i64::MIN));
        }
        for muscle in self.muscles {
            put_f32(out, muscle.amount);
            out.push(muscle.delay_ticks);
        }
    }

    pub(super) fn read_saved(reader: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let mut fitness = Self::default();
        for exercise in &mut fitness.exercises {
            exercise.regularity = reader.f32()?;
            let stamp = reader.i64()?;
            exercise.last_repetition_ms = (stamp != i64::MIN).then_some(stamp);
            if !exercise.regularity.is_finite() || exercise.regularity > 100.0 {
                return Err(DecodeError::BadItem("invalid exercise regularity"));
            }
        }
        for muscle in &mut fitness.muscles {
            muscle.amount = reader.f32()?;
            muscle.delay_ticks = reader.u8()?;
            if !(0.0..=150.0).contains(&muscle.amount) || muscle.delay_ticks > 72 {
                return Err(DecodeError::BadItem("invalid exercise soreness"));
            }
        }
        Ok(fitness)
    }

    /// Stock Fitness.save, following the PF_Fitness bit in SyncPlayerFields.
    pub fn player_fields(&self, player: i16) -> Vec<u8> {
        let mut out = player.to_be_bytes().to_vec();
        out.push(32);
        let pending = MUSCLE_GROUPS.into_iter().zip(self.muscles);
        let amounts = pending.clone().filter(|(_, muscle)| muscle.amount > 0.0);
        put_i32(&mut out, amounts.clone().count() as i32);
        for (group, muscle) in amounts {
            put_utf(&mut out, group);
            put_f32(&mut out, muscle.amount);
        }
        let delayed = pending.clone().filter(|(_, muscle)| muscle.delay_ticks > 0);
        put_i32(&mut out, delayed.clone().count() as i32);
        for (group, muscle) in delayed {
            put_utf(&mut out, group);
            put_i32(&mut out, i32::from(muscle.delay_ticks));
        }
        let history = EXERCISES.into_iter().zip(self.exercises);
        let regularity = history.clone().filter(|(_, exercise)| {
            exercise.regularity != 0.0 || exercise.last_repetition_ms.is_some()
        });
        put_i32(&mut out, regularity.clone().count() as i32);
        for (name, exercise) in regularity {
            put_utf(&mut out, name);
            put_f32(&mut out, exercise.regularity);
        }
        let active = pending.filter(|(_, muscle)| muscle.amount > 0.0 && muscle.delay_ticks == 0);
        put_i32(&mut out, active.clone().count() as i32);
        for (group, _) in active {
            put_utf(&mut out, group);
        }
        let timestamps = history
            .filter_map(|(name, exercise)| exercise.last_repetition_ms.map(|time| (name, time)));
        put_i32(&mut out, timestamps.clone().count() as i32);
        for (name, time) in timestamps {
            put_utf(&mut out, name);
            put_i64(&mut out, time);
        }
        out
    }
}
