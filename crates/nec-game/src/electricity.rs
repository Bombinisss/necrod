//! Shared queries for the electrical grid and placed generator coverage.

use crate::population::Sandbox;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rules {
    pub radius: u8,
    pub vertical_range: u8,
    pub allow_exterior: bool,
    pub fuel_consumption: f64,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            radius: 20,
            vertical_range: 3,
            allow_exterior: true,
            fuel_consumption: 0.1,
        }
    }
}

impl Rules {
    pub fn covers(self, source: [i32; 3], at: [i32; 3], exterior: bool) -> bool {
        if exterior && !self.allow_exterior {
            return false;
        }
        let vertical = i32::from(self.vertical_range);
        if !(source[2].saturating_sub(vertical).max(-32)
            ..=source[2].saturating_add(vertical).min(31))
            .contains(&at[2])
        {
            return false;
        }
        let dx = i64::from(at[0]) - i64::from(source[0]);
        let dy = i64::from(at[1]) - i64::from(source[1]);
        let radius = i64::from(self.radius);
        dx.abs() <= radius && dy.abs() <= radius && dx * dx + dy * dy <= radius * radius
    }
}

/// A single authoritative snapshot of active sources and their sandbox geometry.
#[derive(Debug, Clone, Default)]
pub struct Coverage {
    rules: Rules,
    sources: std::collections::BTreeSet<[i32; 3]>,
}

impl Coverage {
    pub fn new(rules: Rules, sources: impl IntoIterator<Item = [i32; 3]>) -> Self {
        Self {
            rules,
            sources: sources.into_iter().collect(),
        }
    }

    pub fn covers(&self, at: [i32; 3], exterior: bool) -> bool {
        self.sources
            .iter()
            .any(|&source| self.rules.covers(source, at, exterior))
    }
}

/// The raw grid uses effective world-age days and the stock float comparison.
pub fn grid_available(sandbox: &Sandbox, world_age: f64, no_power: bool) -> bool {
    grid_available_with_decay(sandbox, world_age, no_power, 0)
}

pub fn grid_available_with_decay(sandbox: &Sandbox, world_age: f64, no_power: bool, days_after_shutoff: i32) -> bool {
    let starting_days = f64::from(sandbox.time_since_apocalypse.saturating_sub(1)) * 30.0;
    let days = (starting_days + world_age / 24.0) as f32;
    // SandboxOptions.doesPowerGridExist(int) adds two Java ints before i2f.
    // Even the Never cutoff (MAX_VALUE) wraps for a positive alarm offset.
    let cutoff = sandbox.pump.electricity_shut.wrapping_add(days_after_shutoff);
    !no_power && days <= cutoff as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn circular_and_vertical_edges_are_inclusive_and_exterior_is_a_consumer_rule() {
        let coverage = Coverage::new(Rules::default(), [[0, 0, 0], [200, 0, 31]]);
        for at in [[20, 0, 3], [12, 16, -3], [200, 0, 31]] {
            assert!(coverage.covers(at, true), "{at:?}");
        }
        for at in [[21, 0, 0], [13, 16, 0], [0, 0, 4], [200, 0, 32]] {
            assert!(!coverage.covers(at, false), "{at:?}");
        }
        let indoors = Coverage::new(
            Rules {
                allow_exterior: false,
                ..Rules::default()
            },
            [[0, 0, 0], [20, 0, 0]],
        );
        assert!(indoors.covers([10, 0, 0], false));
        assert!(!indoors.covers([10, 0, 0], true));
    }

    #[test]
    fn alarm_offset_is_added_as_a_java_int_before_the_grid_comparison() {
        let sandbox = Sandbox::parse("ElecShutModifier = 14,\nTimeSinceApo = 1,");
        assert!(grid_available_with_decay(&sandbox, 16.0 * 24.0, false, 2));
        assert!(!grid_available_with_decay(&sandbox, 16.01 * 24.0, false, 2));
        assert!(!grid_available_with_decay(&sandbox, 15.0 * 24.0, true, 2));

        let never = sandbox.overridden_by("ElecShutModifier = 2147483647,");
        assert!(grid_available(&never, 24.0, false));
        assert!(!grid_available_with_decay(&never, 24.0, false, 1));
        let near = never.overridden_by("ElecShutModifier = 2147483646,");
        assert!(grid_available_with_decay(&near, 24.0, false, 1));
        assert!(!grid_available_with_decay(&near, 24.0, false, 2));
    }

    #[test]
    fn grid_cutoff_uses_world_age_and_square_eligibility() {
        let sandbox = Sandbox::parse("ElecShutModifier = 1,\nTimeSinceApo = 1,");
        assert!(grid_available(&sandbox, 24.0, false));
        assert!(!grid_available(&sandbox, 24.000313, false));
        assert!(!grid_available(&sandbox, 23.0, true));
        let aged = sandbox.overridden_by("TimeSinceApo = 2,");
        assert!(!grid_available(&aged, 0.0, false));
    }
}
