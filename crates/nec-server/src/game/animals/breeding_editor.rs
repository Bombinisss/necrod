use super::{growth_day, Animal, Fertility, Game, Place, Pregnancy, Record};
use nec_proto::table::{Command, Value};

impl Game {
    pub(super) fn animal_detail_flags(&self, view: &mut Animal<'_>, staff: bool, husbandry: u8) {
        // NetworkPlayerAI.set(AnimalPacket) checks the receiver, not the editor.
        // Keep the full save intact. It carries the elapsed counters even if
        // NetworkPlayerAI clears the active flags on the receiving client.
        let detailed = view.acceptance.is_some();
        view.show_milk_capacity = staff;
        view.show_breeding = staff || (detailed && husbandry > 2);
        if !view.female && (staff || (detailed && husbandry > 3)) {
            let until = self
                .inventory
                .store()
                .meta(&format!("m8:sire:{}", view.durable_id))
                .and_then(|b| b.try_into().ok())
                .map(f64::from_be_bytes)
                .unwrap_or_default();
            view.sire_hours = Some((until - self.world_age.floor()).clamp(0., 24.) as u8);
        }
    }

    pub(super) fn edit_breeding(
        &mut self,
        actor: i16,
        id: i16,
        mut dam: Record,
        command: &Command,
    ) {
        let Some(s) = self.animals.species.get(&dam.kind) else {
            return;
        };
        if !dam.is_female(s) || s.young.is_none() || s.juvenile {
            return;
        }
        let verb = command.verb.as_str();
        if command.args.len() != if verb == "fertilized" { 3 } else { 2 } {
            return;
        }
        let value = Value::get(&command.args, "value");
        match (verb, value) {
            ("pregnant", Some(Value::Bool(on))) if s.pregnant_period.is_some() => {
                if *on == dam.pregnancy.is_some() {
                    return;
                }
                if *on {
                    let mut state = dam
                        .inactive_pregnancy
                        .take()
                        .map(|p| *p)
                        .unwrap_or_else(|| Pregnancy::start(self.world_age, dam.born));
                    state.boundary = growth_day(self.world_age, dam.born);
                    if let Some(selected) = dam.fertility.as_ref() {
                        state.father_genome.clone_from(&selected.father_genome);
                    }
                    dam.pregnancy = Some(state);
                } else {
                    dam.inactive_pregnancy = dam.pregnancy.take().map(Box::new);
                }
            }
            ("pregnancyTime", Some(v)) => {
                let (Some(p), Some(days)) =
                    (dam.pregnancy.as_mut(), v.as_i32().filter(|n| *n >= 0))
                else {
                    return;
                };
                p.elapsed_days = days;
                p.boundary = growth_day(self.world_age, dam.born);
            }
            ("fertilized", Some(Value::Bool(on))) => {
                let Some(male) = command.integer("male").and_then(|v| i16::try_from(v).ok()) else {
                    return;
                };
                if !*on {
                    if male != -1 || dam.fertility.is_none() {
                        return;
                    }
                    dam.inactive_fertility = dam.fertility.take().map(Box::new);
                } else {
                    let mut state = dam
                        .fertility
                        .take()
                        .or_else(|| dam.inactive_fertility.take().map(|f| *f))
                        .unwrap_or(Fertility {
                            elapsed_hours: 0,
                            hour: 0,
                            father_genome: Vec::new(),
                        });
                    state.hour = self.world_age.floor() as i64;
                    if male != -1 {
                        // ISAnimalPickMateCursor.isValidCharacter and the same
                        // server-side visibility and access checks as the dam.
                        let Some(sire) = self.animals.records.get(&male) else {
                            return;
                        };
                        let Some(def) = self.animals.species.get(&sire.kind) else {
                            return;
                        };
                        let at = sire.at();
                        if male == id
                            || sire.health <= 0.
                            || sire.place != Place::Ground
                            || sire.is_female(def)
                            || def.mate.as_deref() != Some(&dam.kind)
                            || !self
                                .animals
                                .known
                                .get(&actor)
                                .is_some_and(|ids| ids.contains(&male))
                            || !self.near_site(actor, at, 24.)
                            || !self.house_interaction_allowed(actor, at.0, at.1)
                        {
                            return;
                        }
                        state.father_genome.clone_from(&sire.genome);
                        if let Some(p) = dam.pregnancy.as_mut() {
                            p.father_genome.clone_from(&sire.genome)
                        }
                    } else if s.eggs.is_none() {
                        return;
                    }
                    dam.fertility = Some(state);
                }
            }
            ("fertilizedTime", Some(v)) if s.eggs.is_some() => {
                let (Some(f), Some(hours)) =
                    (dam.fertility.as_mut(), v.as_i32().filter(|n| *n >= 0))
                else {
                    return;
                };
                f.elapsed_hours = hours;
                f.hour = self.world_age.floor() as i64;
            }
            _ => return,
        }
        if self.commit_animal(id, dam, &[], Vec::new()).is_ok() {
            self.publish_animal(id, true);
        }
    }
}
