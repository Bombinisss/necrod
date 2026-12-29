use super::*;
use crate::game::Target;
use nec_game::radio::Line;
use std::{collections::BTreeMap, sync::Arc};
struct Airing {
    lines: Arc<[Line]>,
    next: usize,
    due: u64,
    tv: bool,
}
#[derive(Default)]
pub(super) struct Broadcasts {
    active: BTreeMap<i32, Airing>,
    aired: BTreeMap<i32, i32>,
    last_hour: Option<i32>,
    silence: bool,
}
impl Game {
    fn radio_minute(&self) -> i32 {
        let offset = i32::from(self.sandbox.time_since_apocalypse.saturating_sub(1)) * 61 / 2;
        offset * 1440 + ((self.world_age + 7.0) * 60.0).floor() as i32
    }
    pub(crate) fn post_radio_silence(&self) -> bool {
        self.radio_minute() / 1440 > 14
    }

    pub(crate) fn listen_channel(&mut self, bytes: &[u8]) {
        let mut r = Reader::new(bytes);
        let (Ok(freq), Ok(true), Ok(tv)) = (r.i32(), r.bool(), r.bool()) else {
            return;
        };
        if r.finish().is_err() || self.radios.broadcasts.active.contains_key(&freq) {
            return;
        }
        let Some((start, lines)) = self.radio.schedule.at(freq, tv, self.radio_minute()) else {
            return;
        };
        let b = &mut self.radios.broadcasts;
        if b.aired.get(&freq) == Some(&start) {
            return;
        }
        b.aired.insert(freq, start);
        b.active.insert(
            freq,
            Airing {
                lines,
                next: 0,
                due: 0,
                tv,
            },
        );
    }

    fn station_effects(&mut self, freq: i32, tv: bool, codes: &str, now: u64) {
        if codes.is_empty() {
            return;
        }
        let mut actors = std::collections::BTreeSet::new();
        for &(at, i, sprite) in self.radios.mains.iter().chain(self.radios.active.keys()) {
            if self
                .radios
                .playing
                .contains_key(&media::Endpoint::Placed(at, i, sprite))
            {
                continue;
            }
            if !self.positions.values().any(|&(x, y, z)| {
                (x - at.0 as f32).abs() <= 5.0
                    && (y - at.1 as f32).abs() <= 5.0
                    && z.floor() as i32 == at.2
            }) {
                continue;
            }
            if self.placed_device(at, i, sprite).is_some_and(|d| {
                d.channel == freq
                    && d.is_television == tv
                    && d.is_turned_on
                    && !d.no_transmit
                    && d.device_volume > 0.0
            }) {
                actors.extend(self.listeners(at));
            }
        }
        for actor in actors {
            self.media_effects(actor, None, codes, now);
        }
    }

    pub(in crate::game) fn tick_broadcasts(&mut self, now: u64) {
        let hour = self.radio_minute() / 60;
        if !self.radios.broadcasts.silence && self.post_radio_silence() {
            self.radios.broadcasts.silence = true;
            self.push(Target::Near, PacketType::RadioPostSilenceEvent, vec![1]);
        }
        if self.radios.broadcasts.last_hour != Some(hour) {
            if self.radios.broadcasts.last_hour.replace(hour).is_some() {
                if let Some(freq) = self.radio.emergency() {
                    let lines = self.weather_bulletin();
                    self.radios.broadcasts.active.insert(
                        freq,
                        Airing {
                            lines,
                            next: 0,
                            due: now,
                            tv: false,
                        },
                    );
                }
            }
        }
        let mut active = std::mem::take(&mut self.radios.broadcasts.active);
        active.retain(|&freq, a| {
            if now < a.due {
                return true;
            }
            let Some(line) = a.lines.get(a.next) else {
                return false;
            };
            let mut line = line.clone();
            if !a.tv {
                self.radio_interference(&mut line, now, freq);
            }
            self.push(
                Target::Near,
                PacketType::WaveSignal,
                line.packet(freq, a.tv),
            );
            self.station_effects(freq, a.tv, &line.codes, now);
            a.next += 1;
            a.due = now + line.duration;
            true
        });
        self.radios.broadcasts.active = active;
    }

    pub(super) fn radio_interference(&self, line: &mut Line, now: u64, frequency: i32) {
        let intensity = (self.radio_noise() * 100.0) as u32;
        if intensity == 0 {
            return;
        }
        let mut rng = nec_game::loot::Rng::new(now ^ (frequency as u64).rotate_left(24));
        let mut static_last = false;
        let mut words = vec![];
        for word in line.text.split_whitespace() {
            if word.starts_with('[') || rng.below(100) > intensity {
                words.push(word);
                static_last = false;
            } else if !static_last {
                words.push(["<bzzt>", "<fzzt>", "<wzzt>", "<szzt>"][rng.below(4) as usize]);
                static_last = true;
            }
        }
        line.text = words.join(" ");
        line.codes.clear();
        line.color = [0.5; 3];
    }

    fn weather_bulletin(&self) -> Arc<[Line]> {
        let text = &self.radio.schedule.weather;
        let get = |key: &str| text.get(key).cloned().unwrap_or_default();
        let mut lines = vec![get("AEBS_Intro"), "<bzzt>".into()];
        let day = (self.world_age / 24.0).floor() as i32
            + i32::from(self.sandbox.time_since_apocalypse.saturating_sub(1)) * 30;
        match day - self.sandbox.pump.electricity_shut {
            -2 => lines.push(get("AEBS_Power_1")),
            -1 => lines.push(get("AEBS_Power_2")),
            0.. => lines.push(get("AEBS_Power_3")),
            _ => {}
        }
        for (day, key) in ["AEBS_Pre_today", "AEBS_Pre_tomorrow"]
            .into_iter()
            .enumerate()
        {
            let samples = self.radio_forecast(day);
            let min = samples.iter().map(|s| s[4]).fold(f32::INFINITY, f32::min);
            let max = samples
                .iter()
                .map(|s| s[4])
                .fold(f32::NEG_INFINITY, f32::max);
            let mean = |i: usize| samples.iter().map(|s| s[i]).sum::<f32>() / 24.0;
            let temp = get("AEBS_temperature")
                .replace("%1", &format!("{:.1}°C", mean(4)))
                .replace("%2", &format!("{min:.1}°C"))
                .replace("%3", &format!("{max:.1}°C"))
                .replace("%4", &format!("{:.0}", mean(12) * 100.0))
                .replace("%%", "%");
            lines.push(format!("{} {temp}", get(key)));
            let wind = get(&format!(
                "AEBS_wind_{}",
                (mean(6) * 4.).ceil().clamp(1., 4.) as i32
            ));
            let clouds = get(if mean(8) > 0.7 {
                "AEBS_clouds_2"
            } else if mean(8) > 0.4 {
                "AEBS_clouds_1"
            } else {
                "AEBS_clouds_0"
            });
            let angle = mean(7);
            let degrees = if angle > 0. {
                45. + angle * 180.
            } else if angle > -0.25 {
                45. + angle * 45.
            } else {
                360. - (angle.abs() - 0.25) * 180.
            };
            let direction =
                ["n", "ne", "e", "se", "s", "sw", "w", "nw"][(degrees / 45.).round() as usize % 8];
            let peak = samples.iter().map(|s| s[6]).fold(0., f32::max) * 120.;
            lines.push(
                get("AEBS_wind_0")
                    .replace("%1", &wind)
                    .replace("%2", &get(&format!("AEBS_zone_name_{direction}")))
                    .replace("%3", &format!("{peak:.1}{}", get("AEBS_KpH")))
                    .replace("%4", &clouds),
            );
        }
        lines
            .into_iter()
            .map(|s| Line::new(s, String::new(), [1.; 3]))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_show_per_slot_and_hourly_emergency_after_silence() {
        let assets = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 42));
        game.radio =
            nec_game::radio::Radio::load(&assets, 42, data.items.recordings.clone()).unwrap();
        let tv = [0, 0, 0, 203, 1, 1];
        game.world_age = 2.0;
        game.listen_channel(&[0, 0, 0, 203, 0, 1]);
        game.listen_channel(&[0, 0, 0, 203, 1, 0]);
        assert!(game.radios.broadcasts.active.is_empty());
        game.listen_channel(&tv);
        game.listen_channel(&tv);
        game.tick_broadcasts(100);
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox[0].kind, PacketType::WaveSignal);
        assert_eq!(&game.outbox[0].payload[8..12], &203i32.to_be_bytes());
        assert_eq!(game.outbox[0].payload.last(), Some(&1));
        game.radios.broadcasts.active.clear();
        game.listen_channel(&tv);
        assert!(game.radios.broadcasts.active.is_empty());
        game.world_age = 5.0;
        game.listen_channel(&tv);
        assert!(game.radios.broadcasts.active.contains_key(&203));
        game.radios.broadcasts.active.clear();
        game.world_age = 24.0 * 16.0;
        game.sandbox.pump.electricity_shut = 14;
        game.outbox.clear();
        game.tick_broadcasts(200);
        game.tick_broadcasts(201);
        assert_eq!(game.outbox.len(), 2);
        assert_eq!(game.outbox[0].kind, PacketType::RadioPostSilenceEvent);
        let bulletin = &game.radios.broadcasts.active[&game.radio.emergency().unwrap()];
        assert!(bulletin.lines.iter().any(|l| l.text.contains("Blackout")));
        assert!(bulletin.lines.iter().any(|l| l.text.contains("Tomorrow")));
        assert!(
            bulletin
                .lines
                .iter()
                .all(|l| !l.text.is_empty() && !l.text.contains("%1"))
        );
    }
}
