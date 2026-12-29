use super::topology::{At, Form, Object};
use super::{Game, Target};
use nec_game::inventory::ItemEdit;
use nec_proto::PacketType;
use nec_proto::inventory::{ContainerId, SyncIsoObject};
use nec_proto::item::ItemRecord;
use nec_proto::map_object::{CarBatteryChargerSync, ObjectBody};
use nec_proto::timed_action::{self, Argument, DURATION_UNIT_MS, TimedRequest};
use serde::{Deserialize, Serialize};

const CHARGER: &str = "Base.CarBatteryCharger";
const RATE: f32 = 1.0 / 6.0;
// IsoCarBatteryCharger.update runs on the dedicated simulation clock.
// Each update truncates to whole uses. Keeping fractions across updates
// makes a partially charged battery gain charge faster than stock.
fn charged_uses(before: i32, capacity: i32, start: f64, end: f64) -> i32 {
    let fraction = before as f32 * (1.0 / capacity as f32);
    let elapsed = (end as f32 - start as f32).max(0.0);
    (capacity as f32 * (fraction + RATE * elapsed).min(1.0)) as i32
}

#[test]
fn dedicated_charger_samples_truncate_each_tick_and_cap_at_full() {
    // Stock 42.22.2, frames 698 to 955. The first update sets the anchor.
    let mut uses = 20_000;
    let hour = |frame: u32| 2.456793785095215 + f64::from(frame) / 1500.0;
    for frame in 1..=256 {
        uses = charged_uses(uses, 100_000, hour(frame), hour(frame + 1));
        if frame == 6 { assert_eq!(uses, 20_066); }
    }
    assert_eq!(uses, 22_816);
    assert_eq!(charged_uses(99_995, 100_000, hour(1), hour(2)), 100_000);
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Placed {
    charger: Vec<u8>,
    battery: Option<Vec<u8>>,
    activated: bool,
    last_update: f64,
}

impl Placed {
    pub(super) fn active(&self) -> bool {
        self.activated && self.battery.is_some()
    }

    fn battery(&self) -> Option<ItemRecord> {
        ItemRecord::from_bytes(self.battery.clone()?).ok()
    }

    fn state<'a>(&self, battery: Option<&'a ItemRecord>) -> CarBatteryChargerSync<'a> {
        CarBatteryChargerSync {
            battery,
            activated: self.active(),
            charge_rate: RATE,
        }
    }

    pub(super) fn body(&self) -> ObjectBody {
        let Ok(charger) = ItemRecord::from_bytes(self.charger.clone()) else {
            return ObjectBody::Plain;
        };
        self.state(self.battery().as_ref())
            .body(&charger, self.last_update as f32)
    }

    fn sync(&self, (x, y, z): At, index: i8) -> Vec<u8> {
        SyncIsoObject {
            class_id: nec_proto::map_object::CLASS_CAR_BATTERY_CHARGER,
            x,
            y,
            z,
            index,
            exist: 1,
            state: 0,
            body: self.state(self.battery().as_ref()).encode(),
        }
        .encode()
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Change {
    Place(ContainerId, i32),
    Connect(ContainerId, i32),
    Activate(bool),
    Disconnect,
    Take,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Job {
    at: At,
    durable: Option<i32>,
    change: Change,
    pub duration: i64,
}

impl Game {
    pub(super) fn prepare_charger_action(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Option<Result<Job, &'static str>> {
        let kind = request.kind.as_str();
        let units = match kind {
            "ISPlaceCarBatteryChargerAction"
            | "ISConnectCarBatteryToChargerAction"
            | "ISRemoveCarBatteryFromChargerAction" => 100,
            "ISActivateCarBatteryChargerAction" | "ISTakeCarBatteryChargerAction" => 50,
            _ => return None,
        };
        Some((|| {
            let args = timed_action::arguments(&request.arguments)
                .map_err(|_| "invalid charger arguments")?;
            let named = |name| Argument::named(&args, name);
            let item = |name| {
                let Some(Argument::Item(container, id)) = named(name) else {
                    return Err("charger action item is missing");
                };
                let mut container = container.clone();
                self.resolve_container_player(actor, &mut container);
                Ok((container, *id))
            };
            let (at, durable, change) = if kind == "ISPlaceCarBatteryChargerAction" {
                let at = self
                    .charger_player_square(actor)
                    .ok_or("player position is missing")?;
                let (container, id) = item("charger")?;
                (at, None, Change::Place(container, id))
            } else {
                let Some(Argument::Object(object)) = named("charger") else {
                    return Err("placed charger is missing");
                };
                let at = (object.x, object.y, i32::from(object.z));
                let (_, row) = self
                    .dynamic_object(at, i32::from(object.index))
                    .filter(|(_, row)| matches!(row.form, Form::Charger(_)))
                    .ok_or("object is not a charger")?;
                let change = match kind {
                    "ISConnectCarBatteryToChargerAction" => {
                        let (container, id) = item("battery")?;
                        Change::Connect(container, id)
                    }
                    "ISActivateCarBatteryChargerAction" => Change::Activate(
                        named("activate")
                            .and_then(Argument::boolean)
                            .ok_or("missing charger switch state")?,
                    ),
                    "ISRemoveCarBatteryFromChargerAction" => Change::Disconnect,
                    _ => Change::Take,
                };
                (at, Some(row.id), change)
            };
            let job = Job {
                at,
                durable,
                change,
                duration: units * DURATION_UNIT_MS,
            };
            self.check_charger_job(actor, &job)?;
            Ok(job)
        })())
    }

    fn charger_player_square(&self, actor: i16) -> Option<At> {
        self.positions
            .get(&actor)
            .map(|&(x, y, z)| (x.floor() as i32, y.floor() as i32, z.floor() as i32))
    }

    fn battery_capacity(&self, record: &ItemRecord) -> Option<i32> {
        let info = self.inventory.catalog().info(record.registry_id())?;
        if info.script.kind != "drainable"
            || !info.script.tags.iter().any(|tag| tag == "base:carbattery")
        {
            return None;
        }
        let delta = info
            .script
            .use_delta
            .filter(|d| d.is_finite() && *d > 0.0)?;
        Some((1.0 / delta).floor() as i32)
    }

    fn check_charger_job(
        &mut self,
        actor: i16,
        job: &Job,
    ) -> Result<Option<ItemRecord>, &'static str> {
        if !self.generator_access(actor, job.at) || self.site(job.at).is_none() {
            return Err("charger square is out of reach");
        }
        let charger = job.durable.and_then(|id| {
            self.object_rows(job.at)
                .iter()
                .find_map(|row| match &row.form {
                    Form::Charger(charger) if row.id == id => Some(charger),
                    _ => None,
                })
        });
        match &job.change {
            Change::Place(container, id) => {
                if self.charger_player_square(actor) != Some(job.at) {
                    return Err("player left the charger placement square");
                }
                let item = self
                    .own_inventory_item(actor, container, *id)
                    .filter(|item| {
                        self.inventory.catalog().lookup(CHARGER) == Some(item.registry_id())
                    })
                    .ok_or("charger item is not owned")?;
                Ok(Some(item))
            }
            Change::Connect(container, id) if charger.is_some_and(|c| c.battery.is_none()) => {
                let item = self
                    .own_inventory_item(actor, container, *id)
                    .filter(|item| self.battery_capacity(item).is_some())
                    .ok_or("vehicle battery is not owned")?;
                Ok(Some(item))
            }
            Change::Activate(on)
                if charger.is_some_and(|c| c.active() != *on)
                    && (!on
                        || charger.is_some_and(|c| c.battery.is_some())
                            && self.appliance_powered(job.at)) =>
            {
                Ok(None)
            }
            Change::Disconnect if charger.is_some_and(|c| c.battery.is_some()) => Ok(None),
            Change::Take if charger.is_some_and(|c| c.battery.is_none()) => Ok(None),
            _ => Err("charger state changed or lacks power"),
        }
    }

    pub(super) fn finish_charger_action(
        &mut self,
        actor: i16,
        job: Job,
    ) -> Result<(), &'static str> {
        let input = self.check_charger_job(actor, &job)?;
        let at = job.at;
        let base = self.site(at).ok_or("charger square missing")?.sprites.len();
        let mut rows = self.objects_on_site(at);
        let placing = job.durable.is_none();
        let taking = matches!(job.change, Change::Take);
        let local = if let Some(id) = job.durable {
            rows.iter()
                .position(|row| row.id == id)
                .ok_or("placed charger changed")?
        } else {
            rows.len()
        };
        let index = base + local;
        let wire_index = i8::try_from(index).map_err(|_| "charger index is out of range")?;
        let mut edits = Vec::new();
        let mut removed_item = None;
        let mut load_changed = false;
        if let Change::Place(container, id) = job.change {
            let item = input.ok_or("charger item is missing")?;
            rows.push(Object {
                id: self
                    .next_object_id()
                    .ok_or("world object IDs are exhausted")?,
                name: "Car Battery Charger".to_owned(),
                sprite: -1,
                health: 100,
                max_health: 100,
                form: Form::Charger(Placed {
                    charger: item.into_bytes(),
                    battery: None,
                    activated: false,
                    last_update: -1.0,
                }),
            });
            edits.push(ItemEdit {
                container,
                remove: Some(id),
                insert: None,
            });
            removed_item = Some(id);
            load_changed = true;
        } else {
            let Form::Charger(charger) = &mut rows[local].form else {
                return Err("placed charger changed");
            };
            self.advance_charger(at, charger);
            match job.change {
                Change::Connect(container, id) => {
                    charger.battery = Some(input.ok_or("battery is missing")?.into_bytes());
                    edits.push(ItemEdit {
                        container,
                        remove: Some(id),
                        insert: None,
                    });
                    removed_item = Some(id);
                }
                Change::Activate(on) => {
                    charger.activated = on;
                    charger.last_update = if on { self.world_age } else { -1.0 };
                    load_changed = true;
                }
                Change::Disconnect => {
                    let battery = charger.battery().ok_or("installed battery is missing")?;
                    edits.push(ItemEdit {
                        container: ContainerId::PlayerInventory { player: actor },
                        remove: None,
                        insert: Some(battery),
                    });
                    charger.battery = None;
                    charger.activated = false;
                    charger.last_update = -1.0;
                    load_changed = true;
                }
                Change::Take => {
                    let item = ItemRecord::from_bytes(charger.charger.clone())
                        .map_err(|_| "invalid charger item")?;
                    edits.push(ItemEdit {
                        container: ContainerId::PlayerInventory { player: actor },
                        remove: None,
                        insert: Some(item),
                    });
                    rows.remove(local);
                    load_changed = true;
                }
                Change::Place(..) => unreachable!(),
            }
        }
        let next_hands = removed_item.and_then(|id| {
            self.hands
                .get(&actor)
                .copied()
                .map(|(p, s)| (if p == id { -1 } else { p }, if s == id { -1 } else { s }))
        });
        let writes = next_hands
            .and_then(|hands| {
                self.bodies
                    .get(&actor)
                    .and_then(|body| self.profile_write_with_hands(actor, body, hands))
            })
            .into_iter()
            .collect();
        let changed = rows.get(local).cloned();
        self.commit_topology(at, rows, &edits, writes)?;
        if taking {
            self.tell_topology_removed(at, index);
            for (owner, reply) in self.transactions.object_removed(at, index) {
                self.push(
                    Target::Player(owner as i16),
                    PacketType::ItemTransaction,
                    reply.encode(),
                );
            }
        } else if let Some(row) = changed {
            if placing {
                self.tell_topology_added(at, index, &row);
            } else if let Form::Charger(charger) = row.form {
                self.announce_m8_square(
                    at,
                    PacketType::SyncIsoObject,
                    charger.sync(at, wire_index),
                );
            }
        }
        self.publish_item_edits(actor, edits);
        if let Some(hands) = next_hands {
            self.hands.insert(actor, hands);
            self.send_equip(actor, Target::Near);
        }
        if load_changed {
            self.generator_load_changes.insert(at);
        }
        Ok(())
    }

    fn advance_charger(&self, at: At, charger: &mut Placed) -> bool {
        if !charger.activated {
            return false;
        }
        if !charger.active() || !self.appliance_powered(at) {
            charger.activated = false;
            charger.last_update = -1.0;
            return true;
        }
        let Some(item) = charger.battery() else {
            return false;
        };
        let Some(capacity) = self.battery_capacity(&item) else {
            return false;
        };
        let Some(before) = item.base_fields().map(|fields| fields.uses.unwrap_or(1)) else {
            return false;
        };
        if before >= capacity {
            return false;
        }
        let end = self.world_age;
        let start = charger.last_update;
        if start < 0.0 || start > end {
            charger.last_update = end;
            return true;
        }
        if end == start {
            return false;
        }
        let after = charged_uses(before, capacity, start, end);
        let Some(item) = self.inventory.catalog().with_item_uses(&item, after) else {
            return false;
        };
        charger.battery = Some(item.into_bytes());
        charger.last_update = end;
        true
    }

    pub(super) fn tick_chargers(&mut self) {
        let day = self.sandbox.minutes_per_day();
        let speed = self.simulation_speed(self.clock_fast_forward);
        let interval = 0.1 * 24.0 * speed / (60.0 * day);
        let sites: Vec<_> = self.topology.charger_sites.iter().copied().collect();
        for at in sites {
            let powered = self.appliance_powered(at);
            let Some(base) = self.site(at).map(|site| site.sprites.len()) else {
                continue;
            };
            let mut rows = self.objects_on_site(at);
            let mut changed = false;
            let mut updates = Vec::new();
            for (local, row) in rows.iter_mut().enumerate() {
                let Form::Charger(charger) = &mut row.form else {
                    continue;
                };
                if !charger.activated
                    || powered && (0.0..interval).contains(&(self.world_age - charger.last_update))
                {
                    continue;
                }
                let Ok(index) = i8::try_from(base + local) else {
                    continue;
                };
                if self.advance_charger(at, charger) {
                    changed = true;
                    // Stock clients simulate charge locally. The server sends
                    // the authoritative item on removal, not on every tick.
                    if !charger.activated {
                        updates.push(charger.sync(at, index));
                    }
                }
            }
            if changed && self.commit_topology(at, rows, &[], Vec::new()).is_ok() {
                for payload in updates {
                    self.announce_m8_square(at, PacketType::SyncIsoObject, payload);
                }
                if !powered {
                    self.generator_load_changes.insert(at);
                }
            }
        }
    }

    pub(super) fn reconcile_charger_sync(&mut self, actor: Option<i16>, at: At, index: i8) -> bool {
        let Some((_, row)) = self.dynamic_object(at, i32::from(index)) else {
            return false;
        };
        let Form::Charger(charger) = &row.form else {
            return false;
        };
        if let Some(actor) = actor.filter(|actor| self.generator_access(*actor, at)) {
            let payload = charger.sync(at, index);
            self.push(Target::Player(actor), PacketType::SyncIsoObject, payload);
        }
        true
    }
}
