use super::{Game, PacketType, Target, io};
use std::time::{Duration, Instant};

impl Game {
    pub(in crate::game) fn save_command(
        &mut self,
        caller: Option<i16>,
        line: &str,
    ) -> Option<String> {
        let line = line.trim().trim_start_matches('/');
        let verb = line.split_whitespace().next()?;
        let quit = verb.eq_ignore_ascii_case("quit");
        if !quit && !line.eq_ignore_ascii_case("save") {
            return None;
        }
        if quit && line.len() != verb.len() {
            return Some(self.services.help.description("Quit"));
        }
        let capability = if quit { "QuitWorld" } else { "SaveWorld" };
        if let Some(id) = caller {
            if !self.has_capability(id, capability) {
                let name = &self.services.online.get(&id)?.username;
                return Some(format!(
                    "Player \"{name}\" has not right to execute \"{line}\" command"
                ));
            }
        }
        if quit {
            // QueuedQuit suppresses pause/resume during the final save. Do not
            // signal success or leave the simulation if the transaction fails.
            if let Err(error) = self.checkpoint_world() {
                eprintln!("Shutdown save failed: {error}");
                return Some("World save failed".into());
            }
            self.shutdown_requested = true;
            let name = caller.and_then(|id| self.services.online.get(&id))
                .map_or("Server", |p| p.username.as_str());
            self.append_server_log("admin.log", &format!("{name} closed server"));
            return Some("Quit".into());
        }
        Some(match self.save_world() {
            Ok(()) => "World saved".into(),
            Err(error) => {
                eprintln!("World save failed: {error}");
                "World save failed".into()
            }
        })
    }

    // ServerMap measures from startup or the last timed save. A manual
    // request, a configuration reload and accelerated game time don't reset it.
    pub(in crate::game) fn tick_world_save(&mut self, now: u64) {
        let minutes = self.services.options.int("SaveWorldEveryMinutes");
        if minutes <= 0
            || now.saturating_sub(self.services.last_scheduled_save_ms) <= minutes as u64 * 60_000
        {
            return;
        }
        self.services.last_scheduled_save_ms = now;
        if let Err(error) = self.stage_world() {
            eprintln!("Scheduled world save failed: {error}");
        }
    }

    pub(in crate::game) fn save_world(&mut self) -> io::Result<()> {
        let start = Instant::now();
        let result = self.checkpoint_world();
        // ServerMap checks between completed save phases, never on a timer
        // interrupt. Our single atomic phase is also the final one.
        if result.is_ok() {
            self.notify_save_duration(start.elapsed());
        }
        result
    }

    fn notify_save_duration(&mut self, elapsed: Duration) {
        if elapsed >= Duration::from_millis(600) {
            self.push(Target::Near, PacketType::StartPause, Vec::new());
            self.push(Target::Near, PacketType::StopPause, Vec::new());
        }
    }

    // Only explicit save and quit wait for prior gameplay and the final
    // movement snapshot. Periodic checkpoints stay on the ordered queue.
    pub(in crate::game) fn checkpoint_world(&mut self) -> io::Result<()> {
        self.stage_world()?;
        self.inventory.store_mut().flush()
    }

    fn stage_world(&mut self) -> io::Result<()> {
        self.save_all_floor_blood()?;
        let mut writes = self.checkpoint_brush_fires();
        writes.push(self.world_age_write());
        for &id in self.health_sync.keys() {
            if self.dead.contains(&id) {
                continue;
            }
            let profile = self
                .bodies
                .get(&id)
                .and_then(|body| self.profile_write(id, body))
                .ok_or_else(|| io::Error::other(format!("missing profile for player {id}")))?;
            writes.push(profile);
        }
        self.stage_ordinary_zombies(&mut writes)
            .map_err(io::Error::other)?;
        let updated = self.staged_reanimated_movement();
        if let Some(next) = &updated {
            writes.push(next.write());
        }
        self.stage_visited(&mut writes);
        self.inventory.store_mut().commit(&writes)?;
        self.visited_saved();
        if let Some(next) = updated {
            self.reanimations = next;
        }
        println!(
            "World checkpoint at {} ms ({} records)",
            self.now_ms(),
            writes.len()
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_save_emits_ordered_empty_events_only_at_the_stock_threshold() {
        let mut game = Game::new(nec_game::fixtures::World::new().inventory);
        game.notify_save_duration(Duration::from_millis(600) - Duration::from_nanos(1));
        assert!(game.outbox.is_empty());
        game.notify_save_duration(Duration::from_millis(600));
        assert_eq!(game.outbox.len(), 2);
        for (msg, id) in game.outbox.iter().zip([103, 104]) {
            assert_eq!(msg.target, Target::Near);
            assert_eq!(msg.kind.id(), id);
            assert_eq!(PacketType::from_id(id), Some(msg.kind));
            assert!(msg.kind.is_ordered());
            assert!(msg.payload.is_empty());
        }
    }
}
