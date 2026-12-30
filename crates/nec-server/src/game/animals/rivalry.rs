use super::{maturity, pens, Game, PacketType, Place, Record, Species};

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Rivalry {
    pub start: u8,
    pub end: u8,
    pub disabled: bool,
    pub timer: f32,
}

impl Rivalry {
    pub(super) fn active(self, month: u8, seasons: bool) -> bool {
        !self.disabled
            && (!seasons
                || self.start == 0
                || if self.start < self.end {
                    month >= self.start && month < self.end
                } else {
                    month >= self.start || month < self.end
                })
    }
}
impl Game {
    fn available_rival(&self, id: i16, s: &Species, now: u64) -> bool {
        let a = &self.animals.records[&id];
        !s.female
            && !s.juvenile
            && !a.is_wild(s)
            && a.health > 0.
            && a.tied.is_none()
            && matches!(a.place, Place::Ground)
            && !self.animals.leads.contains_key(&id)
            && !self.animals.flights.contains_key(&id)
            && !self.animals.pursuing.contains_key(&id)
            && !self.animals.nursing.contains_key(&id)
            && !self
                .animals
                .rival_wait
                .get(&id)
                .is_some_and(|&until| now < until)
            && !self
                .animals
                .idle
                .get(&id)
                .is_some_and(|v| v.eating_at.is_some() || v.grazing.is_some())
            && s.min_age_for_baby
                .and_then(|days| maturity::adjusted_days(days, maturity::age_value(a)))
                .is_some_and(|min| a.age_days(self.world_age) >= min)
    }
    fn rival_loss(&self, source: &Record, target: &Record, s: &Species) -> f32 {
        let strength = self
            .animals
            .needs
            .get(&source.id)
            .and_then(|n| n.strength)
            .unwrap_or(1.);
        let base = s.health_loss_multiplier;
        let loss = self
            .animals
            .live_resistance
            .get(&target.id)
            .copied()
            .flatten()
            .map_or(base, |r| {
                base * (1.5 - r) / 0.04 * self.animal_speed().health()
            });
        s.attack_damage * strength * loss
    }
    pub(super) fn check_rival(&mut self, id: i16, now: u64) -> bool {
        let previous = self.animals.rival_approach.remove(&id);
        if self
            .animals
            .rival_approach
            .values()
            .any(|&(target, _)| target == id)
        {
            return true;
        }
        if self.animals.pens.is_empty() {
            return false;
        }
        let a = &self.animals.records[&id];
        let s = &self.animals.species[&a.kind];
        if !s.rivalry.active(
            (self.clock().month + 1) as u8,
            self.animals.rules.tick_seasons,
        ) || !self.available_rival(id, s, now)
        {
            return false;
        }
        let Some(other) = self
            .animals
            .records
            .iter()
            .filter_map(|(&k, b)| {
                (k != id
                    && !self.animals.rival_approach.contains_key(&k)
                    && !self
                        .animals
                        .rival_approach
                        .values()
                        .any(|&(peer, _)| peer == k)
                    && b.kind == a.kind
                    && self.available_rival(k, s, now)
                    && pens::connected(&self.animals.pens, a.at(), b.at()))
                .then_some(k)
            })
            .min()
        else {
            return false;
        };
        let b = &self.animals.records[&other];
        let at = a.at();
        let to = b.at();
        if (a.position[0] - b.position[0]).hypot(a.position[1] - b.position[1]) > s.attack_dist {
            self.animals.rival_approach.insert(id, (other, None));
            let idle = self.animals.idle.entry(id).or_default();
            idle.sitting = false;
            idle.destination = Some((to.0, to.1));
            return true;
        }
        if !self.heat_line_clear(at, to) {
            return false;
        }
        // Stock stops the approach before signalling the animation. The
        // client discards attack flags while still interpolating travel.
        match previous {
            Some((who, Some(start))) if who == other && now.saturating_sub(start) >= 600 => {}
            Some((who, Some(start))) if who == other => {
                self.animals.rival_approach.insert(id, (other, Some(start)));
                self.publish_animal_attack(id);
                return true;
            }
            _ => {
                for k in [id, other] {
                    let idle = self.animals.idle.entry(k).or_default();
                    idle.destination = None;
                    idle.sitting = false;
                }
                if self.animals.idle[&id].moved {
                    self.animals.rival_approach.insert(id, (other, None));
                } else {
                    self.animals.rival_approach.insert(id, (other, Some(now)));
                    self.publish_animal_attack(id);
                }
                return true;
            }
        }
        let mut left = a.clone();
        let mut right = b.clone();
        if !left.invincible { left.health -= self.rival_loss(b, a, s); }
        if !right.invincible { right.health -= self.rival_loss(a, b, s); }
        let wait = now.saturating_add((s.rivalry.timer.max(1.) * 1000. / 60.) as u64);
        let Ok(write) = left.write() else {
            return false;
        };
        if left.health > 0. && right.health > 0. {
            if self.commit_animal(other, right, &[], vec![write]).is_err() {
                return false;
            }
            self.animals.records.insert(id, left);
        } else {
            let losses = [
                (id, self.rival_loss(b, a, s)),
                (other, self.rival_loss(a, b, s)),
            ];
            for (k, loss) in losses {
                self.damage_animal(k, -1, loss);
            }
        }
        for (k, x, y) in [(id, to.0 - 3, to.1), (other, at.0 + 3, at.1)] {
            self.animals.rival_wait.insert(k, wait);
            if !self.animals.records.get(&k).is_some_and(|r| r.health > 0.) {
                continue;
            }
            let idle = self.animals.idle.entry(k).or_default();
            idle.destination = Some((x, y));
            idle.sitting = false;
            self.publish_animal(k, true);
        }
        let mut payload = id.to_be_bytes().to_vec();
        payload.extend(other.to_be_bytes());
        payload.extend([0; 5]);
        self.announce_m8_square(at, PacketType::AnimalHitAnimal, payload);
        true
    }
    pub(super) fn publish_animal_attack(&mut self, id: i16) {
        self.animals.attacking = Some(id);
        self.publish_animal(id, true);
        self.animals.attacking = None;
    }
}
