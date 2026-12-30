//! Inventory-backed stock reload and firearm part actions.

use super::{Effect, Game, Outgoing, Target};
use nec_game::inventory::{ItemCatalog, ItemEdit, ItemInfo, Reject};
pub(super) use nec_game::item_build::adjust_part_fields;
use nec_game::scripts::ItemScript;
use nec_proto::firearm::{self, SpentRounds};
use nec_proto::inventory::ContainerId;
use nec_proto::item::ItemRecord;
use nec_proto::tails::WeaponTail;
use nec_proto::timed_action::{arguments, Argument, ItemRef, TimedRequest};
use nec_proto::PacketType;

#[derive(Clone, Debug, PartialEq)]
enum Operation {
    LoadMagazine,
    UnloadMagazine,
    Insert(ItemRef),
    Eject,
    LoadGun,
    UnloadGun,
    Rack,
    Chamber,
    Mount(ItemRef),
    Detach(String),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Job {
    item: ItemRef,
    operation: Operation,
    started_ms: u64,
    duration: i64,
    interval: u64,
    finish_wait: u64,
    clear_spent: bool,
    finishing: bool,
}

impl Job {
    pub(super) fn handles(kind: &str) -> bool {
        matches!(
            kind,
            "ISLoadBulletsInMagazine"
                | "ISUnloadBulletsFromMagazine"
                | "ISInsertMagazine"
                | "ISEjectMagazine"
                | "ISReloadWeaponAction"
                | "ISUnloadBulletsFromFirearm"
                | "ISRackFirearm"
                | "ISChamberRound"
                | "ISUpgradeWeapon"
                | "ISRemoveWeaponUpgrade"
        )
    }

    pub(super) fn duration(&self) -> i64 {
        self.duration
    }

    pub(super) fn rack_start(&self, weapon: i32) -> Option<u64> {
        (self.operation == Operation::Rack && self.item.id == weapon).then_some(self.started_ms)
    }

    pub(super) fn first_delay(&self) -> u64 {
        if self.clear_spent {
            0
        } else {
            self.interval
        }
    }

    fn references(&self, id: i32) -> bool {
        self.item.id == id
            || matches!(&self.operation, Operation::Insert(item) | Operation::Mount(item) if item.id == id)
    }
}

impl Operation {
    fn loose_magazine(&self) -> bool {
        matches!(self, Self::LoadMagazine | Self::UnloadMagazine)
    }

    fn mount(&self) -> bool {
        matches!(self, Self::Mount(_) | Self::Detach(_))
    }
}

impl Game {
    pub(super) fn prepare_firearm_action(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        if !self.firearm_actor_ready(actor) {
            return Err("firearm actor is unavailable");
        }
        let args = arguments(&request.arguments).map_err(|_| "invalid firearm arguments")?;
        if !matches!(Argument::named(&args, "character"), Some(Argument::Player(id, slot))
            if (*slot == u8::MAX && *id == actor) || self.slots.get(&actor) == Some(&i16::from(*slot)))
        {
            return Err("firearm action names another actor");
        }
        let reference = |key| {
            let Some(Argument::Item(container, id)) = Argument::named(&args, key) else {
                return Err("missing firearm item");
            };
            let mut container = container.clone();
            self.resolve_container_player(actor, &mut container);
            match container {
                ContainerId::PlayerInventory { player }
                | ContainerId::InventoryContainer { player, .. }
                    if player == actor =>
                {
                    Ok(ItemRef { container, id: *id })
                }
                _ => Err("firearm item does not belong to the actor"),
            }
        };
        let operation = match request.kind.as_str() {
            "ISLoadBulletsInMagazine" => Operation::LoadMagazine,
            "ISUnloadBulletsFromMagazine" => Operation::UnloadMagazine,
            "ISInsertMagazine" => Operation::Insert(reference("magazine")?),
            "ISEjectMagazine" => Operation::Eject,
            "ISReloadWeaponAction" => Operation::LoadGun,
            "ISUnloadBulletsFromFirearm" => Operation::UnloadGun,
            "ISChamberRound" => Operation::Chamber,
            "ISRackFirearm" => Operation::Rack,
            "ISUpgradeWeapon" => Operation::Mount(reference("part")?),
            "ISRemoveWeaponUpgrade" => match Argument::named(&args, "partType") {
                Some(Argument::Text(slot)) if !slot.is_empty() && slot.len() <= 64 => {
                    Operation::Detach(slot.clone())
                }
                _ => return Err("missing firearm part slot"),
            },
            _ => return Err("unsupported firearm action"),
        };
        let item = reference(if operation.loose_magazine() {
            "magazine"
        } else if operation.mount() {
            "weapon"
        } else {
            "gun"
        })?;
        if self.timed.iter().any(|action| {
            action.online_id == actor
                && matches!(&action.effect,
            Effect::Firearm(job) if !job.finishing && (job.references(item.id) || matches!(&operation,
                Operation::Insert(other) | Operation::Mount(other) if job.references(other.id))))
        }) {
            return Err("the firearm item already has an active action");
        }
        let (record, info) = self
            .live_firearm_item(actor, &item, &operation)
            .map_err(|_| "invalid firearm item")?;
        if operation.mount() {
            self.change_weapon_part(
                actor,
                &mut record.weapon().ok_or("missing weapon tail")?,
                &info,
                &operation,
            )
            .map_err(|_| "invalid firearm part operation")?;
        } else {
            let ammo = self
                .inventory
                .catalog()
                .ammo_registry(&info.script)
                .ok_or("unsupported ammunition type")?;
            capacity(&info.script, &record).map_err(|_| "invalid saved ammo count")?;
            match &operation {
                Operation::Chamber => {
                    if !info.script.weapon.can_chamber_round
                        || !info.script.weapon.have_chamber.unwrap_or(true)
                        || record.weapon().is_none_or(|tail| tail.round_chambered)
                        || self.loose_ammo(actor, ammo, 1).is_empty()
                    {
                        return Err("manual chamber is unavailable");
                    }
                }
                Operation::Insert(magazine) => {
                    let clip = self
                        .own_inventory_item(actor, &magazine.container, magazine.id)
                        .ok_or("magazine is no longer owned")?;
                    let (registry, clip_info) = self
                        .compatible_magazine(&info.script, ammo)
                        .map_err(|_| "unsupported firearm magazine")?;
                    if registry != clip.registry_id()
                        || record.weapon().is_none_or(|tail| tail.contains_clip)
                        || record.current_ammo_count() != Some(0)
                    {
                        return Err("incompatible or already inserted magazine");
                    }
                    self.magazine_capacity(actor, magazine, &clip, &clip_info)
                        .map_err(|_| "invalid magazine record")?;
                }
                Operation::Eject if record.weapon().is_none_or(|tail| !tail.contains_clip) => {
                    return Err("the firearm has no magazine")
                }
                Operation::LoadGun | Operation::UnloadGun
                    if info.script.weapon.magazine_type.is_some() =>
                {
                    return Err("external-feed weapon requires a magazine action")
                }
                _ => {}
            }
        }
        let rack = matches!(operation, Operation::Rack);
        let (interval, finish_wait) = match operation {
            Operation::LoadMagazine | Operation::UnloadMagazine => (500, 50),
            Operation::Insert(_) => (1500, 0),
            Operation::Eject => (1200, 0),
            Operation::LoadGun => (
                match info.script.weapon.reload_type.as_deref() {
                    Some("shotgun") => 833,
                    Some("revolver") => 950,
                    Some("boltactionnomag") => 590,
                    Some("doublebarrelshotgun") => 2500,
                    _ => 1000,
                },
                0,
            ),
            Operation::UnloadGun => (500, 0),
            // Dedicated NetTimedAction.update is empty. Only complete()
            // commits the round, unlike the local Lua midpoint animation.
            Operation::Chamber => (2000, 0),
            Operation::Rack => (
                100,
                match info.script.weapon.reload_type.as_deref() {
                    Some("boltaction") => 500,
                    _ => 1100,
                },
            ),
            Operation::Mount(_) | Operation::Detach(_) => (1_000, 0),
        };
        let (interval, finish_wait, duration) = if operation.mount() {
            (interval, finish_wait, interval as i64)
        } else {
            let speed = self.reload_speed(actor, rack);
            let scaled = |ms| (f64::from(ms) / speed).round() as u64;
            let interval = scaled(interval as i32);
            let finish_wait = scaled(finish_wait as i32);
            let duration = if operation == Operation::Chamber {
                (interval + finish_wait) as i64
            } else {
                -1
            };
            (interval, finish_wait, duration)
        };
        let clear_spent = matches!(operation, Operation::Rack | Operation::LoadGun)
            && self.firearm_spent.contains_key(&(actor, item.id));
        Ok(Job {
            item,
            operation,
            started_ms: self.now_ms(),
            duration,
            interval,
            finish_wait,
            clear_spent,
            finishing: false,
        })
    }

    fn firearm_actor_ready(&self, actor: i16) -> bool {
        self.positions.contains_key(&actor)
            && !self.dead.contains(&actor)
            && !self.pending_player_deaths.contains_key(&actor)
    }

    fn reload_speed(&mut self, actor: i16, rack: bool) -> f64 {
        let panic = self
            .bodies
            .get(&actor)
            .map_or(0.0, |body| body.condition.stats[nec_proto::health::PANIC]);
        let panic_level = nec_game::condition::panic_level(panic);
        let level = self
            .bodies
            .get(&actor)
            .map_or(0, |body| body.condition.skill_level("Reloading"));
        let mut speed = if rack {
            0.8 + 0.04 * f64::from(level)
        } else {
            0.8 + 0.10 * f64::from(level) - 0.05 * panic_level as f64
        };
        if self.has_reload_bonus(actor) {
            speed *= 1.15;
        }
        if self.driver_vehicle(actor).is_some() {
            speed * 0.8
        } else {
            speed
        }
    }

    // ISReloadWeaponAction.setReloadSpeed branches on the primary item,
    // including when the timed action itself references a loose magazine.
    fn has_reload_bonus(&mut self, actor: i16) -> bool {
        let Some(&(primary, _)) = self.hands.get(&actor) else {
            return false;
        };
        let Some(root) = self.inventory.player_inventory(actor) else {
            return false;
        };
        let catalog = self.inventory.catalog();
        let Some(held) = root
            .items
            .iter()
            .find(|item| item.id() == primary)
            .and_then(|item| catalog.info(item.registry_id()))
        else {
            return false;
        };
        let (tag, strap) = if held.script.ammo_type.as_deref() == Some("base:shotgun_shells") {
            ("base:reloadfastshells", Some("AmmoStrap_Shells"))
        } else if held.script.weapon.magazine_type.is_some() {
            ("base:reloadfastmagazines", None)
        } else {
            ("base:reloadfastbullets", Some("AmmoStrap_Bullets"))
        };
        root.items.iter().any(|item| {
            self.craft_item_is_worn_or_equipped(actor, item.id())
                && catalog.info(item.registry_id()).is_some_and(|info| {
                    info.script.tags.iter().any(|t| t == tag)
                        || (strap.is_some()
                            && info.script.clothing_item.as_deref() == strap
                            && self
                                .worn_garments
                                .get(&actor)
                                .is_some_and(|worn| worn.iter().any(|g| g.item_id == item.id())))
                })
        })
    }

    fn live_firearm_item(
        &mut self,
        actor: i16,
        reference: &ItemRef,
        operation: &Operation,
    ) -> Result<(ItemRecord, ItemInfo), Reject> {
        if !self.firearm_actor_ready(actor) {
            return Err(Reject::Unsupported("firearm actor is unavailable"));
        }
        let record = self
            .own_inventory_item(actor, &reference.container, reference.id)
            .ok_or(Reject::NotInSource)?;
        let info = self
            .inventory
            .catalog()
            .info(record.registry_id())
            .cloned()
            .ok_or(Reject::Unsupported("unknown firearm script"))?;
        if operation.loose_magazine() {
            self.magazine_capacity(actor, reference, &record, &info)?;
        } else {
            if info.script.kind != "weapon" || record.weapon().is_none() {
                return Err(Reject::Unsupported("the item has no supported weapon save"));
            }
            if !operation.mount()
                && self.hands.get(&actor).map(|hands| hands.0) != Some(record.id())
            {
                return Err(Reject::Unsupported("firearm must be in the primary hand"));
            }
        }
        Ok((record, info))
    }

    fn magazine_capacity(
        &self,
        actor: i16,
        reference: &ItemRef,
        record: &ItemRecord,
        info: &ItemInfo,
    ) -> Result<i32, Reject> {
        if info.script.kind != "normal"
            || self
                .inventory
                .catalog()
                .ammo_registry(&info.script)
                .is_none()
            || firearm::magazine_fields(
                actor,
                &reference.container,
                record,
                info.script.condition_max,
                info.script.weight,
            )
            .is_none()
        {
            return Err(Reject::Unsupported("unsupported magazine record"));
        }
        capacity(&info.script, record)
    }

    pub(super) fn advance_firearm_action(
        &mut self,
        actor: i16,
        job: &mut Job,
    ) -> Result<Option<u64>, Reject> {
        if job.finishing {
            return Ok(None);
        }
        let (record, info) = self.live_firearm_item(actor, &job.item, &job.operation)?;
        let mut tail = record.weapon().filter(|_| !job.operation.loose_magazine());
        let mut spent = self
            .firearm_spent
            .get(&(actor, record.id()))
            .copied()
            .unwrap_or_default();
        if job.clear_spent {
            if spent.count > 0 {
                spent.count = 0;
            } else {
                spent.chambered = false;
            }
            self.commit_firearm_step(
                actor,
                &job.item,
                record,
                tail,
                spent,
                Vec::new(),
                false,
                None,
            )?;
            job.clear_spent = false;
            return Ok(Some(job.interval));
        }
        if job.operation.mount() {
            let tail = tail.as_mut().expect("known weapon");
            let edits = self.change_weapon_part(actor, tail, &info, &job.operation)?;
            let updated = record
                .with_weapon(tail)
                .ok_or(Reject::Unsupported("invalid weapon tail"))?;
            let hands = self.hands.get(&actor).copied();
            self.commit_firearm_step(
                actor,
                &job.item,
                updated,
                Some(tail.clone()),
                spent,
                edits,
                matches!(job.operation, Operation::Mount(_)),
                None,
            )?;
            // Mounted parts change the held model. Ordinary round updates
            // are private to the wielder (LuaManager.syncHandWeaponFields).
            if hands.is_some_and(|pair| pair.0 == job.item.id)
                && hands == self.hands.get(&actor).copied()
            {
                self.send_equip(actor, Target::OthersOfPlayer(actor));
            }
            return Ok(None);
        }

        let max_ammo = capacity(&info.script, &record)?;
        let ammo = self
            .inventory
            .catalog()
            .ammo_registry(&info.script)
            .ok_or(Reject::Unsupported("unsupported ammunition type"))?;
        let original = record
            .current_ammo_count()
            .ok_or(Reject::Unsupported("invalid ammo count"))?;
        let mut count = original;
        let mut edits = Vec::new();
        let mut more = false;
        let mut rng = self.bite_rng.clone();
        match &job.operation {
            Operation::LoadMagazine | Operation::LoadGun => {
                if matches!(job.operation, Operation::LoadGun)
                    && info.script.weapon.magazine_type.is_some()
                {
                    return Err(Reject::Unsupported(
                        "external-feed weapon requires a magazine",
                    ));
                }
                let batch = if info.script.weapon.insert_all_rounds {
                    max_ammo - count
                } else {
                    1.min(max_ammo - count)
                };
                let mut rounds = self.loose_ammo(actor, ammo, (batch + 1) as usize);
                more = rounds.len() > batch as usize && count + batch < max_ammo;
                rounds.truncate(batch as usize);
                count += rounds.len() as i32;
                edits.extend(rounds.into_iter().map(removal));
            }
            Operation::UnloadMagazine | Operation::UnloadGun => {
                if matches!(job.operation, Operation::UnloadGun)
                    && info.script.weapon.magazine_type.is_some()
                {
                    return Err(Reject::Unsupported(
                        "external-feed weapon requires magazine ejection",
                    ));
                }
                let batch = if info.script.weapon.insert_all_rounds {
                    count
                } else {
                    count.min(1)
                };
                for _ in 0..batch {
                    edits.push(self.new_ammo(actor, ammo, 0)?);
                }
                count -= batch;
                more = count > 0;
            }
            Operation::Insert(magazine) => {
                let weapon = tail.as_mut().expect("known weapon");
                if weapon.contains_clip || count != 0 {
                    return Err(Reject::Unsupported(
                        "the firearm already contains ammunition",
                    ));
                }
                let clip = self
                    .own_inventory_item(actor, &magazine.container, magazine.id)
                    .ok_or(Reject::NotInSource)?;
                let (registry, info) = self.compatible_magazine(&info.script, ammo)?;
                if clip.registry_id() != registry {
                    return Err(Reject::Unsupported("wrong firearm magazine"));
                }
                self.magazine_capacity(actor, magazine, &clip, &info)?;
                count = clip.current_ammo_count().expect("validated magazine");
                if count > max_ammo {
                    return Err(Reject::Unsupported("magazine exceeds firearm capacity"));
                }
                weapon.contains_clip = true;
                edits.push(removal(magazine.clone()));
            }
            Operation::Eject => {
                let weapon = tail.as_mut().expect("known weapon");
                if !weapon.contains_clip {
                    return Err(Reject::Unsupported("the firearm has no magazine"));
                }
                let (registry, clip) = self.compatible_magazine(&info.script, ammo)?;
                if count > clip.script.max_ammo.unwrap_or(0) {
                    return Err(Reject::Unsupported("invalid magazine ammo count"));
                }
                edits.push(self.new_ammo(actor, registry, count)?);
                weapon.contains_clip = false;
                count = 0;
            }
            Operation::Chamber => {
                let weapon = tail.as_mut().expect("known weapon");
                if weapon.round_chambered {
                    return Err(Reject::Unsupported("round already chambered"));
                }
                let round = self
                    .loose_ammo(actor, ammo, 1)
                    .pop()
                    .ok_or(Reject::NotInSource)?;
                if !weapon.is_jammed
                    || !self.could_not_clear_jam(actor, &record, &info.script, &mut rng)
                {
                    edits.push(removal(round));
                    weapon.round_chambered = true;
                    weapon.is_jammed =
                        self.check_firearm_jam(actor, &record, &info.script, true, &mut rng);
                }
            }
            Operation::Rack => {
                let weapon = tail.as_mut().expect("known weapon");
                let rounds = info.script.weapon.ammo_per_shot.unwrap_or(1).max(1);
                if info.script.weapon.have_chamber.unwrap_or(true) {
                    if !weapon.is_jammed
                        || !self.could_not_clear_jam(actor, &record, &info.script, &mut rng)
                    {
                        if !weapon.is_jammed && weapon.round_chambered {
                            edits.push(self.new_ammo(actor, ammo, 0)?);
                        }
                        weapon.round_chambered = count >= rounds;
                        weapon.is_jammed = false;
                        if weapon.round_chambered {
                            count -= rounds;
                            weapon.is_jammed = self.check_firearm_jam(
                                actor,
                                &record,
                                &info.script,
                                true,
                                &mut rng,
                            );
                        }
                    }
                } else {
                    if !weapon.is_jammed && count > 0 {
                        edits.push(self.new_ammo(actor, ammo, 0)?);
                        count = (count - rounds).max(0);
                    }
                    weapon.is_jammed = false;
                }
            }
            Operation::Mount(_) | Operation::Detach(_) => unreachable!(),
        }
        let updated = record
            .with_current_ammo_count(count)
            .ok_or(Reject::Unsupported("could not write ammo count"))?;
        let updated = if let Some(tail) = &tail {
            updated
                .with_weapon(tail)
                .ok_or(Reject::Unsupported("could not write firearm"))?
        } else {
            updated
        };
        if updated != record || !edits.is_empty() || matches!(job.operation, Operation::Rack) {
            let mut trained = None;
            if matches!(
                job.operation,
                Operation::Chamber
                    | Operation::LoadGun
                    | Operation::LoadMagazine
                    | Operation::Insert(_)
            ) && !edits.is_empty()
            {
                if let Some(mut body) = self.bodies.get(&actor).cloned() {
                    let novice = body.condition.skill_level("Reloading") < 5;
                    let chance = match (job.operation.loose_magazine(), novice) {
                        (true, true) => 2,
                        (true, false) => 5,
                        (false, true) => 1,
                        (false, false) => 3,
                    };
                    if chance == 1 || rng.below(chance) == 0 {
                        self.award_xp(
                            actor,
                            &mut body.condition,
                            "Reloading",
                            if novice { 4.0 } else { 1.0 },
                        );
                        trained = Some(body);
                    }
                }
            }
            self.commit_firearm_step(
                actor, &job.item, updated, tail, spent, edits, false, trained,
            )?;
            self.bite_rng = rng;
        }
        if more {
            return Ok(Some(job.interval));
        }
        job.finishing = true;
        Ok((job.finish_wait > 0).then_some(job.finish_wait))
    }

    fn compatible_magazine(&self, gun: &ItemScript, ammo: i16) -> Result<(i16, ItemInfo), Reject> {
        let catalog = self.inventory.catalog();
        let registry = catalog
            .magazine_registry(gun)
            .ok_or(Reject::Unsupported("unsupported firearm magazine"))?;
        let info = catalog
            .info(registry)
            .filter(|info| {
                info.script.kind == "normal"
                    && catalog.ammo_registry(&info.script) == Some(ammo)
                    && info.script.max_ammo.is_some_and(|count| count > 0)
            })
            .ok_or(Reject::Unsupported("invalid magazine script"))?;
        Ok((registry, info.clone()))
    }

    fn change_weapon_part(
        &mut self,
        actor: i16,
        tail: &mut WeaponTail,
        weapon: &ItemInfo,
        operation: &Operation,
    ) -> Result<Vec<ItemEdit>, Reject> {
        let find_slot = |catalog: &ItemCatalog, slot: &str| {
            tail.attachments
                .iter()
                .enumerate()
                .filter(|(_, item)| {
                    catalog
                        .part_script(item)
                        .and_then(|script| script.slot.as_deref())
                        == Some(slot)
                })
                .map(|(index, _)| index)
                .collect::<Vec<_>>()
        };
        match operation {
            Operation::Mount(reference) => {
                let part = self
                    .own_inventory_item(actor, &reference.container, reference.id)
                    .ok_or(Reject::NotInSource)?;
                let script = self
                    .inventory
                    .catalog()
                    .part_script(&part)
                    .cloned()
                    .ok_or(Reject::Unsupported("not a weapon part"))?;
                let slot = script
                    .slot
                    .as_deref()
                    .ok_or(Reject::Unsupported("weapon part has no slot"))?;
                if tail.attachments.len() > 100
                    || !find_slot(self.inventory.catalog(), slot).is_empty()
                    || (!script.mount_on.is_empty() && !script.mount_on.contains(&weapon.full_type))
                    || script.on_attach.is_some()
                    || !self.weapon_part_callback(actor, script.can_attach.as_deref())
                {
                    return Err(Reject::Unsupported("cannot mount this weapon part"));
                }
                adjust_part_fields(tail, &script, true);
                tail.attachments.push(part);
                Ok(vec![removal(reference.clone())])
            }
            Operation::Detach(slot) => {
                let slots = find_slot(self.inventory.catalog(), slot);
                let [index] = slots.as_slice() else {
                    return Err(Reject::Unsupported(
                        "weapon part slot is empty or ambiguous",
                    ));
                };
                let script = self
                    .inventory
                    .catalog()
                    .part_script(&tail.attachments[*index])
                    .cloned()
                    .expect("known slot");
                if script.on_detach.is_some()
                    || !self.weapon_part_callback(actor, script.can_detach.as_deref())
                {
                    return Err(Reject::Unsupported("cannot detach this weapon part"));
                }
                adjust_part_fields(tail, &script, false);
                let part = tail.attachments.remove(*index);
                Ok(vec![ItemEdit {
                    container: ContainerId::PlayerInventory { player: actor },
                    remove: None,
                    insert: Some(part),
                }])
            }
            _ => unreachable!(),
        }
    }

    fn weapon_part_callback(&mut self, actor: i16, callback: Option<&str>) -> bool {
        match callback {
            None => true,
            // The stock Java callback rejects a broken tagged tool in the main
            // inventory. The optional Lua "must own a screwdriver" check is disabled.
            Some("ItemCodeOnTest.hasScrewdriver") => self
                .inventory
                .player_inventory(actor)
                .is_some_and(|inventory| {
                    inventory.items.iter().all(|item| {
                        !self
                            .inventory
                            .catalog()
                            .info(item.registry_id())
                            .is_some_and(|info| {
                                info.script.tags.iter().any(|tag| tag == "base:screwdriver")
                                    && item.condition().unwrap_or(info.script.condition_max) == 0
                            })
                    })
                }),
            _ => false,
        }
    }

    pub(super) fn charge_firearm_shot(&mut self, actor: i16, id: i32) -> Result<(), Reject> {
        let container = ContainerId::PlayerInventory { player: actor };
        let Some(record) = self.own_inventory_item(actor, &container, id) else {
            return Ok(());
        };
        let Some(info) = self.inventory.catalog().info(record.registry_id()).cloned() else {
            return Ok(());
        };
        if info.script.kind != "weapon"
            || !info.script.weapon.aimed_firearm
            || !info.script.weapon.ranged
            || self
                .inventory
                .catalog()
                .ammo_registry(&info.script)
                .is_none()
        {
            return Ok(());
        }
        let item = ItemRef { container, id };
        let (record, info) = self.live_firearm_item(actor, &item, &Operation::Rack)?;
        let mut tail = record.weapon().expect("validated weapon");
        let mut spent = self
            .firearm_spent
            .get(&(actor, id))
            .copied()
            .unwrap_or_default();
        let chamber = info.script.weapon.have_chamber.unwrap_or(true);
        let rounds = info.script.weapon.ammo_per_shot.unwrap_or(1).max(1);
        let max = capacity(&info.script, &record)?;
        let mut count = record.current_ammo_count().expect("validated count");
        // ISReloadWeaponAction.canShoot allows an empty weapon with this
        // power. onShoot skips consumption only on a debug server. A normal
        // dedicated server still consumes available ammo and tracks spent rounds.
        if !self.player_unlimited_ammo(actor)
            && (tail.is_jammed || (chamber && !tail.round_chambered) || (!chamber && count < rounds))
        {
            return Err(Reject::Unsupported("the weapon cannot fire"));
        }
        let mut rng = self.bite_rng.clone();
        if chamber {
            tail.round_chambered = false;
            spent.chambered = true;
        }
        if !info.script.weapon.rack_after_shoot {
            if !info.script.weapon.manual_spent_rounds {
                spent.chambered = false;
            }
            if count >= rounds {
                count -= rounds;
                tail.round_chambered = chamber;
                tail.is_jammed =
                    self.check_firearm_jam(actor, &record, &info.script, false, &mut rng);
            }
        }
        if info.script.weapon.manual_spent_rounds {
            spent.count = spent.count.saturating_add(rounds).min(max);
        }
        let record = record
            .with_current_ammo_count(count)
            .and_then(|record| record.with_weapon(&tail))
            .ok_or(Reject::Unsupported("could not write shot state"))?;
        self.commit_firearm_step(
            actor,
            &item,
            record,
            Some(tail),
            spent,
            Vec::new(),
            false,
            None,
        )?;
        self.bite_rng = rng;
        Ok(())
    }

    fn check_firearm_jam(
        &self,
        actor: i16,
        record: &ItemRecord,
        script: &ItemScript,
        rack: bool,
        rng: &mut nec_game::loot::Rng,
    ) -> bool {
        let chance =
            (f64::from(script.weapon.jam_chance) * self.sandbox.firearm_jam_multiplier) as f32;
        if chance <= 0.0 {
            return false;
        }
        let condition = weapon_condition(record, script);
        let strength = self.bodies.get(&actor).map_or(0, |body| {
            nec_proto::health::perk_level(body.condition.strength_xp, true)
        });
        // The current profile models Strength. Aiming is at its untrained default.
        let weak_handling = !rack && !script.weapon.manual_spent_rounds && strength < 5;
        let scale = 8.0 * condition / f32::from(script.condition_max);
        let threshold = (chance
            + if weak_handling { 0.5 } else { 0.0 }
            + (f32::from(script.condition_max) - condition) / scale)
            * 0.01;
        nec_game::condition::random_unit(rng) < threshold
    }

    fn could_not_clear_jam(
        &self,
        actor: i16,
        record: &ItemRecord,
        script: &ItemScript,
        rng: &mut nec_game::loot::Rng,
    ) -> bool {
        use nec_proto::health::{INTOXICATION, PANIC, STRESS};
        let level = |value: f32, limits: [f32; 4]| {
            limits.into_iter().filter(|&limit| value > limit).count() as f32
        };
        let (modifier, moodles) = self.bodies.get(&actor).map_or((0.0, 0.0), |body| {
            let condition = &body.condition;
            let trait_penalty = 2.0
                * (i32::from(nec_game::condition::has_trait(condition, "allthumbs"))
                    - i32::from(nec_game::condition::has_trait(condition, "dextrous")))
                    as f32;
            let moodles = level(condition.stats[PANIC], [6.0, 30.0, 65.0, 80.0])
                + level(condition.stats[STRESS], [0.25, 0.50, 0.75, 0.90])
                + level(condition.stats[INTOXICATION], [10.0, 30.0, 50.0, 70.0]);
            (trait_penalty, moodles)
        });
        let condition = weapon_condition(record, script);
        let scale = 8.0 * condition / f32::from(script.condition_max);
        let threshold = 1.0
            - ((8.0 + moodles * 3.0 + modifier).max(1.0)
                + (f32::from(script.condition_max) - condition) / scale)
                * 0.01;
        nec_game::condition::random_unit(rng) >= threshold
    }

    fn loose_ammo(&mut self, actor: i16, registry: i16, limit: usize) -> Vec<ItemRef> {
        let mut found = Vec::new();
        if let Some(root) = self.inventory.player_inventory(actor) {
            find_rounds(
                self.inventory.catalog(),
                &root.items,
                ContainerId::PlayerInventory { player: actor },
                actor,
                registry,
                limit,
                &mut found,
            );
        }
        found
    }

    pub(super) fn new_ammo(&mut self, actor: i16, registry: i16, count: i32) -> Result<ItemEdit, Reject> {
        let id = self.inventory.allocate_container_id();
        let item = self
            .inventory
            .build_item(registry, id)
            .and_then(|item| item.with_current_ammo_count(count))
            .ok_or(Reject::Unsupported("could not construct ammunition"))?;
        Ok(ItemEdit {
            container: ContainerId::PlayerInventory { player: actor },
            remove: None,
            insert: Some(item),
        })
    }

    fn commit_firearm_step(
        &mut self,
        actor: i16,
        item: &ItemRef,
        record: ItemRecord,
        tail: Option<WeaponTail>,
        spent: SpentRounds,
        mut edits: Vec<ItemEdit>,
        clear_secondary: bool,
        trained: Option<nec_game::body_damage::BodyHealth>,
    ) -> Result<(), Reject> {
        let kind = if tail.is_some() {
            PacketType::SyncHandWeaponFields
        } else {
            PacketType::SyncItemFields
        };
        let packet = if let Some(tail) = &tail {
            firearm::weapon_fields(actor, &item.container, &record, tail, spent)
        } else {
            let script = &self
                .inventory
                .catalog()
                .info(record.registry_id())
                .ok_or(Reject::NotInSource)?
                .script;
            firearm::magazine_fields(
                actor,
                &item.container,
                &record,
                script.condition_max,
                script.weight,
            )
        }
        .ok_or(Reject::Unsupported("could not publish firearm state"))?;
        let previous_hands = self.hands.get(&actor).copied().unwrap_or((-1, -1));
        let removed: Vec<_> = edits.iter().filter_map(|edit| edit.remove).collect();
        edits.push(ItemEdit {
            container: item.container.clone(),
            remove: Some(item.id),
            insert: Some(record),
        });
        let mut hands = self.hands_after_edits(actor, &edits);
        if clear_secondary {
            hands.1 = -1;
        }
        let writes = trained
            .as_ref()
            .or_else(|| self.bodies.get(&actor))
            .and_then(|body| self.profile_write_with_hands(actor, body, hands))
            .into_iter()
            .collect();
        let mut committed = self.inventory.commit_item_edits(&edits, writes)?;
        if let Some(body) = trained {
            let payload = body.condition.player_xp(actor);
            self.bodies.insert(actor, body);
            self.push(Target::Player(actor), PacketType::PlayerXp, payload);
        }
        committed.pop(); // The item itself is updated in place below.
        if spent == SpentRounds::default() {
            self.firearm_spent.remove(&(actor, item.id));
        } else {
            self.firearm_spent.insert((actor, item.id), spent);
        }
        self.publish_item_edits(actor, committed);
        // Completing the action can immediately queue a stock rack. Keep item
        // changes and the subsequent Done reply on the same ordered stream.
        self.outbox.push(Outgoing {
            target: Target::Player(actor),
            kind,
            payload: packet,
            ordered_with_profile: true,
        });
        self.items_left_attachments(actor, &removed);
        if hands != previous_hands {
            self.publish_edited_hands(actor, hands);
        }
        self.sync_carry_change(actor);
        Ok(())
    }
}

fn capacity(script: &ItemScript, record: &ItemRecord) -> Result<i32, Reject> {
    let max = script
        .max_ammo
        .filter(|max| (1..=1_000).contains(max))
        .ok_or(Reject::Unsupported("unsupported ammo capacity"))?;
    record
        .current_ammo_count()
        .filter(|count| (0..=max).contains(count))
        .ok_or(Reject::Unsupported("invalid saved ammo count"))?;
    Ok(max)
}

fn weapon_condition(record: &ItemRecord, script: &ItemScript) -> f32 {
    f32::from(record.condition().unwrap_or(script.condition_max))
}

fn removal(item: ItemRef) -> ItemEdit {
    ItemEdit {
        container: item.container,
        remove: Some(item.id),
        insert: None,
    }
}

fn find_rounds(
    catalog: &ItemCatalog,
    items: &[ItemRecord],
    container: ContainerId,
    actor: i16,
    registry: i16,
    limit: usize,
    out: &mut Vec<ItemRef>,
) {
    for item in items {
        if out.len() >= limit {
            return;
        }
        if item.registry_id() == registry {
            out.push(ItemRef {
                container: container.clone(),
                id: item.id(),
            });
        } else if catalog
            .info(item.registry_id())
            .is_some_and(|info| info.script.kind == "container")
        {
            if let Some(bag) = item.bag() {
                find_rounds(
                    catalog,
                    &bag.contents.items,
                    ContainerId::InventoryContainer {
                        player: actor,
                        world_item_id: item.id(),
                    },
                    actor,
                    registry,
                    limit,
                    out,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests;
