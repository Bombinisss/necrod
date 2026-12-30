use super::*;
use nec_proto::health::{BookBonus, Condition};
use std::sync::OnceLock;

// PerkFactory.Perks construction order determines the field byte in packet 20.
pub(super) const PERKS: &[&str] = &[
    "None",
    "Agility",
    "Cooking",
    "Melee",
    "Crafting",
    "Fitness",
    "Strength",
    "Blunt",
    "Axe",
    "Lightfoot",
    "Nimble",
    "Sprinting",
    "Sneak",
    "Woodwork",
    "Aiming",
    "Reloading",
    "Farming",
    "Survivalist",
    "Fishing",
    "Trapping",
    "Passiv",
    "Firearm",
    "PlantScavenging",
    "Doctor",
    "Electricity",
    "Blacksmith",
    "MetalWelding",
    "Melting",
    "Mechanics",
    "Spear",
    "Maintenance",
    "SmallBlade",
    "LongBlade",
    "SmallBlunt",
    "Combat",
    "Tailoring",
    "Tracking",
    "Husbandry",
    "FlintKnapping",
    "Masonry",
    "Pottery",
    "Carving",
    "Butchering",
    "Glassmaking",
    "FarmingCategory",
    "PhysicalCategory",
];

use crate::game::Effect;

#[derive(Default)]
struct Definition {
    perk: &'static str,
    index: u8,
    maximum: [f32; 5],
}

fn definitions() -> &'static HashMap<&'static str, Definition> {
    static TABLE: OnceLock<HashMap<&str, Definition>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = HashMap::<_, Definition>::new();
        for line in
            include_str!("../../../../../../assets/lua/server/XpSystem/XPSystem_SkillBook.lua")
                .lines()
        {
            let Some((skill, field)) = line
                .trim()
                .strip_prefix("SkillBook[\"")
                .and_then(|v| v.split_once("\"]."))
            else {
                continue;
            };
            let Some((key, value)) = field.trim_end_matches(';').split_once(" = ") else {
                continue;
            };
            let entry = table.entry(skill).or_default();
            if key == "perk" {
                if let Some(perk) = value.strip_prefix("Perks.") {
                    if let Some(idx) = PERKS.iter().position(|&s| s == perk) {
                        entry.perk = perk;
                        entry.index = idx as u8;
                    }
                }
            } else if let Some(slot) = key
                .strip_prefix("maxMultiplier")
                .and_then(|v| v.parse::<usize>().ok())
                .and_then(|i| i.checked_sub(1))
                .and_then(|i| entry.maximum.get_mut(i))
            {
                *slot = value.parse().unwrap_or_default();
            }
        }
        table
    })
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Reading {
    perk: &'static str,
    index: u8,
    bonus: BookBonus,
    total: i32,
    start: Option<i32>,
    last: i32,
}

impl Reading {
    pub(super) fn new(info: &nec_game::inventory::ItemInfo, c: &Condition) -> Option<Self> {
        let script = &info.script;
        let def = definitions().get(script.skill_trained.as_deref()?)?;
        let min = script.level_trained;
        let max = min.checked_add(script.levels_trained.checked_sub(1)?)?;
        let total = script.number_of_pages;
        if total <= 0 || min == 0 || max > 10 || def.perk.is_empty() {
            return None;
        }
        let multiplier = def.maximum[usize::from((min - 1) / 2)];
        if multiplier <= 0.0 {
            return None;
        }
        let start = c
            .read_books
            .get(&info.full_type)
            .copied()
            .unwrap_or_default()
            .clamp(0, total);
        Some(Self {
            perk: def.perk,
            index: def.index,
            bonus: BookBonus {
                multiplier,
                min,
                max,
            },
            total,
            start: Some(start),
            last: start,
        })
    }
}

impl ReadJob {
    pub(in crate::game) fn start(&mut self, duration: i64, instant: bool) -> u64 {
        self.duration = duration;
        // ISReadABook.getDuration returns before assigning startPage when
        // instant. Only complete() may award the pages and bonus in that case.
        if instant {
            if let Some(reading) = &mut self.reading {
                reading.start = None;
            }
        }
        duration.max(0) as u64
    }
}

impl Game {
    pub(in crate::game) fn advance_skill_reading(&mut self, now: u64) {
        for i in (0..self.timed.len()).rev() {
            let action = &self.timed[i];
            let Effect::ReadCraftBook(job) = &action.effect else {
                continue;
            };
            let Some(r) = &job.reading else { continue };
            let duration = job.duration.max(1) as u64;
            let elapsed = duration.saturating_sub(action.due_ms.saturating_sub(now));
            let advanced = (elapsed as f64 / duration as f64 * f64::from(r.total)).floor() as i32;
            let pages = match r.start {
                Some(start) => start.saturating_add(advanced).min(r.total),
                None if now < action.due_ms => continue,
                None => r.total,
            };
            // A fully read copy still gets its first ReadAPage callback.
            if advanced == 0 || (pages == r.last && pages < r.total) {
                continue;
            }
            let actor = action.online_id;
            let job = job.clone();
            let finished = match self.read_skill_pages(actor, &job, pages) {
                Ok(finished) => finished,
                Err(error) => {
                    let action = self.timed.remove(i);
                    eprintln!("reading action {} failed: {error:?}", action.id);
                    self.push(
                        Target::Player(actor),
                        PacketType::NetTimedAction,
                        nec_proto::timed_action::NetTimedAction::reject(action.id, actor).encode(),
                    );
                    continue;
                }
            };
            let action = &mut self.timed[i];
            if let Effect::ReadCraftBook(job) = &mut action.effect {
                if let Some(reading) = &mut job.reading {
                    reading.last = pages;
                }
            }
            if finished {
                action.due_ms = now;
            }
        }
    }

    fn read_skill_pages(&mut self, actor: i16, job: &ReadJob, pages: i32) -> Result<bool, Reject> {
        let r = job.reading.as_ref().unwrap();
        let item = self
            .own_inventory_item(actor, &job.item.container, job.item.id)
            .ok_or_else(|| refused("book moved"))?;
        let info = self
            .inventory
            .catalog()
            .info(item.registry_id())
            .ok_or_else(|| refused("book missing"))?;
        if !self.can_read_craft_book(actor, &info.script) {
            return Err(refused("cannot read"));
        }
        let mut body = self.bodies[&actor].clone();
        let c = &mut body.condition;
        let level = c.skill_level(r.perk) + 1;
        let invalid = !(r.bonus.min..=r.bonus.max).contains(&level);
        let pages = if invalid { 0 } else { pages };
        let updated = item
            .with_read_pages(pages)
            .ok_or_else(|| refused("invalid literature"))?;
        let fields = updated
            .literature_field_sync(
                actor,
                &job.item.container,
                info.script.condition_max,
                info.script.weight,
            )
            .ok_or_else(|| refused("book fields"))?;
        c.read_books.insert(info.full_type.clone(), pages);
        let mut bonus = r.bonus;
        bonus.multiplier = (f64::from(r.bonus.multiplier)
            * f64::from((i64::from(pages) * 10 / i64::from(r.total)) as i32)
            / 10.0) as f32;
        let grant =
            !invalid && bonus.multiplier > c.book_bonuses.get(r.perk).map_or(0.0, |b| b.multiplier);
        if grant {
            c.book_bonuses.insert(r.perk.into(), bonus);
        }
        let write = self
            .profile_write(actor, &body)
            .ok_or_else(|| refused("missing reader profile"))?;
        self.inventory.commit_item_edits(
            &[ItemEdit {
                container: job.item.container.clone(),
                remove: Some(item.id()),
                insert: Some(updated),
            }],
            vec![write],
        )?;
        self.bodies.insert(actor, body);
        self.push(Target::Player(actor), PacketType::SyncItemFields, fields);
        if invalid {
            let mut out = actor.to_be_bytes().to_vec();
            let advanced = level < r.bonus.min;
            let color = if advanced { "255,0,0" } else { "0,255,0" };
            // Cosmetic draws must not advance any gameplay RNG.
            let mut rng = nec_game::loot::Rng::new(self.now_ms() ^ item.id() as u64);
            let line = self.inventory.catalog().reading_feedback().choose(advanced, &mut rng);
            put_utf(&mut out, &format!("[col={color}]{line}[/]"));
            put_utf(&mut out, "[col=175,175,175], [/]");
            self.push(Target::Player(actor), PacketType::HaloText, out);
        } else if grant {
            let mut out = actor.to_be_bytes().to_vec();
            out.push(r.index);
            out.extend(bonus.multiplier.to_be_bytes());
            out.extend(i32::from(bonus.min).to_be_bytes());
            out.extend(i32::from(bonus.max).to_be_bytes());
            self.push(Target::Player(actor), PacketType::AddXPMultiplier, out);
        }
        Ok(invalid || pages == r.total)
    }
}
