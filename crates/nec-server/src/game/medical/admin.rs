//! ISHealthPanel and server/ClientCommands.lua applyHealthCheat.
use super::{
    expose_wound, generated_bleeding_time, has_trait, mark_deep_wound, remove_bullet,
    remove_stitch, uniform, BodyPart, Game, PacketType, Part, Rng, Target,
};
use crate::game::health::armor::Armor;
use nec_game::body_damage::BodyHealth;
use nec_proto::table::Command;

// Stock requests the entire mask, although BodyPart.syncWrite defines only 41 fields.
const FULL_PART: u64 = 0xFFF_FFFF_FFFF;

impl Game {
    pub(in crate::game) fn on_health_cheat(&mut self, actor: i16, command: &Command) -> Option<()> {
        // The checkbox exposes the client menu. Both server verbs authorize the
        // capability independently. The current-player verb is strictly self-only.
        let id = i16::try_from(command.integer("id")?).ok()?;
        let index = i8::try_from(command.integer("bodyPartIndex")?).ok()?;
        let location = Part::from_index(index)?;
        let action = command.text("action")?;
        if !self.has_capability(actor, "UseHealthCheat")
            || (command.verb == "onHealthCheatCurrentPlayer" && actor != id)
            || !self.positions.contains_key(&id)
            || self.dead.contains(&id)
            || self.pending_player_deaths.contains_key(&id)
            || self.pending_player_deaths.contains_key(&actor)
        {
            return None;
        }
        let mut next = self.bodies.get(&id)?.clone();
        if next.overall() <= 0.0 {
            return None;
        }
        let mut rng = self.bite_rng.clone();
        if matches!(
            action,
            "dirt" | "blood" | "removedirt" | "removeblood" | "hole" | "holeback" | "patch"
        ) {
            let mut armor = Armor::read(self, id)?;
            let catalog = self.inventory.catalog();
            match action {
                "dirt" | "blood" => {
                    let dirt = action == "dirt";
                    let splats = if dirt { 5 + rng.below(5) } else { 20 };
                    armor.landing_stain(
                        catalog,
                        location,
                        self.sandbox.clothing_degradation,
                        splats,
                        &mut rng,
                        dirt,
                    );
                }
                "removedirt" | "removeblood" => {
                    armor.skin = nec_proto::lifecycle::clear_human_visual_stain(
                        &armor.skin,
                        index as usize,
                        action == "removedirt",
                    )?;
                }
                "patch" => armor.basic_patch(catalog, location)?,
                "hole" => armor.add_hole(catalog, location, &mut rng),
                "holeback" => armor.hole_at(catalog, None, &mut rng),
                _ => return None,
            }
            let hands = self.hands.get(&id).copied().unwrap_or((-1, -1));
            let record = self.profile_write_with_visual(id, &next, hands, Some(&armor.skin))?;
            armor.commit(self, id, vec![record]).ok()?;
            self.bite_rng = rng;
            armor.publish_visuals(self, id, !matches!(action, "hole" | "holeback" | "patch"));
            let update = next.condition.body.part_sync(id, index as u8, FULL_PART);
            self.push(Target::Player(id), PacketType::BodyPartSync, update);
            return Some(());
        }
        edit_part(
            &mut next,
            location,
            action,
            self.sandbox.injury_severity,
            self.sandbox.transmission,
            self.sandbox.mortality,
            &mut rng,
        )?;
        let record = self.profile_write(id, &next)?;
        self.inventory.store_mut().commit(&[record]).ok()?;
        let update = next.condition.body.part_sync(id, index as u8, FULL_PART);
        self.bodies.insert(id, next);
        self.bite_rng = rng;
        self.push(Target::Player(id), PacketType::BodyPartSync, update);
        // Includes the other sixteen parts on whole-body restore. The doctor's
        // separate 24 subscription continues to use the normal view filter.
        self.sync_injury(id);
        Some(())
    }
}

fn restore(part: &mut BodyPart) {
    // RestoreToFullHealth does not reset wetness or reopen XP awards.
    *part = BodyPart {
        wetness: part.wetness,
        bandage_xp: part.bandage_xp,
        splint_xp: part.splint_xp,
        stitch_xp: part.stitch_xp,
        bandage_type: std::mem::take(&mut part.bandage_type),
        ..Default::default()
    };
}

fn set_bleeding(part: &mut BodyPart, time: f32) {
    part.bleeding_time = time;
    if !part.bandaged {
        part.bleeding = time > 0.0;
    }
}

fn edit_part(
    body: &mut BodyHealth,
    location: Part,
    action: &str,
    severity: u8,
    transmission: u8,
    mortality: u8,
    rng: &mut Rng,
) -> Option<()> {
    if action == "healthFullBody" {
        body.condition.body.parts.iter_mut().for_each(restore);
        return Some(());
    }
    let healer = if has_trait(&body.condition, "fasthealer") {
        0
    } else if has_trait(&body.condition, "slowhealer") {
        2
    } else {
        1
    };
    let scale = match severity {
        1 => 0.5,
        3 => 1.5,
        _ => 1.0,
    };
    let p = body.part_mut(location);
    let generate = |p: &mut BodyPart, rng: &mut Rng| {
        let duration = generated_bleeding_time(p, location, scale, rng);
        set_bleeding(p, duration);
    };
    match action {
        "healthFull" => restore(p),
        "bleeding" => set_bleeding(p, if p.bleeding_time > 0.0 { 0.0 } else { 10.0 }),
        "burned" => p.burn_time = if p.burn_time > 0.0 { 0.0 } else { 50.0 },
        "burnWash" => {
            if p.burn_time > 0.0 {
                if p.need_burn_wash {
                    p.last_burn_wash = p.burn_time;
                }
                p.need_burn_wash = !p.need_burn_wash;
            }
        }
        "fracture" => p.fracture_time = if p.fracture_time > 0.0 { 0.0 } else { 21.0 },
        "fatique" => p.stiffness = if p.stiffness > 0.0 { 0.0 } else { 100.0 },
        "infected" => {
            p.infected_wound = !p.infected_wound;
            p.wound_infection = if p.infected_wound { 10.0 } else { -1.0 };
        }
        "bullet" if p.bullet => {
            let previous = (p.deep_wound_time, p.deep_wounded, p.bleeding_time);
            remove_bullet(p, location, [12.0, 17.0, 22.0][healer], 0, scale, rng);
            p.deep_wound_time = previous.0;
            p.deep_wounded = previous.1;
            set_bleeding(p, previous.2);
        }
        "bullet" => {
            p.bullet = true;
            generate(p, rng);
        }
        "deepWound" if p.deep_wound_time > 0.0 => {
            p.deep_wound_time = 0.0;
            p.deep_wounded = false;
            set_bleeding(p, 0.0);
        }
        "deepWound" | "glass" => {
            let (min, max) = [(11., 15.), (15., 20.), (20., 32.)][healer];
            p.deep_wound_time = uniform(rng, min, max) * scale;
            p.glass |= action == "glass";
            mark_deep_wound(p);
            generate(p, rng);
        }
        "scratched" if p.scratch_time > 0.0 => {
            p.scratched = false;
            p.scratch_time = 0.0;
            p.bleeding = false;
        }
        "cut" if p.cut => {
            p.cut = false;
            p.cut_time = 0.0;
            p.bleeding = false;
        }
        "cut" | "scratched" => {
            if p.stitched {
                remove_stitch(p, rng);
            }
            expose_wound(p);
            if action == "cut" {
                p.cut = true;
                let (min, max) = [(5., 10.), (10., 20.), (20., 30.)][healer];
                p.cut_time = uniform(rng, min, max) * scale;
                generate(p, rng);
            } else {
                p.scratched = true;
                let (min, max) = [(4., 10.), (7., 15.), (15., 25.)][healer];
                p.scratch_time = uniform(rng, min, max) * scale;
                p.infected |= rng.below(100) < 7;
                if matches!(transmission, 2 | 4) {
                    p.infected = false;
                    p.fake_infected = false;
                } else if p.infected && mortality == 7 {
                    p.infected = false;
                    p.fake_infected = true;
                }
            }
        }
        "bite" => {
            p.bitten = !p.bitten;
            if p.bitten {
                p.bleeding_stemmed = false;
                p.cauterized = false;
                p.bandaged = false;
                p.infected_wound = true;
                let (min, max) = [(30., 50.), (50., 80.), (80., 150.)][healer];
                p.bite_time = uniform(rng, min, max);
                if transmission != 4 {
                    p.infected = mortality != 7;
                    p.fake_infected = mortality == 7;
                }
            } else {
                p.infected = false;
                p.fake_infected = false;
            }
            generate(p, rng);
        }
        _ => return None,
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_toggles_preserve_existing_wounds_and_heal_scope() {
        let mut b = BodyHealth::default();
        let mut rng = Rng::new(54);
        b.part_mut(Part::HandR).health = 77.;
        let mut apply = |action| {
            edit_part(&mut b, Part::HandL, action, 2, 4, 5, &mut rng).unwrap();
            b.part_mut(Part::HandL).clone()
        };
        assert!(!apply("burnWash").need_burn_wash);
        assert_eq!(apply("burned").burn_time, 50.);
        assert!(apply("burnWash").need_burn_wash);
        assert_eq!(apply("burnWash").last_burn_wash, 50.);
        assert_eq!(apply("infected").wound_infection, 10.);
        assert_eq!(apply("infected").wound_infection, -1.);
        assert_eq!(apply("fracture").fracture_time, 21.);
        assert_eq!(apply("fracture").fracture_time, 0.);
        assert_eq!(apply("fatique").stiffness, 100.);
        assert_eq!(apply("bleeding").bleeding_time, 10.);
        assert!(!apply("bleeding").bleeding);
        assert!(apply("deepWound").deep_wounded);
        assert!(!apply("deepWound").deep_wounded);
        let old = apply("glass");
        assert!(old.glass && old.deep_wounded);
        let bullet = apply("bullet");
        assert!(bullet.bullet);
        let cleared = apply("bullet");
        assert!(!cleared.bullet && cleared.glass);
        assert_eq!(cleared.deep_wound_time, old.deep_wound_time);
        assert_eq!(cleared.bleeding_time, bullet.bleeding_time);
        assert_eq!(apply("healthFull"), BodyPart::default());
        assert!((7.0..15.0).contains(&apply("scratched").scratch_time));
        assert!(!apply("scratched").scratched);
        assert!((10.0..20.0).contains(&apply("cut").cut_time));
        assert!(!apply("cut").cut);
        assert!(!apply("bite").infected);
        assert!(!apply("bite").bitten);
        apply("healthFull");
        assert_eq!(b.part(Part::HandR), 77.);
        edit_part(&mut b, Part::HandL, "healthFullBody", 2, 1, 5, &mut rng).unwrap();
        assert_eq!(b, BodyHealth::default());
    }

    #[test]
    fn bite_uses_world_rules_and_healing_keeps_spent_awards() {
        for (transmission, mortality, real, fake) in [
            (1, 5, true, false),
            (2, 7, false, true),
            (4, 5, false, false),
        ] {
            let mut b = BodyHealth::default();
            let mut rng = Rng::new(23);
            b.part_mut(Part::Neck).stitch_xp = false;
            edit_part(
                &mut b,
                Part::Neck,
                "bite",
                2,
                transmission,
                mortality,
                &mut rng,
            )
            .unwrap();
            let p = b.part_mut(Part::Neck);
            assert!(p.bitten && p.infected_wound && p.bleeding);
            assert_eq!((p.infected, p.fake_infected), (real, fake));
            restore(p);
            assert!(!p.stitch_xp && !p.bitten && !p.infected);
        }
    }
}
