use std::collections::{HashMap, HashSet};

use super::{Effect, Game, Target};
use nec_game::{
    body_damage::Part,
    condition::{has_trait, random_unit},
    inventory::{ItemCatalog, ItemEdit, Reject},
    loot::Rng,
    scripts::ItemScript,
};
use nec_proto::{
    fluid::FluidContainer,
    health::{self, BodyDamage, BodyPart, BANDAGE_MASK, PAIN, PANIC, ZOMBIE_INFECTION},
    inventory::{encode_add_items, encode_remove_items, ContainerId},
    item::ItemRecord,
    timed_action::{HealthAction, HealthArgs, ItemRef, NetTimedAction, ObjectRef, PlayerRef},
    PacketType,
};

mod admin;
pub(super) mod cleaning;
pub(super) mod clothing_extra;
pub(super) mod makeup;
pub(super) mod grooming;
pub(super) mod consumption;
pub(super) mod dump;
pub(super) mod consolidate;
pub(super) mod extinguish;
pub(super) mod dressing_craft;
pub(super) mod crafting;
pub(super) mod evolved;
pub(super) mod laundry;
pub(super) mod take_water;
pub(super) mod fluid_transfer;
#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct MedicalViews {
    requests: HashSet<(i16, i16)>,
    accepted: HashSet<(i16, i16)>,
    viewing: HashMap<(i16, i16), View>,
}

struct View {
    body: BodyDamage,
    overall: [f32; 4],
    next_ms: u64,
}

#[derive(Default)]
struct MedicalTools {
    sewing_needle: bool,
    suture_holder: bool,
    remove_glass: bool,
    remove_bullet: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Job {
    patient: i16,
    part: Option<u8>,
    action: HealthAction,
    item: Option<ItemRef>,
    sheet: Option<ItemRef>,
    water: Option<ObjectRef>,
    recipe: Option<String>,
    apply: bool,
    hand_pain: bool,
    portion: f32,
    duration: i64,
    drink: Option<consumption::DrinkProgress>,
}

impl Job {
    pub(super) fn duration(&self) -> i64 {
        self.duration
    }

    pub(super) fn set_duration(&mut self, duration: i64) {
        self.duration = duration;
    }
}

impl Game {
    fn medical_tools(&mut self, actor: i16) -> MedicalTools {
        let mut tools = MedicalTools::default();
        if let Some(inventory) = self.inventory.player_inventory(actor) {
            for item in inventory.items {
                if let Some(info) = self.inventory.catalog().info(item.registry_id()) {
                    let ty = item_type(&info.full_type);
                    let fallback = matches!(ty, "SutureNeedleHolder" | "Tweezers");
                    tools.sewing_needle |= matches!(ty, "Needle" | "BoneNeedle" | "Needle_Bone")
                        || item_tag(&info.script, "base:sewingneedle");
                    tools.suture_holder |= ty == "SutureNeedleHolder";
                    tools.remove_glass |= fallback || item_tag(&info.script, "base:removeglass");
                    tools.remove_bullet |= fallback || item_tag(&info.script, "base:removebullet");
                }
            }
        }
        tools
    }

    fn medical_range(&self, viewer: i16, patient: i16) -> bool {
        if !self.bodies.contains_key(&viewer)
            || !self.bodies.contains_key(&patient)
            || self.dead.contains(&viewer)
            || self.dead.contains(&patient)
            || self.pending_player_deaths.contains_key(&viewer)
            || self.pending_player_deaths.contains_key(&patient)
        {
            return false;
        }
        if viewer == patient {
            return true;
        }
        let (Some(&(x, y, z)), Some(&(px, py, pz))) =
            (self.positions.get(&viewer), self.positions.get(&patient))
        else {
            return false;
        };
        (x - px).abs() <= 2.0 && (y - py).abs() <= 2.0 && (z - pz).abs() < 1.0
    }

    fn can_wake_other(&self, actor: i16, target: i16) -> bool {
        actor != target
            && self.health_rules.sleep_allowed
            && self.medical_range(actor, target)
            && !self.delayed_exits.contains_key(&target)
            && !self.delayed_exits.contains_key(&actor)
            && self.can_see_player(actor, target)
            && self.bodies[&target].condition.asleep
    }

    pub(super) fn prepare_wake_other(
        &self, actor: i16, request: &nec_proto::timed_action::TimedRequest,
    ) -> Result<Effect, &'static str> {
        use nec_proto::timed_action::{Argument, arguments};
        let args = arguments(&request.arguments).map_err(|_| "invalid wake arguments")?;
        let (Some(Argument::Player(sender, slot)), Some(Argument::Player(target, 255))) =
            (Argument::named(&args, "character"), Argument::named(&args, "otherPlayer"))
        else {
            return Err("missing wake participants");
        };
        if self.slots.get(&actor) != Some(&i16::from(*slot))
            || !self.wire_player_is(actor, *sender)
            || !self.can_wake_other(actor, *target)
        {
            return Err("wake participants unavailable");
        }
        Ok(Effect::WakeOther(*target))
    }

    pub(super) fn finish_wake_other(&mut self, actor: i16, target: i16) {
        if !self.can_wake_other(actor, target) || !self.clear_player_sleep(target) {
            return;
        }
        let (x, y, _) = self.positions[&target];
        // ObjectChangePacket writes player discriminator, online ID and WAKE_UP.
        // Only the owning client can dismiss its sleep fade and local wake deadline.
        let [hi, lo] = target.to_be_bytes();
        let owner = self.connection_owner(target);
        let mut recipients = std::collections::BTreeSet::from([owner]);
        for observer in self.zombie_connections() {
            if observer.relevant_to(x, y, f32::from(observer.relevant_range) * 8.0)
                && self.can_see_player(observer.id, target)
                && (observer.id == actor || self.remote_players.contains(&(observer.id, target)))
            {
                recipients.insert(self.connection_owner(observer.id));
            }
        }
        for id in recipients {
            self.push(Target::Player(id), PacketType::ObjectChange, vec![1, hi, lo, 31]);
        }
    }

    pub(crate) fn on_medical_request(&mut self, kind: PacketType, actor: i16, payload: &[u8]) {
        let Ok((slot, other)) = health::read_medical_request(payload) else {
            return;
        };
        if actor == other || !self.wire_player_is(actor, slot) || !self.bodies.contains_key(&actor)
        {
            return;
        }
        match kind {
            PacketType::RequestMedicalCheck if self.medical_range(actor, other) => {
                self.medical.requests.insert((actor, other));
                self.push(
                    Target::Player(other),
                    kind,
                    health::medical_request(actor, other),
                );
            }
            PacketType::AcceptMedicalCheck if self.medical_range(actor, other) => {
                if self.medical.requests.remove(&(other, actor)) {
                    self.medical.accepted.insert((other, actor));
                    self.push(
                        Target::Player(other),
                        kind,
                        health::medical_request(actor, other),
                    );
                }
            }
            PacketType::RejectMedicalCheck => {
                self.medical.requests.remove(&(other, actor));
            }
            _ => {}
        }
    }

    pub(crate) fn on_medical_subscription(&mut self, viewer: i16, payload: &[u8]) {
        let Ok((operation, slot, subject)) = health::read_medical_subscription(payload) else {
            return;
        };
        if !self.wire_player_is(viewer, slot) {
            return;
        }
        let pair = (viewer, subject);
        match operation {
            0 if self.medical.accepted.contains(&pair) && self.medical_range(viewer, subject) => {
                self.medical.viewing.insert(
                    pair,
                    View {
                        body: BodyDamage::default(),
                        overall: [100.0, 0.0, 0.0, 0.0],
                        next_ms: self.now_ms(),
                    },
                );
            }
            1 => {
                self.medical.viewing.remove(&pair);
            }
            _ => {}
        }
    }

    pub(super) fn forget_medical_life(&mut self, player: i16) {
        self.smoking_relaunch.remove(&player);
        let unaffected = |&(viewer, subject): &(i16, i16)| viewer != player && subject != player;
        self.medical.requests.retain(unaffected);
        self.medical.accepted.retain(unaffected);
        self.medical.viewing.retain(|pair, _| unaffected(pair));
        let canceled: Vec<_> = self.timed.extract_if(.., |pending| {
            matches!(&pending.effect, Effect::Health(job) if job.patient == player || pending.online_id == player)
                || matches!(pending.effect, Effect::WakeOther(target) if target == player || pending.online_id == player)
        }).collect();
        for pending in canceled {
            if pending.online_id != player && !self.dead.contains(&pending.online_id) {
                self.push(
                    Target::Player(pending.online_id),
                    PacketType::NetTimedAction,
                    NetTimedAction::reject(pending.id, pending.online_id).encode(),
                );
            }
        }
    }

    pub(super) fn tick_medical_views(&mut self, now: u64) {
        let pairs: Vec<_> = self.medical.viewing.keys().copied().collect();
        for (viewer, subject) in pairs {
            if !self.medical_range(viewer, subject) {
                self.medical.viewing.remove(&(viewer, subject));
                continue;
            }
            let view = self.medical.viewing.get_mut(&(viewer, subject)).unwrap();
            if now < view.next_ms {
                continue;
            }
            view.next_ms = now + 500;
            let body = &self.bodies[&subject];
            let pain = body.condition.stats[PAIN];
            let moodle = [10.0, 20.0, 50.0, 75.0]
                .into_iter()
                .filter(|threshold| pain > *threshold)
                .count();
            let overall = [
                body.overall(),
                moodle as f32,
                f32::from(u8::from(
                    body.condition
                        .body
                        .parts
                        .iter()
                        .any(|part| part.fake_infected),
                )),
                body.condition.stats[ZOMBIE_INFECTION],
            ];
            if let Some(packet) = health::medical_view(
                viewer,
                subject,
                (&body.condition.body, overall),
                (&view.body, view.overall),
            ) {
                view.body = body.condition.body.clone();
                view.overall = overall;
                self.push(Target::Player(viewer), PacketType::BodyDamageUpdate, packet);
            }
        }
    }

    fn medical_player(&self, sender: i16, reference: PlayerRef) -> Option<i16> {
        if reference.slot == -1 {
            return self
                .bodies
                .contains_key(&reference.id)
                .then_some(reference.id);
        }
        (reference.slot >= 0 && self.slots.get(&sender) == Some(&i16::from(reference.slot)))
            .then_some(sender)
    }

    fn credentialed_item(
        &self,
        actor: i16,
        item: Option<ItemRef>,
    ) -> Result<Option<ItemRef>, &'static str> {
        let Some(mut item) = item else {
            return Ok(None);
        };
        self.resolve_container_player(actor, &mut item.container);
        match item.container {
            ContainerId::PlayerInventory { player }
            | ContainerId::InventoryContainer { player, .. }
                if actor == player =>
            {
                Ok(Some(item))
            }
            _ => Err("health action item is not in the actor's inventory"),
        }
    }

    pub(super) fn prepare_health_action(
        &mut self,
        actor: i16,
        args: HealthArgs,
    ) -> Result<Job, &'static str> {
        if args
            .actor
            .and_then(|reference| self.medical_player(actor, reference))
            != Some(actor)
            || !self.medical_range(actor, actor)
        {
            return Err("invalid health action actor");
        }
        let (patient, part) = if let Some((owner, part)) = args.part {
            let patient = self
                .medical_player(actor, owner)
                .ok_or("invalid body part owner")?;
            if args
                .patient
                .and_then(|reference| self.medical_player(actor, reference))
                != Some(patient)
                || !self.medical_range(actor, patient)
                || (actor != patient && !self.medical.accepted.contains(&(actor, patient)))
            {
                return Err("the actor does not have access to that patient");
            }
            if self.timed.iter().any(|pending| {
                matches!(&pending.effect, Effect::Health(job) if job.patient == patient && job.part == Some(part))
            }) {
                return Err("that body part is already being treated");
            }
            (patient, Some(part))
        } else {
            (actor, None)
        };
        let apply = args.apply.unwrap_or(false);
        let item = self.credentialed_item(actor, args.item)?;
        let sheet = self.credentialed_item(actor, args.sheet)?;
        let mut job = Job {
            patient,
            part,
            action: args.action,
            item,
            sheet,
            water: args.water,
            recipe: args.recipe,
            apply,
            hand_pain: args.hand_pain,
            portion: args.percentage.unwrap_or(1.0),
            duration: 0,
            drink: None,
        };
        if requires_part(job.action) != part.is_some() {
            return Err("the request is missing its body part");
        }
        self.check_health_action(actor, &job)?;
        let condition = self.bodies[&actor].condition.clone();
        let doctor = doctor_level(condition.doctor_xp);
        let doctor = i64::from(doctor);
        let raw = match job.action {
            HealthAction::Bandage
            | HealthAction::Disinfect
            | HealthAction::Plantain
            | HealthAction::Comfrey
            | HealthAction::Garlic => 120 - doctor * 4,
            HealthAction::Stitch => {
                let fast = self.medical_tools(actor).suture_holder
                    || self
                        .treatment_item(&job)
                        .is_ok_and(|(_, info)| item_type(&info.full_type) == "SutureNeedle");
                (if fast { 150 } else { 200 }) - doctor * 4
            }
            HealthAction::Splint => 140 - doctor * 4,
            HealthAction::RemoveGlass => (if job.hand_pain { 300 } else { 150 }) - doctor * 4,
            HealthAction::RemoveBullet | HealthAction::CleanBurn => 250 - doctor * 6,
            HealthAction::CleanBandage => 40,
            HealthAction::Eat | HealthAction::Drink | HealthAction::Pills => {
                self.consumption_duration(&job)
            }
        };
        // The shared timed-action path applies stock adjustMaxTime once.
        job.duration = raw * nec_proto::timed_action::DURATION_UNIT_MS;
        if job.action == HealthAction::Drink {
            job.drink = Some(self.begin_drink(actor, &job)?);
        }
        Ok(job)
    }

    fn lookup_medical_item(&mut self, reference: &ItemRef) -> Option<ItemRecord> {
        self.inventory
            .items_in(&reference.container)
            .ok()?
            .into_iter()
            .find(|item| item.id() == reference.id)
    }

    fn check_health_action(&mut self, actor: i16, job: &Job) -> Result<(), &'static str> {
        if job.action == HealthAction::CleanBandage {
            return self.check_cleaning(job);
        }
        if job.part.is_none() {
            return self.check_consumption(job);
        }
        let part = &self
            .bodies
            .get(&job.patient)
            .ok_or("missing patient")?
            .condition
            .body
            .parts[usize::from(job.part.unwrap())];
        let needs_item = match job.action {
            HealthAction::Bandage if job.apply && !part.bandaged && active_wound(part) => true,
            HealthAction::Bandage if !job.apply && part.bandaged => false,
            HealthAction::Stitch
                if job.apply && part.deep_wounded && !part.stitched && !part.glass =>
            {
                true
            }
            HealthAction::Stitch if !job.apply && part.stitched => false,
            HealthAction::Splint if job.apply && !part.splint && part.fracture_time > 0.0 => true,
            HealthAction::Splint if !job.apply && part.splint => false,
            HealthAction::RemoveGlass if part.glass => false,
            HealthAction::RemoveBullet if part.bullet => false,
            HealthAction::CleanBurn if part.need_burn_wash => true,
            HealthAction::Disinfect if active_wound(part) => true,
            HealthAction::Plantain | HealthAction::Comfrey | HealthAction::Garlic
                if active_wound(part) =>
            {
                true
            }
            _ => return Err("that treatment does not match the wound"),
        };
        let tools = if matches!(
            job.action,
            HealthAction::Stitch | HealthAction::RemoveBullet | HealthAction::RemoveGlass
        ) {
            self.medical_tools(actor)
        } else {
            MedicalTools::default()
        };
        if (job.action == HealthAction::RemoveBullet && !tools.remove_bullet)
            || (job.action == HealthAction::RemoveGlass && !job.hand_pain && !tools.remove_glass)
        {
            return Err("the medic needs suitable extraction tools");
        }
        if needs_item {
            let reference = job.item.as_ref().ok_or("the treatment requires an item")?;
            let record = self
                .lookup_medical_item(reference)
                .ok_or("treatment item is no longer owned")?;
            let info = self
                .inventory
                .catalog()
                .info(record.registry_id())
                .ok_or("unknown treatment item")?;
            let name = info.full_type.as_str();
            let eligible = match job.action {
                HealthAction::Bandage => info.script.bandage_power > 0.0,
                HealthAction::CleanBurn => info.script.bandage_power >= 2.0,
                HealthAction::Stitch => {
                    has_charge(&record)
                        && (item_type(name) == "SutureNeedle"
                            || (tools.sewing_needle
                                && (matches!(name, "Base.Thread" | "Base.Sinew")
                                    || item_tag(&info.script, "base:thread"))))
                }
                HealthAction::Splint => {
                    name == "Base.Splint"
                        || (matches!(
                            name,
                            "Base.Plank"
                                | "Base.TreeBranch"
                                | "Base.TreeBranch2"
                                | "Base.WoodenStick"
                                | "Base.WoodenStick2"
                        ) && job.sheet.is_some())
                }
                HealthAction::Disinfect => {
                    disinfectant(self.inventory.catalog(), &record, &info.script).is_some()
                }
                HealthAction::Plantain => name == "Base.PlantainCataplasm",
                HealthAction::Comfrey => name == "Base.ComfreyCataplasm",
                HealthAction::Garlic => {
                    matches!(name, "Base.GarlicCataplasm" | "Base.WildGarlicCataplasm")
                }
                _ => false,
            };
            if !eligible {
                return Err("the item cannot perform that treatment");
            }
        }
        if let Some(sheet) = &job.sheet {
            if job.item.as_ref().is_some_and(|item| item.id == sheet.id) {
                return Err("a splint requires distinct items");
            }
            let record = self
                .lookup_medical_item(sheet)
                .ok_or("splint sheet is no longer owned")?;
            if self
                .inventory
                .catalog()
                .info(record.registry_id())
                .is_none_or(|info| info.full_type != "Base.RippedSheets")
            {
                return Err("an improvised splint needs a ripped sheet");
            }
        }
        Ok(())
    }

    pub(super) fn finish_health_action(&mut self, actor: i16, job: Job) -> Result<(), Reject> {
        if !self.medical_range(actor, job.patient)
            || (actor != job.patient && !self.medical.accepted.contains(&(actor, job.patient)))
        {
            return Err(refused("patient is outside treatment range"));
        }
        self.check_health_action(actor, &job).map_err(refused)?;
        if job.action == HealthAction::CleanBandage {
            return self.finish_cleaning(actor, job);
        }
        if job.part.is_none() {
            return self.finish_consumption(actor, job);
        }
        let mut patient = self.bodies[&job.patient].clone();
        let part_index = job.part.unwrap();
        let part = &mut patient.condition.body.parts[usize::from(part_index)];
        let previous_part = part.clone();
        let mut edits = Vec::new();
        let actor_state = &self.bodies[&actor].condition;
        let doctor_level = doctor_level(actor_state.doctor_xp);
        let doctor = f32::from(doctor_level);
        let mut rng = self.bite_rng.clone();
        let hemophobic = actor_state
            .traits
            .iter()
            .any(|trait_id| trait_id.eq_ignore_ascii_case("base:hemophobic"));
        let mut xp = 0.0;
        let mut panic = hemophobic;
        let mask = match job.action {
            HealthAction::Bandage => {
                panic &= part.bleeding_time > 0.0;
                if job.apply {
                    let (reference, info) = self.treatment_item(&job)?;
                    let strength = (doctor + 1.0) * (0.5 + (rng.below(1000) as f32 / 2000.0));
                    let life = if info.full_type.contains("Dirty") {
                        0.0
                    } else {
                        info.script.bandage_power + strength
                    };
                    if life > 0.0 && part.bandage_xp {
                        xp = 5.0;
                    }
                    dress_wound(part, life, info.full_type, info.script.alcoholic);
                    edits.push(remove(reference));
                } else {
                    let returned = self
                        .inventory
                        .catalog()
                        .lookup(&part.bandage_type)
                        .and_then(|registry| self.inventory.catalog().info(registry))
                        .and_then(|info| {
                            if part.bandage_life > 0.0 || info.script.reusable_bandage {
                                Some(info.full_type.clone())
                            } else {
                                info.script.replace_on_use.clone()
                            }
                        });
                    if let Some(returned) = returned {
                        edits.push(self.give_medical_item(actor, &returned)?);
                    }
                    expose_wound(part);
                }
                BANDAGE_MASK
            }
            HealthAction::Stitch => {
                if part.stitch_xp {
                    xp = 15.0;
                }
                if job.apply {
                    let (reference, info) = self.treatment_item(&job)?;
                    let needle = item_type(&info.full_type) == "SutureNeedle"
                        || self.medical_tools(actor).suture_holder;
                    edits.push(self.use_medical_item(reference)?);
                    apply_stitch(part, doctor, &mut rng);
                    part.additional_pain += (if needle { 10.0 } else { 20.0 } - doctor).max(0.0);
                } else {
                    remove_stitch(part, &mut rng);
                    part.additional_pain += (5.0 - doctor).max(0.0);
                }
                if rng.below((5.0 + doctor * 2.5) as u32) == 0 {
                    part.infected_wound = true;
                }
                0x00570188
            }
            HealthAction::Splint => {
                panic = false;
                if job.apply {
                    if part.splint_xp {
                        xp = 15.0;
                    }
                    let (reference, info) = self.treatment_item(&job)?;
                    if let Some(sheet) = job.sheet.clone() {
                        edits.push(remove(sheet));
                    }
                    edits.push(remove(reference));
                    part.splint_factor = (doctor + 1.0) / 2.0;
                    part.splint_item = info.full_type;
                    part.splint_xp = false;
                } else {
                    if part.splint_item != "Base.Splint" && !part.splint_item.is_empty() {
                        edits.push(self.give_medical_item(actor, "Base.RippedSheets")?);
                    }
                    if !part.splint_item.is_empty() {
                        edits.push(self.give_medical_item(actor, &part.splint_item)?);
                    }
                    part.splint_factor = 0.0;
                    part.splint_item.clear();
                }
                part.splint = job.apply;
                0x430000000
            }
            HealthAction::Disinfect => {
                panic = false;
                let (reference, info) = self.treatment_item(&job)?;
                let record = self
                    .lookup_medical_item(&reference)
                    .ok_or_else(|| refused("disinfectant disappeared"))?;
                let (fluid, power) = disinfectant(self.inventory.catalog(), &record, &info.script)
                    .ok_or_else(|| refused("invalid disinfectant state"))?;
                if let Some(mut fluid) = fluid {
                    let remaining = (f64::from(fluid.amount()) - DISINFECTANT_VOLUME) as f32;
                    fluid
                        .adjust_amount(remaining)
                        .ok_or_else(|| refused("could not consume disinfectant"))?;
                    let next = fluid
                        .write_item(&record)
                        .ok_or_else(|| refused("could not update disinfectant"))?;
                    edits.push(consumption::edited(reference, next));
                } else {
                    edits.push(self.use_medical_item(reference)?);
                }
                part.alcohol_level += power;
                if !self.player_health_cheat(actor) {
                    part.additional_pain += power * 13.0 - doctor / 2.0;
                }
                0x00608200
            }
            HealthAction::RemoveGlass => {
                xp = 15.0;
                part.glass = false;
                part.additional_pain += 30.0 - doctor + if job.hand_pain { 30.0 } else { 0.0 };
                0x00480000
            }
            HealthAction::RemoveBullet => {
                xp = 20.0;
                let condition = &self.bodies[&job.patient].condition;
                let wound_base = if has_trait(condition, "fasthealer") {
                    12.0
                } else if has_trait(condition, "slowhealer") {
                    22.0
                } else {
                    17.0
                };
                let severity = match self.sandbox.injury_severity {
                    1 => 0.5,
                    3 => 1.5,
                    _ => 1.0,
                };
                remove_bullet(
                    part,
                    Part::ALL[usize::from(part_index)],
                    wound_base,
                    doctor_level,
                    severity,
                    &mut rng,
                );
                part.additional_pain += 80.0 - doctor;
                0x40460108
            }
            HealthAction::CleanBurn => {
                xp = 10.0;
                part.need_burn_wash = false;
                part.last_burn_wash = part.burn_time;
                part.additional_pain += 60.0 - doctor;
                edits.push(self.use_medical_item(job.item.clone().unwrap())?);
                0x380400000
            }
            HealthAction::Plantain | HealthAction::Comfrey | HealthAction::Garlic => {
                panic &= part.bleeding_time > 0.0;
                edits.push(remove(job.item.clone().unwrap()));
                let power = 10.0 + (doctor + 1.0) * (0.5 + rng.below(1000) as f32 / 2000.0);
                match job.action {
                    HealthAction::Plantain => {
                        part.plantain = power;
                        0x0000000800000000
                    }
                    HealthAction::Comfrey => {
                        part.comfrey = power;
                        0x0000001000000000
                    }
                    _ => {
                        part.garlic = power;
                        0x0000002000000000
                    }
                }
            }
            _ => return Err(refused("invalid treatment")),
        };
        let supplemental = if matches!(
            job.action,
            HealthAction::Stitch | HealthAction::RemoveBullet
        ) {
            wound_sync_extras(part, &previous_part) & !mask
        } else {
            0
        };
        let mut additional = (job.patient != actor).then(|| self.bodies[&actor].clone());
        let actor_body = additional.as_mut().unwrap_or(&mut patient);
        self.award_xp(actor, &mut actor_body.condition, "Doctor", xp);
        if panic {
            actor_body.condition.stats[PANIC] =
                (actor_body.condition.stats[PANIC] + 50.0).min(100.0);
        }
        let hands = self.hands_after_edits(actor, &edits);
        let mut records = Vec::new();
        if let Some(body) = &additional {
            records.extend(self.profile_write(job.patient, &patient));
            records.extend(self.profile_write_with_hands(actor, body, hands));
        } else {
            records.extend(self.profile_write_with_hands(actor, &patient, hands));
        }
        let update = patient
            .condition
            .body
            .part_sync(job.patient, part_index, mask);
        let extra_update = (supplemental != 0).then(|| {
            patient
                .condition
                .body
                .part_sync(job.patient, part_index, supplemental)
        });
        let edits = self.inventory.commit_item_edits(&edits, records)?;
        self.bite_rng = rng;
        self.bodies.insert(job.patient, patient);
        if let Some(body) = additional {
            self.bodies.insert(actor, body);
        }
        self.send_medical_edits(actor, edits);
        self.publish_edited_hands(actor, hands);
        self.push(
            Target::Player(job.patient),
            PacketType::BodyPartSync,
            update,
        );
        if let Some(update) = extra_update {
            self.push(
                Target::Player(job.patient),
                PacketType::BodyPartSync,
                update,
            );
        }
        if xp > 0.0 {
            self.push(
                Target::Player(actor),
                PacketType::PlayerXp,
                self.bodies[&actor].condition.player_xp(actor),
            );
        }
        if panic {
            let mut packet = actor.to_be_bytes().to_vec();
            packet.extend(0x100i32.to_be_bytes());
            packet.extend(self.bodies[&actor].condition.stats[PANIC].to_be_bytes());
            self.push(Target::Player(actor), PacketType::SyncPlayerStats, packet);
        }
        self.sync_carry_change(job.patient);
        if actor != job.patient {
            self.sync_carry_change(actor);
        }
        Ok(())
    }

    fn treatment_item(
        &mut self,
        job: &Job,
    ) -> Result<(ItemRef, nec_game::inventory::ItemInfo), Reject> {
        let reference = job
            .item
            .clone()
            .ok_or_else(|| refused("missing treatment item"))?;
        let record = self
            .lookup_medical_item(&reference)
            .ok_or_else(|| refused("treatment item disappeared"))?;
        let info = self
            .inventory
            .catalog()
            .info(record.registry_id())
            .cloned()
            .ok_or_else(|| refused("unknown treatment item"))?;
        Ok((reference, info))
    }

    fn give_medical_item(&mut self, actor: i16, name: &str) -> Result<ItemEdit, Reject> {
        let registry = self
            .inventory
            .catalog()
            .lookup(name)
            .ok_or_else(|| refused("unknown treatment result"))?;
        let id = self.inventory.allocate_container_id();
        let item = self
            .inventory
            .build_item(registry, id)
            .ok_or_else(|| refused("could not construct treatment result"))?;
        Ok(ItemEdit {
            container: ContainerId::PlayerInventory { player: actor },
            remove: None,
            insert: Some(item),
        })
    }

    pub(super) fn use_medical_item(&mut self, item: ItemRef) -> Result<ItemEdit, Reject> {
        let record = self
            .lookup_medical_item(&item)
            .ok_or_else(|| refused("treatment item disappeared"))?;
        let remaining = record
            .base_fields()
            .and_then(|fields| fields.uses)
            .unwrap_or(1)
            - 1;
        if remaining <= 0 {
            let replacement = self
                .inventory
                .catalog()
                .info(record.registry_id())
                .and_then(|info| info.script.replace_on_use.clone());
            if let Some(replacement) = replacement {
                let actor = match item.container {
                    ContainerId::PlayerInventory { player }
                    | ContainerId::InventoryContainer { player, .. } => player,
                    _ => return Err(refused("medical item lacks an owner")),
                };
                if let Some(record) = self.give_medical_item(actor, &replacement)?.insert {
                    return Ok(consumption::edited(item, record));
                }
            }
            return Ok(remove(item));
        }
        let record = self.inventory.catalog()
            .with_item_uses(&record, remaining)
            .ok_or_else(|| refused("unknown use-count encoding"))?;
        Ok(ItemEdit {
            container: item.container,
            remove: Some(item.id),
            insert: Some(record),
        })
    }

    fn commit_wear_edits(
        &mut self,
        actor: i16,
        edits: Vec<ItemEdit>,
        worn: Vec<nec_proto::equip::WornGarment>,
        hands: (i32, i32),
    ) -> Result<(), Reject> {
        use super::saved_worn_indices;
        let mut inv = self
            .inventory
            .player_inventory(actor)
            .ok_or(Reject::NotInSource)?;
        for edit in &edits {
            if let Some(id) = edit.remove {
                let i = inv
                    .items
                    .iter()
                    .position(|it| it.id() == id)
                    .ok_or(Reject::NotInSource)?;
                inv.items.remove(i);
            }
            inv.items.extend(edit.insert.clone());
        }
        let profile = self
            .bodies
            .get(&actor)
            .and_then(|body| self.profile_write_with_hands(actor, body, hands))
            .ok_or_else(|| refused("missing worn item profile"))?;
        let indices = saved_worn_indices(&inv.items, &worn);
        self.inventory
            .set_player_wear(actor, inv.clone(), &indices, vec![profile])?;
        self.send_medical_edits(actor, edits);
        self.publish_edited_hands(actor, hands);
        self.publish_worn(actor, &inv.items, worn);
        Ok(())
    }

    pub(super) fn hands_after_edits(&self, actor: i16, edits: &[ItemEdit]) -> (i32, i32) {
        let (primary, secondary) = self.hands.get(&actor).copied().unwrap_or((-1, -1));
        let remap = |held| {
            edits
                .iter()
                .find(|edit| edit.remove == Some(held))
                .map_or(held, |edit| {
                    edit.insert.as_ref().map(ItemRecord::id).unwrap_or(-1)
                })
        };
        (remap(primary), remap(secondary))
    }

    pub(super) fn publish_edited_hands(&mut self, actor: i16, hands: (i32, i32)) {
        if self.hands.insert(actor, hands) != Some(hands) {
            self.send_equip(actor, Target::Near);
        }
    }

    pub(super) fn send_medical_edits(&mut self, actor: i16, edits: Vec<ItemEdit>) {
        let target = Target::Player(actor);
        for edit in edits {
            if let (Some(old), Some(item)) = (edit.remove, &edit.insert) {
                if old == item.id() && item.food().is_none() {
                    if let Some(info) = self.inventory.catalog().info(item.registry_id()) {
                        let stats = consumption::item_stats(&edit.container, item, &info.script);
                        self.push(target, PacketType::ItemStats, stats);
                        continue;
                    }
                }
                if old != item.id() {
                    self.push(
                        target,
                        PacketType::ReplaceInventoryItemInContainer,
                        nec_proto::inventory::replace_item(&edit.container, old, item),
                    );
                    continue;
                }
            }
            if let Some(id) = edit.remove {
                self.push(
                    target,
                    PacketType::RemoveInventoryItemFromContainer,
                    encode_remove_items(&edit.container, &[id]),
                );
            }
            if let Some(item) = edit.insert {
                self.push(
                    target,
                    PacketType::AddInventoryItemToContainer,
                    encode_add_items(&edit.container, &[item]),
                );
            }
        }
    }
}

fn item_type(full_type: &str) -> &str {
    full_type
        .rsplit_once('.')
        .map_or(full_type, |(_, name)| name)
}

fn item_tag(script: &ItemScript, tag: &str) -> bool {
    script.tags.iter().any(|item_tag| item_tag == tag)
}

fn requires_part(action: HealthAction) -> bool {
    !matches!(
        action,
        HealthAction::Eat | HealthAction::Drink | HealthAction::Pills | HealthAction::CleanBandage
    )
}

fn active_wound(part: &BodyPart) -> bool {
    part.scratch_time > 0.0
        || part.cut_time > 0.0
        || part.bite_time > 0.0
        || part.bleeding_time > 0.0
        || part.deep_wound_time > 0.0
        || part.burn_time > 0.0
        || part.fracture_time > 0.0
        || part.bullet
        || part.glass
        || part.stitched
}

// Stock Lua compares the Java float with a double literal before choosing a dose.
const DISINFECTANT_VOLUME: f64 = 0.15;

fn has_charge(record: &ItemRecord) -> bool {
    record
        .base_fields()
        .is_some_and(|base| base.uses.unwrap_or(1) > 0)
}

fn disinfectant(
    catalog: &ItemCatalog,
    record: &ItemRecord,
    script: &ItemScript,
) -> Option<(Option<FluidContainer>, f32)> {
    if let Some(fluid) = consumption::item_fluid(record, script) {
        let volume = fluid.amount();
        if f64::from(volume) <= DISINFECTANT_VOLUME || !volume.is_finite() {
            return None;
        }
        let alcohol = fluid.ingredients().try_fold(0.0, |total, (name, volume)| {
            let properties = catalog.fluid_properties(name?)?;
            Some(total + properties.alcohol * volume)
        })?;
        let concentration = alcohol / volume;
        return (concentration.is_finite() && concentration + 0.001 >= 0.4)
            .then_some((Some(fluid), 4.0 * concentration));
    }
    (script.fluid.is_none()
        && script.kind == "drainable"
        && script.alcohol_power == 4.0
        && has_charge(record))
    .then_some((None, script.alcohol_power))
}

fn uniform(rng: &mut Rng, a: f32, b: f32) -> f32 {
    if a == b {
        a
    } else {
        a.min(b) + (a - b).abs() * random_unit(rng)
    }
}

fn apply_stitch(part: &mut BodyPart, doctor: f32, rng: &mut Rng) {
    part.bleeding_time = 0.0;
    part.bleeding = false;
    part.deep_wound_time = 0.0;
    part.deep_wounded = false;
    part.stitch_xp = false;
    part.stitched = true;
    part.stitch_time = ((1.0 + doctor) / 2.0) * uniform(rng, 2.0, 5.0);
}

pub(super) fn mark_deep_wound(part: &mut BodyPart) {
    part.deep_wounded = true;
    part.bleeding = true;
    part.bleeding_stemmed = false;
    part.cauterized = false;
    part.bandaged = false;
    part.stitched = false;
}

pub(super) fn remove_stitch(part: &mut BodyPart, rng: &mut Rng) {
    let stitch_time = part.stitch_time;
    part.stitched = false;
    part.stitch_time = 0.0;
    if stitch_time < 40.0 {
        part.deep_wound_time = uniform(rng, 10.0, stitch_time);
        part.bleeding_time = uniform(rng, 10.0, stitch_time);
        mark_deep_wound(part);
    } else {
        part.scratch_time = uniform(rng, 2.0, stitch_time - 40.0).min(100.0);
        part.scratched = true;
        if !part.deep_wounded {
            part.deep_wound_time = 0.0;
        }
    }
}

fn remove_bullet(
    part: &mut BodyPart,
    location: Part,
    wound_base: f32,
    doctor_level: u8,
    severity: f32,
    rng: &mut Rng,
) {
    part.deep_wound_time =
        (uniform(rng, wound_base, wound_base + 6.0) - f32::from(doctor_level / 2)) * severity;
    mark_deep_wound(part);
    part.bullet = false;
    part.bleeding_time = generated_bleeding_time(part, location, severity, rng);
    part.bleeding = part.bleeding_time > 0.0;
}

pub(super) fn generated_bleeding_time(
    part: &BodyPart,
    location: Part,
    severity: f32,
    rng: &mut Rng,
) -> f32 {
    // Stock BodyPart.generateBleeding rolls once for each active wound type.
    let mut bleeding = 0.0;
    for (active, min, max) in [
        (
            part.scratched,
            part.scratch_time * 0.3,
            part.scratch_time * 0.6,
        ),
        (part.cut, part.cut_time * 0.7, part.cut_time),
        (
            part.burn_time > 0.0,
            part.burn_time * 0.3,
            part.burn_time * 0.6,
        ),
        (part.deep_wounded, part.deep_wound_time * 0.7, part.deep_wound_time),
        (part.glass, 5.0, 10.0),
        (part.bullet, 5.0, 10.0),
        (part.bitten, 7.5, 15.0),
    ] {
        if active {
            bleeding += uniform(rng, min, max);
        }
    }
    bleeding * severity * location.bleeding_modifier()
}

// These stock setter effects are outside at least one of the action masks.
fn wound_sync_extras(part: &BodyPart, prior: &BodyPart) -> u64 {
    [
        (2, part.bandaged != prior.bandaged),
        (5, part.bleeding_stemmed != prior.bleeding_stemmed),
        (6, part.cauterized != prior.cauterized),
        (7, part.scratched != prior.scratched),
        (8, part.stitched != prior.stitched),
        (13, part.scratch_time != prior.scratch_time),
        (26, part.stitch_xp != prior.stitch_xp),
    ]
    .into_iter()
    .filter(|&(_, changed)| changed)
    .fold(0, |mask, (tag, _)| mask | (1 << (tag - 1)))
}

fn dress_wound(part: &mut BodyPart, life: f32, kind: String, alcohol: bool) {
    part.bandaged = true;
    part.bleeding = false;
    part.bitten = false;
    part.scratched = false;
    part.cut = false;
    part.stitched = false;
    part.deep_wounded = false;
    part.bandage_life = life;
    part.bandage_type = kind;
    part.alcoholic_bandage = alcohol && life > 0.0;
    part.bandage_xp = false;
}

pub(super) fn expose_wound(part: &mut BodyPart) {
    part.bandaged = false;
    part.bleeding = part.bleeding_time > 0.0;
    part.bitten = part.bite_time > 0.0;
    part.scratched = part.scratch_time > 0.0;
    part.cut = part.cut_time > 0.0;
    part.stitched = part.stitch_time > 0.0;
    part.deep_wounded = part.deep_wound_time > 0.0;
    part.bandage_life = 0.0;
    part.bandage_type.clear();
    part.alcoholic_bandage = false;
}

fn doctor_level(xp: f32) -> u8 {
    nec_proto::health::perk_level(xp, false)
}

fn remove(item: ItemRef) -> ItemEdit {
    ItemEdit {
        container: item.container,
        remove: Some(item.id),
        insert: None,
    }
}

fn refused(reason: &'static str) -> Reject {
    Reject::Storage(reason.into())
}
