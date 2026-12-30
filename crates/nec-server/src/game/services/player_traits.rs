//! The only stock client calls to SyncXp are Check Stats -> Add/Remove Trait.
//! Its player snapshot can predate server awards, reading or a nutrition tick.
use super::{Game, PacketType, Reader, Target};
use std::collections::HashSet;

fn count(r: &mut Reader<'_>) -> Option<usize> {
    usize::try_from(r.i32().ok()?).ok().filter(|&n| n <= 256)
}

// Validate the complete XP serialization even though the trailing snapshots
// are not edits. Skill buttons send /addxp separately.
fn read_traits(bytes: &[u8]) -> Option<(i16, Vec<String>)> {
    let mut r = Reader::new(bytes);
    let id = r.i16().ok()?;
    let mut traits = Vec::new();
    for _ in 0..count(&mut r)? {
        let name = r.utf().ok()?;
        if name.is_empty() || traits.contains(&name) {
            return None;
        }
        traits.push(name);
    }
    if !r.f32().ok()?.is_finite() {
        return None;
    }
    r.take(8).ok()?; // global level and last level
    for table in 0..3 {
        for _ in 0..count(&mut r)? {
            if r.utf().ok()?.is_empty() {
                return None;
            }
            if table == 1 {
                if !(0..=10).contains(&r.i32().ok()?) {
                    return None;
                }
            } else {
                if !r.f32().ok()?.is_finite() {
                    return None;
                }
                if table == 2 {
                    r.take(2).ok()?; // book level range
                }
            }
        }
    }
    r.finish().ok()?;
    Some((id, traits))
}

impl Game {
    pub(super) fn edit_player_trait(&mut self, sender: i16, bytes: &[u8]) -> Option<()> {
        let (id, traits) = read_traits(bytes)?;
        if self.dead.contains(&id)
            || !self.services.online.get(&id)?.joined
            || self.effective_role(id).position > self.effective_role(sender).position
        {
            return None;
        }
        let mut body = self.bodies.get(&id)?.clone();
        let old: HashSet<_> = body.condition.traits.iter().collect();
        let new: HashSet<_> = traits.iter().collect();
        // One click adds or removes one known trait. Never replace the entire
        // live set with a stale snapshot after a concurrent edit.
        if old.symmetric_difference(&new).count() != 1
            || new
                .difference(&old)
                .any(|name| !self.experience.has_trait_definition(name))
        {
            return None;
        }
        body.condition.traits = traits;
        let write = self.profile_write(id, &body)?;
        self.inventory.store_mut().commit(&[write]).ok()?;
        let snapshot = body.condition.player_xp(id);
        self.bodies.insert(id, body);
        self.sync_validation_xp(id);
        let recipients: Vec<_> = self
            .services
            .online
            .iter()
            .filter_map(|(&other, p)| (other != sender && p.joined).then_some(other))
            .collect();
        for other in recipients {
            self.push(
                Target::Player(other),
                PacketType::PlayerXp,
                snapshot.clone(),
            );
        }
        Some(())
    }
}
