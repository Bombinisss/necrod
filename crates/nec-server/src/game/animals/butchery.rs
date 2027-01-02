mod yields;
mod ground;
pub(super) use ground::FollowUp;
use super::{
    animal, Argument, At, FluidContainer, Game, ItemEdit, ItemRef, Place, Record, Species, Target,
};
use nec_persist::{CorpseSquare, Key, StoreWrite};
use nec_proto::classes::{LuaTable, LuaValue};
use nec_proto::inventory::ContainerId;
use nec_proto::item::{ItemContainerData, ItemRecord};
use nec_proto::lifecycle::{self, DeadBody};
use nec_proto::services::{put_i16, put_i32};
use nec_proto::table::{self, Table, Value};
use nec_proto::timed_action::{self, Arguments, ObjectRef, TimedRequest};
use nec_proto::PacketType;
use serde::{Deserialize, Serialize};
use std::path::Path;

// ISGatherBloodFromAnimal.updateBucket and IsoButcherHook.updateRemovingBlood.
const BLOOD_STEP: f32 = 0.5;

fn blood_quantity(limits: Option<[f32; 4]>, weight: f32) -> f32 {
    let Some([low, high, min, max]) = limits else { return 0.0 };
    // IsoAnimal.getBloodQuantity divides by remaining weight. Guard the
    // singular endpoint to avoid a non-finite value in the saved record.
    if weight == high {
        return max / 100.0;
    }
    ((min + (max - min) * ((weight - low) / (high - weight))) / 100.0).max(0.0)
}

#[derive(Clone, Debug, Default)]
pub(super) struct Definition {
    pub(super) parts: Vec<yields::Part>,
    bones: Vec<yields::Part>,
    skull: Option<String>,
    pub(super) xp: f32,
    pub(super) no_skeleton: bool,
    pub(super) offset: Option<[f32; 3]>,
    size: f32,
    pub(super) head: Option<String>,
    pub(super) leather: Option<String>,
}

pub(super) struct Definitions {
    avatars: String,
    parts: String,
    labels: serde_json::Value,
}

impl Definitions {
    pub(super) fn load(media: &Path) -> Self {
        let path = media.join("lua/shared/Definitions/animal");
        let read = |name| std::fs::read_to_string(path.join(name)).unwrap_or_default();
        Self {
            labels: serde_json::json!(
                nec_game::language::read(media, "IG_UI.json").unwrap_or_default()
            ),
            avatars: read("AnimalAvatarDefinition.lua"),
            parts: read("AnimalPartsDefinitions.lua"),
        }
    }

    pub(super) fn for_species(&self, kind: &str, breed: &str) -> Definition {
        let avatar = |field| {
            let key = format!("AnimalAvatarDefinition[\"{kind}\"].{field} = ");
            self.avatars
                .lines()
                .find_map(|line| line.trim().strip_prefix(&key)?.split([';', ' ']).next())
        };
        let number = |field, fallback| {
            avatar(field)
                .and_then(|text| text.parse().ok())
                .unwrap_or(fallback)
        };
        let offset = (avatar("hook") == Some("true")).then(|| {
            [
                number("animalPositionX", 0.1),
                number("animalPositionY", 0.5),
                number("animalPositionZ", 0.66),
            ]
        });
        let name = format!("{kind}{breed}");
        let prefix = format!("local {name} = ");
        let key = self
            .parts
            .lines()
            .find_map(|s| {
                s.trim()
                    .strip_prefix(&prefix)?
                    .split_once(" or ")
                    .map(|p| p.1.trim_end_matches(';'))
            })
            .filter(|s| *s != "{}")
            .unwrap_or(&name);
        let xp = format!("{key}.xpPerItem = ");
        let reward = |field| {
            let key = format!("{key}.{field} = \"");
            self.parts.lines().find_map(|line| {
                let value = line.trim().strip_prefix(&key)?.split('"').next()?;
                value.starts_with("Base.").then(|| value.to_owned())
            })
        };
        Definition {
            no_skeleton: self.parts.contains(&format!("{key}.noSkeleton = true")),
            parts: yields::parts(&self.parts, &self.labels, key, "parts"),
            bones: yields::parts(&self.parts, &self.labels, key, "bones"),
            skull: reward("skull"),
            xp: self
                .parts
                .lines()
                .find_map(|s| s.trim().strip_prefix(&xp)?.split(';').next()?.parse().ok())
                .unwrap_or_default(),
            offset,
            size: number("animalPositionSize", 0.6),
            head: reward("head"),
            leather: reward("leather"),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Carcass {
    id: i16,
    container: i32,
    death_age: f64,
    #[serde(default)]
    rot_stage: u8,
    #[serde(default)]
    rot_base: Option<u8>,
    pub(super) meat: bool,
    pub(super) head: bool,
    #[serde(default)]
    skull_remaining: bool,
    pub(super) leather: bool,
    pub(super) blood: f32,
    bleed_due: Option<f64>,
    #[serde(default)]
    bleed_start: Option<f32>,
    pub(super) inventory: Option<Vec<u8>>,
}

impl Carcass {
    pub(super) fn new(id: i16, container: i32, age: f64, species: &Species, weight: f32) -> Self {
        Self {
            id,
            container,
            death_age: age,
            rot_stage: 0,
            rot_base: None,
            meat: true,
            head: species.butchery.head.is_some(),
            skull_remaining: false,
            leather: species.butchery.leather.is_some(),
            blood: blood_quantity(species.blood_limits, weight),
            bleed_due: None,
            bleed_start: None,
            inventory: None,
        }
    }

    fn baseline(&self) -> u8 {
        self.rot_base.unwrap_or_else(|| if self.exhausted() { 2 } else { 0 })
    }

    fn exhausted(&self) -> bool {
        !self.meat && !self.head && !self.leather && self.blood <= 0.0
    }
}

impl Record {
    pub(super) fn butchery_data(&self, species: &Species, world_age: f64) -> Table {
        let Some(carcass) = &self.carcass else {
            return Vec::new();
        };
        let juvenile = carcass.death_age - self.born < 30.0 * 24.0;
        let size = f64::from(self.size(species));
        let mut result = [
            ("AnimalType", Value::Text(species.kind.clone())),
            ("AnimalBreed", Value::Text(self.breed(species).to_owned())),
            ("BloodQty", Value::Number(f64::from(carcass.blood))),
            ("meatRatio", Value::Number(f64::from(self.meat_ratio()))),
            ("isbaby", Value::Bool(juvenile)),
            ("corpseSize", Value::Number(size)),
            ("corpseLength", Value::Number(size)),
            ("animalSize", Value::Number(size)),
            ("animalTrailerSize", Value::Number(size)),
            ("originalSize", Value::Number(size)),
            ("deathTime", Value::Number(carcass.death_age.min(world_age))),
        ]
        .into_iter()
        .map(|(key, value)| (Value::Text(key.to_owned()), value))
        .collect::<Table>();
        if let Some((_, n)) = self.feathers(species) {
            result.push((Value::Text("MaxFeather".into()), Value::Number(n.into())));
        }
        for (name, set) in [
            ("parts", carcass.meat),
            ("head", carcass.head),
            ("headless", !carcass.head && !carcass.skull_remaining),
            ("leather", carcass.leather),
            ("skeleton", self.editor_skeleton || carcass.exhausted()),
        ] {
            if set {
                let value = if name == "skeleton" {
                    Value::Text("true".into())
                } else {
                    Value::Bool(true)
                };
                result.push((Value::Text(name.to_owned()), value));
            }
        }
        if carcass.rot_stage > 0 {
            result.push((Value::Text("animalRotStage".into()), Value::Number(carcass.rot_stage.into())));
        }
        result
    }

    pub(super) fn hook_size(&self, species: &Species) -> f32 {
        self.size(species).min(self.parts(species).size)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Job {
    pub(super) end_ms: u64,
    hook: ObjectRef,
    action: Action,
}

#[derive(Clone, Debug, PartialEq)]
enum Action {
    HangGround(i16, u8),
    HangItem(ItemRef),
    Unhang(i16),
    Cut(i16, Option<ItemRef>),
    Gather(i16, ItemRef),
    Meat(i16),
    Leather(i16),
    Head(i16),
}

impl Job {
    pub(super) fn gathering(&self) -> bool {
        matches!(self.action, Action::Gather(..))
    }

    pub(super) fn handles(kind: &str) -> bool {
        matches!(
            kind,
            "ISPutAnimalOnHook"
                | "ISRemoveAnimalFromHook"
                | "ISCutAnimalOnHook"
                | "ISGatherBloodFromAnimal"
                | "ISRemoveMeatFromAnimal"
                | "ISRemoveHeadFromAnimal"
                | "ISRemoveLeatherFromAnimal"
        )
    }
}

pub(super) fn reward_key(body: i16) -> String {
    format!("m8:butcher:{body}")
}

impl Game {
    fn check_butcher_hook(&self, actor: i16, hook: ObjectRef) -> Result<At, &'static str> {
        let at = (hook.x, hook.y, i32::from(hook.z));
        if self
            .butcher_hook_host(at)
            .and_then(|index| i16::try_from(index).ok())
            != Some(hook.index)
            || !self.near_site(actor, at, 2.5)
            || !self.house_interaction_allowed(actor, hook.x, hook.y)
        {
            return Err("butcher hook is unavailable or out of reach");
        }
        Ok(at)
    }

    pub(in crate::game) fn find_butchery_body(
        &self,
        actor: i16,
        identity: (i16, u8),
    ) -> Option<CorpseSquare> {
        Some(self.nearby_body(actor, identity, 2.5)?.square)
    }

    pub(in crate::game) fn nearby_body(
        &self,
        actor: i16,
        identity: (i16, u8),
        radius: f32,
    ) -> Option<nec_persist::CorpseRecord> {
        if identity.1 != lifecycle::DEAD_BODY_TYPE {
            return None;
        }
        let &(x, y, _) = self.positions.get(&actor)?;
        let (wx, wy) = (
            (x.floor() as i32).div_euclid(8),
            (y.floor() as i32).div_euclid(8),
        );
        let chunks = (radius / 8.0).ceil() as i32;
        for cy in wy - chunks..=wy + chunks {
            for cx in wx - chunks..=wx + chunks {
                for record in self.inventory.store().corpses_in_chunk(cx, cy) {
                    let square = record.square;
                    let at = (square.x, square.y, square.z);
                    if self.near_site(actor, at, radius)
                        && self.house_interaction_allowed(actor, square.x, square.y)
                        && DeadBody::saved_id(&record.appearance) == Ok(identity)
                    {
                        return Some(record);
                    }
                }
            }
        }
        None
    }

    pub(super) fn prepare_butchery(
        &mut self,
        actor: i16,
        kind: &str,
        args: &Arguments,
    ) -> Result<(Job, i64), &'static str> {
        let Some(Argument::Object(hook)) = Argument::named(args, "hook") else {
            return Err("butcher hook reference missing");
        };
        let at = self.check_butcher_hook(actor, *hook)?;
        if self.active_hook_users().any(|(site, user)| site == at && user != actor) {
            return Err("butcher hook in use");
        }
        let body = Argument::named(args, "body");
        if kind == "ISPutAnimalOnHook" {
            let action = match body {
                Some(Argument::Corpse(id, object_type)) => {
                    self.find_butchery_body(actor, (*id, *object_type))
                        .ok_or("animal corpse unavailable")?;
                    Action::HangGround(*id, *object_type)
                }
                Some(Argument::Item(container, item)) => {
                    let mut container = container.clone();
                    self.resolve_container_player(actor, &mut container);
                    let source = ItemRef(container, *item);
                    self.check_carcass_item_source(actor, &source)?;
                    self.read_butchery_item(actor, &source)?;
                    Action::HangItem(source)
                }
                _ => return Err("animal carcass reference missing"),
            };
            return Ok((
                Job {
                    hook: *hook,
                    end_ms: 0,
                    action,
                },
                250,
            ));
        }
        let Some(Argument::Animal(id)) = body else {
            return Err("hanging carcass reference missing");
        };
        let id = *id;
        if self
            .animals
            .records
            .get(&id)
            .is_none_or(|record| !matches!(record.place, Place::Hook(host) if host == at))
        {
            return Err("carcass changed hooks");
        }
        let bucket = || match Argument::named(args, "bucket") {
            Some(Argument::Item(container, item)) => {
                let mut container = container.clone();
                self.resolve_container_player(actor, &mut container);
                Some(ItemRef(container, *item))
            }
            _ => None,
        };
        let skill = self
            .bodies
            .get(&actor)
            .map_or(0, |b| i64::from(b.condition.skill_level("Butchering")));
        let (action, duration) = match kind {
            "ISRemoveAnimalFromHook" => (Action::Unhang(id), 250),
            "ISCutAnimalOnHook" => (Action::Cut(id, bucket()), 150 - 10 * skill),
            "ISGatherBloodFromAnimal" => {
                let bucket = bucket().ok_or("bucket is required")?;
                let (_, selected) = self.butchery_bucket(actor, &bucket)?;
                let body = self.animals.records[&id].carcass.as_ref().ok_or("missing carcass")?;
                if body.blood <= 0.0 || body.bleed_due.is_some() {
                    return Err("blood is no longer available");
                }
                let blood = body.blood;
                let mut free = selected.capacity() - selected.amount();
                let root = ContainerId::PlayerInventory { player: actor };
                for item in self
                    .inventory
                    .items_in(&root)
                    .map_err(|_| "inventory unavailable")?
                {
                    if item.id() != bucket.1 {
                        if let Ok((_, fluid)) =
                            self.butchery_bucket(actor, &ItemRef(root.clone(), item.id()))
                        {
                            free += fluid.capacity() - fluid.amount();
                        }
                    }
                }
                (
                    Action::Gather(id, bucket),
                    2 + (blood.min(free) * 60.) as i64,
                )
            }
            "ISRemoveMeatFromAnimal" => (Action::Meat(id), 450 - 15 * skill),
            "ISRemoveLeatherFromAnimal" => (Action::Leather(id), 400 - 15 * skill),
            "ISRemoveHeadFromAnimal" => (Action::Head(id), 250 - 10 * skill),
            _ => return Err("unknown hook action"),
        };
        Ok((
            Job {
                hook: *hook,
                end_ms: 0,
                action,
            },
            duration,
        ))
    }

    fn bleed_period(&self) -> f64 {
        // GameTime.update advances one world hour per 120 * minutesPerDay multipliers.
        30.0 / (120.0 * self.sandbox.minutes_per_day())
    }

    pub(super) fn stop_gathering(&mut self, job: &Job) {
        let Action::Gather(id, _) = job.action else { return };
        let Some(mut record) = self.animals.records.get(&id).cloned() else { return };
        let Place::Hook(at) = record.place else { return };
        if at != (job.hook.x, job.hook.y, i32::from(job.hook.z)) {
            return;
        }
        let Some(body) = record.carcass.as_mut() else { return };
        if body.blood > 0.0 && body.bleed_due.is_none() {
            body.bleed_start = Some(body.blood);
            body.bleed_due = Some(self.world_age + self.bleed_period());
            if self.commit_animal(id, record, &[], Vec::new()).is_ok() {
                self.publish_butchery(id, at);
            }
        }
    }

    pub(super) fn gather_blood_tick(&mut self, actor: i16, job: &mut Job) -> Result<bool, &'static str> {
        self.finish_butchery(actor, job.clone())?;
        let Action::Gather(id, bucket) = &mut job.action else { return Ok(false) };
        if !self.animals.records.get(id).and_then(|r| r.carcass.as_ref()).is_some_and(|c| c.blood > 0.) {
            return Ok(false);
        }
        // getFirstAvailableFluidContainer checks fluid type only. A full
        // first matching vessel remains first until the timed action ends.
        let (_, fluid) = self.butchery_bucket(actor, bucket)?;
        if fluid.amount() < fluid.capacity() {
            return Ok(true);
        }
        let root = ContainerId::PlayerInventory { player: actor };
        for item in self.inventory.items_in(&root).map_err(|_| "inventory unavailable")? {
            let next = ItemRef(root.clone(), item.id());
            if self.butchery_bucket(actor, &next).is_ok() {
                *bucket = next;
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn finish_butchery(&mut self, actor: i16, job: Job) -> Result<(), &'static str> {
        let at = self.check_butcher_hook(actor, job.hook)?;
        let id = match job.action {
            Action::HangGround(id, kind) => return self.hang_butchery_body(actor, at, (id, kind)),
            Action::HangItem(item) => return self.hang_butchery_item(actor, at, item),
            Action::Unhang(id) => return self.unhang_butchery_body(id, at),
            Action::Cut(id, _)
            | Action::Gather(id, _)
            | Action::Meat(id)
            | Action::Leather(id)
            | Action::Head(id) => id,
        };
        let mut record = self
            .animals
            .records
            .get(&id)
            .cloned()
            .filter(|record| matches!(record.place, Place::Hook(host) if host == at))
            .ok_or("carcass changed hooks")?;
        let species = self
            .animals
            .species
            .get(&record.kind)
            .ok_or("unknown carcass species")?;
        let hook_definition = record.parts(species).clone();
        let harvest = matches!(
            job.action,
            Action::Meat(_) | Action::Head(_) | Action::Leather(_)
        );
        let mut body = self.bodies.get(&actor).cloned().unwrap_or_default();
        let mut sync = None;
        let source = record.clone();
        let species = species.clone();
        let carcass = record.carcass.as_mut().ok_or("carcass state missing")?;
        let mut edits = Vec::new();
        let mut extra = Vec::new();
        match job.action {
            Action::Cut(_, bucket) if carcass.blood > 0.0 && carcass.bleed_due.is_none() => {
                if let Some(bucket) = bucket {
                    self.butchery_bucket(actor, &bucket)?;
                } else {
                    carcass.bleed_start = Some(carcass.blood);
                    carcass.bleed_due = Some(self.world_age + self.bleed_period());
                }
            }
            Action::Gather(_, ref bucket) if carcass.blood > 0.0 && carcass.bleed_due.is_none() => {
                let (item, mut fluid) = self.butchery_bucket(actor, bucket)?;
                // updateBucket removes the whole event amount, even when the
                // selected vessel has less room. Only its free space is filled.
                let drawn = carcass.blood.min(BLOOD_STEP);
                let accepted = drawn.min(fluid.capacity() - fluid.amount());
                if accepted > 0. {
                    fluid
                        .add_pure("AnimalBlood", accepted)
                        .ok_or("bucket cannot accept blood")?;
                    let new_item = fluid
                        .write_item(&item)
                        .ok_or("cannot encode filled bucket")?;
                    let script = &self
                        .inventory
                        .catalog()
                        .info(new_item.registry_id())
                        .ok_or("unknown collection vessel")?
                        .script;
                    sync = Some(super::super::medical::consumption::fluid_item_update(
                        actor, &bucket.0, &new_item, script, &fluid,
                    ));
                    edits.push(ItemEdit {
                        container: bucket.0.clone(),
                        remove: Some(bucket.1),
                        insert: Some(new_item),
                    });
                }
                carcass.blood = (carcass.blood - drawn).max(0.0);
            }
            Action::Meat(_) if carcass.meat => {
                let reward = reward_key(carcass.id);
                let bytes = self
                    .inventory
                    .store()
                    .meta(&reward)
                    .ok_or("carcass meat unavailable")?;
                let item = std::str::from_utf8(&bytes).map_err(|_| "invalid carcass reward")?;
                if hook_definition.parts.is_empty() {
                    edits.push(self.animal_reward(actor, item)?);
                } else {
                    edits = self.harvest_parts(actor, &source, &species, &mut body.condition)?;
                }
                extra.push(StoreWrite::delete(Key::Meta(reward)));
                carcass.meat = false;
                carcass.blood = 0.0;
                carcass.bleed_due = None;
            }
            Action::Leather(_) if carcass.leather => {
                let name = hook_definition
                    .leather
                    .as_deref()
                    .ok_or("no eligible leather")?;
                edits.push(self.animal_reward(actor, name)?);
                self.award_xp(
                    actor,
                    &mut body.condition,
                    "Butchering",
                    hook_definition.xp * 3.,
                );
                carcass.leather = false;
            }
            Action::Head(_) if carcass.head => {
                let name = hook_definition.head.as_deref().ok_or("no eligible head")?;
                edits.push(self.animal_reward(actor, name)?);
                self.award_xp(actor, &mut body.condition, "Butchering", hook_definition.xp);
                carcass.head = false;
            }
            _ => return Err("carcass has no eligible yield"),
        }
        let exhausted = carcass.exhausted();
        if harvest {
            extra.push(
                self.profile_write(actor, &body)
                    .ok_or("missing butcher profile")?,
            );
        }
        self.commit_animal(id, record, &edits, extra)?;
        if let Some((kind, payload)) = sync {
            // Preserve the native inventory order and active Lua item reference.
            self.push(Target::Player(actor), kind, payload);
        } else {
            self.publish_item_edits(actor, edits);
        }
        if harvest {
            self.publish_butcher_xp(actor, body);
        }
        if !exhausted || self.unhang_butchery_body(id, at).is_err() {
            self.publish_butchery(id, at);
        }
        Ok(())
    }

    fn butchery_bucket(
        &mut self,
        actor: i16,
        bucket: &ItemRef,
    ) -> Result<(nec_proto::item::ItemRecord, FluidContainer), &'static str> {
        let item = self
            .own_inventory_item(actor, &bucket.0, bucket.1)
            .ok_or("blood bucket is no longer owned")?;
        let fluid = self
            .inventory_fluid(&item)
            .filter(|fluid| {
                fluid
                    .ingredients()
                    .all(|(kind, _)| kind == Some("AnimalBlood"))
            })
            .ok_or("incompatible blood bucket")?;
        Ok((item, fluid))
    }

    pub(in crate::game) fn is_animal_carcass_pickup(&self, request: &TimedRequest) -> bool {
        if request.kind != "ISGrabCorpseAction" {
            return false;
        }
        let Ok(args) = timed_action::arguments(&request.arguments) else {
            return false;
        };
        let Some(Argument::Corpse(id, kind)) = Argument::named(&args, "corpseBody") else {
            return false;
        };
        *kind == lifecycle::DEAD_BODY_TYPE
            && self.animals.records.values().any(|record| {
                record
                    .carcass
                    .as_ref()
                    .is_some_and(|carcass| carcass.id == *id)
            })
    }

    // IsoDeadBody.updateAnimalRotting uses four intervals per removal period.
    // Stage four is still visible. Only a later transition retires the body.
    pub(in crate::game) fn age_ground_carcass(&mut self, square: CorpseSquare, body: i16, hours: f32) {
        let Some((id, original)) = self.ground_carcass(body) else { return };
        let Some(c) = original.carcass.as_ref() else { return };
        let elapsed = (self.world_age as f32 - c.death_age as f32).max(0.);
        let steps = (elapsed / (hours / 4.)) as u8;
        let baseline = c.baseline();
        let stage = baseline.saturating_add(steps);
        let stage = if steps < 4 { stage.min(4) } else { stage };
        if stage == c.rot_stage || (c.rot_base.is_none() && stage == baseline) {
            return;
        }
        if stage > 4 {
            if self.retire_ground_carcass(square, body).is_ok() {
                self.publish_retired_body(square, body, lifecycle::DEAD_BODY_TYPE, 0);
            }
            return;
        }
        let mut record = original.clone();
        let Some(c) = record.carcass.as_mut() else { return };
        c.rot_stage = stage;
        c.rot_base = Some(baseline);
        if stage >= 2 {
            // Natural decay retains the skull. Removing a head for meat does not.
            c.skull_remaining |= c.head;
            c.meat = false;
            c.head = false;
            c.leather = false;
            c.blood = 0.;
        }
        let (container, death) = (c.container, c.death_age);
        let Some(species) = self.animals.species.get(&record.kind) else { return };
        let view = record.view_at(id, species, animal::Location::Ground, death, false, self.start);
        let appearance = animal::corpse_appearance(
            &view, record.skin(species), record.corpse_textures(species), body,
            container, death as f32, baseline, &record.butchery_data(species, self.world_age),
        );
        let Ok(write) = record.write() else { return };
        let writes = vec![write, self.world_age_write(), StoreWrite::update_corpse(square, appearance)];
        if self.inventory.apply_item_edits(&[], writes).is_err() {
            return;
        }
        self.animals.records.insert(id, record);
        let mut change = vec![4]; // static moving object
        for coord in [square.x, square.y, square.z] {
            change.extend((coord as f32).to_be_bytes());
        }
        put_i32(&mut change, i32::from(square.index));
        change.push(15); // IsoObjectChange.ANIMAL_ROT_STAGE
        put_i32(&mut change, i32::from(stage));
        self.announce_m8_square((square.x, square.y, square.z), PacketType::ObjectChange, change);
    }

    pub(in crate::game) fn retire_ground_carcass(
        &mut self,
        square: nec_persist::CorpseSquare,
        body: i16,
    ) -> Result<(), &'static str> {
        self.retire_ground_carcass_with(body, |game, writes| {
            game.inventory.retire_corpse(square, writes).map_err(|_| "Carcass save failed")
        })
    }

    pub(in crate::game) fn retire_ground_carcass_with(
        &mut self, body: i16,
        commit: impl FnOnce(&mut Self, Vec<StoreWrite>) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        let mut writes = vec![StoreWrite::delete(Key::Meta(reward_key(body)))];
        let mut record = self.ground_carcass(body).map(|(id, record)| (id, record.clone()));
        if let Some((_, dead)) = &mut record {
            dead.carcass = None;
            writes.push(dead.write()?);
        }
        commit(self, writes)?;
        if let Some((id, dead)) = record {
            self.animals.records.insert(id, dead);
        }
        Ok(())
    }

    // Reuse the saved animal identity, genome and appearance. Only a
    // registered ground carcass has the live record needed for this.
    pub(in crate::game) fn raise_ground_animal(&mut self, square: CorpseSquare, body: i16) -> Option<()> {
        let (id, dead) = self.ground_carcass(body)?;
        let mut record = dead.clone();
        let (stored, items, _) = self.inventory.corpse_at(
            square.x, square.y, square.z, (body, lifecycle::DEAD_BODY_TYPE),
        )?;
        if stored != square || !items.items.is_empty() { return None; }
        let bytes = self.inventory.store().get(&Key::CorpseAppearance(square))?;
        record.position = lifecycle::DeadBody::saved_position(&bytes).ok()?;
        record.origin = (square.x, square.y, square.z);
        record.place = Place::Ground;
        record.health = 1.;
        record.updated = self.world_age;
        record.carcass = None;
        self.inventory.retire_corpse(square, vec![
            record.write().ok()?,
            StoreWrite::delete(Key::Meta(reward_key(body))),
            self.world_age_write(),
        ]).ok()?;
        self.animals.records.insert(id, record);
        self.publish_retired_body(square, body, lifecycle::DEAD_BODY_TYPE, 3);
        self.animals.next_relevance = 0;
        self.publish_animal_baseline(id);
        Some(())
    }

    pub(super) fn ground_carcass(&self, body: i16) -> Option<(i16, &Record)> {
        self.animals.records.iter().find_map(|(&id, record)| {
            (matches!(record.place, Place::Dead)
                && record
                    .carcass
                    .as_ref()
                    .is_some_and(|carcass| carcass.id == body))
            .then_some((id, record))
        })
    }

    pub(super) fn pick_up_carcass(
        &mut self,
        actor: i16,
        identity: (i16, u8),
    ) -> Result<(), &'static str> {
        let square = self
            .find_butchery_body(actor, identity)
            .ok_or("animal corpse unavailable")?;
        let (id, record) = self
            .ground_carcass(identity.0)
            .ok_or("unknown animal corpse")?;
        let mut record = record.clone();
        let appearance = self
            .inventory
            .store()
            .get(&Key::CorpseAppearance(square))
            .ok_or("corpse appearance unavailable")?;
        let inventory = self
            .inventory
            .corpse_at(square.x, square.y, square.z, identity)
            .ok_or("corpse inventory unavailable")?
            .1;
        let saved = DeadBody::encode_saved(&appearance, &inventory)
            .map_err(|_| "invalid carcass appearance")?;
        let item = self.carcass_item(id, &mut record, &saved, &inventory)?;
        let item_id = item.id();
        let mut writes = vec![record.write()?];
        let hands = (item_id, item_id);
        writes.extend(self.carcass_hand_write(actor, hands));
        let edits = vec![ItemEdit {
            container: ContainerId::PlayerInventory { player: actor },
            remove: None,
            insert: Some(item),
        }];
        self.inventory
            .retire_corpse_with_edits(square, &edits, writes)
            .map_err(|_| "could not pick up carcass")?;
        self.animals.records.insert(id, record);
        self.hands.insert(actor, hands);
        self.tell_carcass_removed((square.x, square.y, square.z), identity);
        self.publish_item_edits(actor, edits);
        self.send_equip(actor, Target::Near);
        Ok(())
    }

    pub(super) fn carcass_item(
        &mut self,
        id: i16,
        record: &mut Record,
        saved: &[u8],
        inventory: &ItemContainerData,
    ) -> Result<ItemRecord, &'static str> {
        let species = self
            .animals
            .species
            .get(&record.kind)
            .ok_or("unknown carcass species")?;
        let mut table = LuaTable::default();
        for (key, value) in record.butchery_data(species, self.world_age) {
            let Value::Text(key) = key else {
                continue;
            };
            let value = match value {
                Value::Text(text) => LuaValue::Str(text),
                Value::Number(number) => LuaValue::Num(number),
                Value::Bool(flag) => LuaValue::Bool(flag),
                _ => continue,
            };
            table.0.push((LuaValue::Str(key), value));
        }
        let label = self.animals.full_name(record, species);
        let name = self.animals.display_names.get("IGUI_Item_AnimalCorpse")
            .map_or_else(|| format!("Animal carcass ({label})"), |template| template.replace("%1", &label));
        let weight = record
            .view_at(id, species, animal::Location::Ground, self.world_age, false, self.start)
            .weight;
        let registry = self
            .inventory
            .catalog()
            .lookup("Base.CorpseAnimal")
            .ok_or("corpse item unavailable")?;
        let item_id = self.inventory.allocate_container_id();
        let mut food = self
            .inventory
            .build_item(registry, item_id)
            .and_then(|item| item.food())
            .ok_or("corpse food layout unavailable")?;
        let carcass = record.carcass.as_mut().ok_or("carcass state missing")?;
        food.age = ((self.world_age - carcass.death_age).max(0.0) / 24.0) as f32;
        food.last_aged = self.world_age as f32;
        let item = ItemRecord::fresh_carcass(registry, item_id, &name, weight, saved, &food)
            .and_then(|item| item.with_mod_data(&table))
            .ok_or("corpse item could not be encoded")?;
        carcass.inventory = Some(inventory.encode());
        record.place = Place::CarcassItem(item_id);
        Ok(item)
    }

    fn carcass_hand_write(&self, actor: i16, hands: (i32, i32)) -> Option<StoreWrite> {
        self.bodies
            .get(&actor)
            .and_then(|body| self.profile_write_with_hands(actor, body, hands))
    }

    fn check_carcass_item_source(
        &self,
        actor: i16,
        source: &ItemRef,
    ) -> Result<(i16, &Record), &'static str> {
        if !matches!(
            source.0,
            ContainerId::PlayerInventory { player } | ContainerId::InventoryContainer { player, .. }
                if player == actor
        ) {
            return Err("carcass must be in the actor's inventory");
        }
        self.animals
            .records
            .iter()
            .find_map(|(&id, record)| {
                matches!(record.place, Place::CarcassItem(item) if item == source.1)
                    .then_some((id, record))
            })
            .ok_or("carcass item is unavailable")
    }

    fn read_butchery_item(&mut self, actor: i16, source: &ItemRef) -> Result<(), &'static str> {
        let item = self
            .own_inventory_item(actor, &source.0, source.1)
            .ok_or("carcass is no longer owned")?;
        if self.inventory.catalog().lookup("Base.CorpseAnimal") != Some(item.registry_id())
            || item.food().is_none_or(|food| food.is_frozen)
            || item.stored_corpse_data().is_none()
        {
            return Err("carcass is frozen or invalid");
        }
        Ok(())
    }

    fn hang_butchery_item(
        &mut self,
        actor: i16,
        at: At,
        source: ItemRef,
    ) -> Result<(), &'static str> {
        let (id, record) = self.check_carcass_item_source(actor, &source)?;
        let record = self.prepare_carcass_mount(at, record.clone())?;
        self.read_butchery_item(actor, &source)?;
        let current = self.hands.get(&actor).copied().unwrap_or((-1, -1));
        let clear = |hand| if hand == source.1 { -1 } else { hand };
        let hands = (clear(current.0), clear(current.1));
        let writes = if hands != current {
            self.carcass_hand_write(actor, hands).into_iter().collect()
        } else {
            Vec::new()
        };
        let edits = vec![ItemEdit {
            container: source.0,
            remove: Some(source.1),
            insert: None,
        }];
        self.commit_animal(id, record, &edits, writes)?;
        self.publish_item_edits(actor, edits);
        if hands != current {
            self.hands.insert(actor, hands);
            self.send_equip(actor, Target::Near);
        }
        self.publish_carcass_mount(at, id);
        Ok(())
    }

    fn prepare_carcass_mount(&self, at: At, mut record: Record) -> Result<Record, &'static str> {
        if self
            .animals
            .records
            .values()
            .any(|record| matches!(record.place, Place::Hook(host) if host == at))
        {
            return Err("butcher hook is occupied");
        }
        if record
            .carcass
            .as_ref()
            .is_none_or(|body| body.exhausted() || body.inventory.is_none())
        {
            return Err("carcass has no eligible yield or contents");
        }
        let species = self
            .animals
            .species
            .get(&record.kind)
            .ok_or("unknown carcass species")?;
        let offset = species
            .butchery
            .offset
            .ok_or("species cannot hang on a butcher hook")?;
        record.position = [
            at.0 as f32 + offset[0],
            at.1 as f32 + offset[1],
            at.2 as f32 + offset[2],
        ];
        record.direction = 1; // IsoDirections.NE
        record.place = Place::Hook(at);
        Ok(record)
    }

    fn hang_butchery_body(
        &mut self,
        actor: i16,
        at: At,
        identity: (i16, u8),
    ) -> Result<(), &'static str> {
        let square = self
            .find_butchery_body(actor, identity)
            .ok_or("animal corpse unavailable")?;
        let (id, record) = self
            .ground_carcass(identity.0)
            .filter(|(_, record)| record.at() == (square.x, square.y, square.z))
            .ok_or("carcass source is unknown")?;
        let mut record = record.clone();
        let inventory = self
            .inventory
            .corpse_at(square.x, square.y, square.z, identity)
            .ok_or("corpse inventory unavailable")?
            .1;
        record
            .carcass
            .as_mut()
            .ok_or("carcass state missing")?
            .inventory = Some(inventory.encode());
        let record = self.prepare_carcass_mount(at, record)?;
        self.inventory
            .retire_corpse(square, vec![record.write()?])
            .map_err(|_| "could not attach carcass")?;
        self.animals.records.insert(id, record);
        self.tell_carcass_removed((square.x, square.y, square.z), identity);
        self.publish_carcass_mount(at, id);
        Ok(())
    }

    fn tell_carcass_removed(&mut self, at: At, identity: (i16, u8)) {
        let mut remove = identity.0.to_be_bytes().to_vec();
        remove.push(identity.1);
        put_i16(&mut remove, -1);
        remove.push(0);
        self.announce_m8_square(at, PacketType::RemoveCorpseFromMap, remove);
    }

    fn publish_carcass_mount(&mut self, at: At, id: i16) {
        for observer in self.m8_recipients(at, 75.0) {
            if !self.visible_animal(observer, &self.animals.records[&id]) {
                continue;
            }
            self.animal_update(observer, &[id], &[], true);
            self.animals.known.entry(observer).or_default().insert(id);
        }
        self.animals.next_relevance = 0;
    }

    pub(super) fn ground_skeleton(
        &self,
        id: i16,
        record: &mut Record,
        species: &Species,
        square: CorpseSquare,
        extra: &mut Vec<StoreWrite>,
    ) -> Result<Vec<u8>, &'static str> {
        let c = record.carcass.as_mut().ok_or("missing carcass")?;
        // changeRotStage(2 - animalRotStage) preserves the age contribution.
        c.rot_base = Some(2u8.saturating_sub(c.rot_stage));
        c.rot_stage = if self.sandbox.hours_for_corpse_removal <= 0. { 1 } else { 2 };
        c.meat = false;
        c.head = false;
        c.leather = false;
        c.blood = 0.;
        let (corpse, container, age, baseline) = (c.id, c.container, c.death_age, c.baseline());
        let at = (square.x, square.y, square.z);
        let identity = (corpse, lifecycle::DEAD_BODY_TYPE);
        let (_, inventory, _) = self
            .inventory
            .corpse_at(at.0, at.1, at.2, identity)
            .ok_or("missing ground inventory")?;
        let view = record.view_at(id, species, animal::Location::Ground, age, false, self.start);
        let data = record.butchery_data(species, self.world_age);
        let appearance = animal::corpse_appearance(
            &view,
            record.skin(species),
            record.corpse_textures(species),
            corpse,
            container,
            age as f32,
            baseline,
            &data,
        );
        let bytes =
            DeadBody::encode_saved(&appearance, &inventory).map_err(|_| "invalid skeleton")?;
        extra.push(StoreWrite::update_corpse(square, appearance));
        Ok(lifecycle::corpse_packet(
            identity, -1, at.0, at.1, at.2 as i8, &bytes,
        ))
    }

    fn unhang_butchery_body(&mut self, id: i16, at: At) -> Result<(), &'static str> {
        let record = self
            .animals
            .records
            .get(&id)
            .cloned()
            .filter(|record| matches!(record.place, Place::Hook(host) if host == at))
            .ok_or("carcass changed hooks")?;
        let (_, packet) = self.restore_ground_body(id, at, record, Vec::new(), &[])?;
        for known in self.animals.known.values_mut() {
            known.remove(&id);
        }
        self.announce_m8_square(
            at,
            PacketType::AnimalOwnership,
            animal::ownership_deleted(&[id]),
        );
        if let Some(sync) = self.butchery_hook_sync(at, None) {
            self.announce_m8_square(at, PacketType::SyncIsoObject, sync);
        }
        self.announce_m8_square(at, PacketType::AddCorpseToMap, packet);
        Ok(())
    }

    fn restore_ground_body(
        &mut self,
        id: i16,
        at: At,
        mut record: Record,
        mut writes: Vec<StoreWrite>,
        edits: &[ItemEdit],
    ) -> Result<(i16, Vec<u8>), &'static str> {
        let species = self
            .animals
            .species
            .get(&record.kind)
            .ok_or("unknown carcass species")?;
        let carcass = record.carcass.as_mut().ok_or("carcass state missing")?;
        let inventory = ItemContainerData::decode(
            &carcass
                .inventory
                .take()
                .ok_or("carcass inventory missing")?,
        )
        .map_err(|_| "carcass inventory is invalid")?;
        carcass.bleed_due = None;
        carcass.bleed_start = None;
        let corpse = carcass.id;
        let skeleton = carcass.exhausted();
        let container = carcass.container;
        let death_age = carcass.death_age;
        let baseline = carcass.baseline();
        record.place = Place::Dead;
        record.position[2] = at.2 as f32;
        let view = record.view_at(id, species, animal::Location::Ground, death_age, false, self.start);
        let data = record.butchery_data(species, self.world_age);
        let appearance = animal::corpse_appearance(
            &view,
            record.skin(species),
            record.corpse_textures(species),
            corpse,
            container,
            death_age as f32,
            baseline,
            &data,
        );
        let bytes = DeadBody::encode_saved(&appearance, &inventory)
            .map_err(|_| "invalid ground carcass")?;
        let index = i16::try_from(self.inventory.corpses_on(at.0, at.1, at.2))
            .map_err(|_| "too many corpses")?;
        let square = CorpseSquare {
            x: at.0,
            y: at.1,
            z: at.2,
            index,
        };
        if !edits.is_empty() && !skeleton {
            writes.push(record.ground_reward(corpse));
        }
        writes.push(record.write()?);
        self.inventory
            .add_encoded_corpse_with_edits(
                square,
                appearance,
                corpse,
                &inventory,
                writes, edits,
            )
            .map_err(|_| "could not restore carcass to ground")?;
        self.animals.records.insert(id, record);
        let packet = lifecycle::corpse_packet(
            (corpse, lifecycle::DEAD_BODY_TYPE), -1, at.0, at.1, at.2 as i8, &bytes,
        );
        Ok((corpse, packet))
    }

    fn active_hook_users(&self) -> impl Iterator<Item = (At, i16)> + '_ {
        self.timed.iter().filter_map(|pending| {
            let crate::game::Effect::Animal(job) = &pending.effect else { return None };
            let super::Operation::ButcherHook(job) = &job.operation else { return None };
            Some(((job.hook.x, job.hook.y, i32::from(job.hook.z)), pending.online_id))
        })
    }

    // Timed actions own the reservation. Diff after completions so cancellations,
    // replacements and disconnects release their hooks through the same path.
    pub(in crate::game) fn sync_butcher_hook_users(&mut self) {
        if self.timed.is_empty() && self.animals.hook_users.is_empty() {
            return;
        }
        let users = self.active_hook_users().collect();
        if self.animals.hook_users == users {
            return;
        }
        let previous = std::mem::replace(&mut self.animals.hook_users, users);
        let mut changed: Vec<_> = previous.keys().chain(self.animals.hook_users.keys())
            .filter(|at| previous.get(at) != self.animals.hook_users.get(at))
            .copied().collect();
        changed.sort_unstable();
        changed.dedup();
        for at in changed {
            let carcass = self.animals.records.values()
                .find(|r| r.place == Place::Hook(at)).and_then(|r| r.carcass.as_ref());
            if let Some(sync) = self.butchery_hook_sync(at, carcass) {
                self.announce_m8_square(at, PacketType::SyncIsoObject, sync);
            }
        }
    }

    pub(super) fn butchery_hook_sync(&self, at: At, carcass: Option<&Carcass>) -> Option<Vec<u8>> {
        let index = i8::try_from(self.butcher_hook_host(at)?).ok()?;
        let mut out = Vec::new();
        for coordinate in [at.0, at.1, at.2] {
            put_i32(&mut out, coordinate);
        }
        out.extend([index as u8, 1, 0, nec_proto::map_object::CLASS_BUTCHER_HOOK]);
        out.extend(0.0f32.to_be_bytes()); // reserve water
        out.push(0); // no fluid component
        out.push(u8::from(carcass.is_some()));
        if let Some(carcass) = carcass {
            out.extend(carcass.blood.to_be_bytes());
            out.push(u8::from(carcass.bleed_due.is_some()));
            if carcass.bleed_due.is_some() {
                out.extend(carcass.bleed_start.unwrap_or(carcass.blood).to_be_bytes());
            }
        } else {
            out.push(0);
        }
        if let Some(&actor) = self.animals.hook_users.get(&at) {
            out.push(1);
            put_i16(&mut out, actor);
        } else {
            out.push(0);
        }
        Some(out)
    }

    fn publish_butchery(&mut self, id: i16, at: At) {
        let Some(record) = self.animals.records.get(&id) else {
            return;
        };
        let Some(species) = self.animals.species.get(&record.kind) else {
            return;
        };
        let mut data = vec![4]; // MovingObject: IsoAnimal.
        put_i16(&mut data, id);
        data.push(1);
        table::write_save(&record.butchery_data(species, self.world_age), &mut data);
        if let Some(sync) = self.butchery_hook_sync(at, record.carcass.as_ref()) {
            self.announce_m8_square(at, PacketType::SyncIsoObject, sync);
        }
        self.announce_m8_square(at, PacketType::ObjectModData, data);
    }

    pub(super) fn tick_butchery(&mut self) {
        let finished: Vec<_> = self
            .animals
            .records
            .iter()
            .filter_map(|(&id, record)| {
                let Place::Hook(at) = record.place else {
                    return None;
                };
                let carcass = record.carcass.as_ref()?;
                (carcass.exhausted() || carcass.bleed_due.is_some_and(|due| self.world_age >= due))
                    .then_some((id, at))
            })
            .collect();
        for (id, at) in finished {
            let mut record = self.animals.records[&id].clone();
            let Some(carcass) = record.carcass.as_mut() else {
                continue;
            };
            if carcass.exhausted() {
                let _ = self.unhang_butchery_body(id, at);
                continue;
            }
            let Some(due) = carcass.bleed_due else { continue };
            let period = self.bleed_period();
            let steps = 1.0 + ((self.world_age - due) / period).floor();
            carcass.blood = (carcass.blood - steps as f32 * BLOOD_STEP).max(0.0);
            carcass.bleed_due = (carcass.blood > 0.0).then_some(due + steps * period);
            if carcass.exhausted() {
                if self.commit_animal(id, record, &[], Vec::new()).is_ok() {
                    let _ = self.unhang_butchery_body(id, at);
                }
            } else if self.commit_animal(id, record, &[], Vec::new()).is_ok() {
                self.publish_butchery(id, at);
            }
        }
    }
}
