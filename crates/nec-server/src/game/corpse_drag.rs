use super::{CHARACTER_ZOMBIE, Game, Target};
use nec_game::inventory::ItemEdit;
use nec_persist::{CorpseSquare, Key, StoreWrite};
use nec_proto::{
    PacketType,
    inventory::ContainerId,
    item::{ItemContainerData, ItemRecord, saved_order},
    lifecycle::{self, DeadBody},
    reanimation::{Entity, Entry, Origin, Phase},
    timed_action::{self, Argument, ObjectRef, TimedRequest},
    zombie::{BodyId, GrappleBlock, ZombiePacket},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const SAVE_KEY: &str = "corpse_drag";
const CORPSE_THROW_START_MS: u64 = 5_000;
const CORPSE_THROW_FALLBACK_MS: u64 = 12_000;
const ZOMBIE_ON_GROUND: u8 = 28;

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Drag {
    pub(super) zombie: i16,
    pub(super) slot: u16,
    appearance: Vec<u8>,
    inventory: Vec<u8>,
    pub(super) descriptor: Vec<u8>,
    #[serde(default, alias = "fence")]
    throw: Option<CorpseThrow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ground_drop: Option<GroundDrop>,
    #[serde(skip)]
    storage: Option<Deposit>,
    #[serde(skip)]
    retrieved_from: Option<ContainerId>,
}

impl Drag {
    fn available(&self) -> bool {
        self.throw.is_none() && self.storage.is_none() && self.ground_drop.is_none()
    }

    fn can_drop(&self) -> bool {
        self.ground_drop.is_none() && !self.throw.is_some_and(|flight| flight.in_flight)
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct GroundDrop {
    anchor: [f32; 3],
    #[serde(skip)]
    expires_ms: u64,
}

#[derive(Clone)]
struct Deposit {
    container: ContainerId,
    expires_ms: u64,
    position: (f32, f32, f32),
}

#[derive(Clone, Copy, Deserialize, Serialize)]
struct CorpseThrow {
    object: ThrowObject,
    direction: Option<u8>,
    #[serde(flatten)]
    destination: ThrowDestination,
    in_flight: bool,
    expires_ms: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
struct ThrowDestination {
    landing: [i32; 3],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    counter: Option<[i32; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    counter_sides: Option<[Option<[i32; 3]>; 2]>,
}

impl ThrowDestination {
    fn observed_landing(self, packet: &ZombiePacket) -> Option<[i32; 3]> {
        std::iter::once(self.landing)
            .chain(self.counter_sides.into_iter().flatten().flatten())
            .find(|&tile| landed(packet, tile))
    }

    fn finished(self, packet: &ZombiePacket) -> bool {
        self.observed_landing(packet).is_some()
            || self.counter.is_some_and(|tile| landed(packet, tile))
    }
}

#[derive(Clone, Copy, Deserialize, PartialEq, Serialize)]
struct ThrowObject {
    index: i16,
    at: [i32; 3],
}

impl From<ObjectRef> for ThrowObject {
    fn from(object: ObjectRef) -> Self {
        Self {
            index: object.index,
            at: [object.x, object.y, i32::from(object.z)],
        }
    }
}
pub(super) type Drags = BTreeMap<i16, Drag>;

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Job {
    Grab((i16, u8)),
    Drop,
    Throw(ObjectRef, Option<u8>),
    Store(ContainerId),
    Retrieve(ContainerId, i32),
}

enum DragSource {
    Ground(CorpseSquare),
    Stored(ContainerId, i32),
}

impl Job {
    pub(super) fn handles(kind: &str) -> bool {
        matches!(
            kind,
            "ISGrabCorpseAction"
                | "ISDropCorpseAction"
                | "ISThrowCorpseOverFence"
                | "ISThrowCorpseThroughWindow"
                | "ISDropCorpseIntoContainer"
                | "ISGrabCorpseItem"
        )
    }

    pub(super) fn duration(&self) -> i64 {
        let units = match self {
            Self::Throw(..) => 1,
            Self::Retrieve(..) => 100,
            _ => 5,
        };
        units * timed_action::DURATION_UNIT_MS
    }
}

fn write(drags: &Drags) -> Result<StoreWrite, &'static str> {
    let key = Key::Meta(SAVE_KEY.into());
    if drags.is_empty() {
        return Ok(StoreWrite::delete(key));
    }
    let bytes = serde_json::to_vec(drags).map_err(|_| "could not encode dragged corpses")?;
    Ok(StoreWrite::put(key, bytes))
}

impl Game {
    pub(super) fn prepare_corpse_drag(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args = timed_action::arguments(&request.arguments)
            .map_err(|_| "invalid corpse drag arguments")?;
        if request.kind == "ISGrabCorpseItem" {
            let Some(Argument::Item(container, id)) = Argument::named(&args, "item") else {
                return Err("missing stored corpse item");
            };
            self.stored_corpse_item(actor, container, *id)?;
            return Ok(Job::Retrieve(container.clone(), *id));
        }
        if request.kind == "ISDropCorpseIntoContainer" {
            let Some(Argument::Container(container)) = Argument::named(&args, "targetContainer")
            else {
                return Err("missing corpse storage container");
            };
            if !self.corpse_drags.get(&actor).is_some_and(Drag::available) {
                return Err("no available dragged corpse");
            }
            self.check_corpse_storage(actor, container, self.positions.get(&actor).copied())?;
            return Ok(Job::Store(container.clone()));
        }
        if matches!(
            request.kind.as_str(),
            "ISThrowCorpseOverFence" | "ISThrowCorpseThroughWindow"
        ) {
            let window = request.kind == "ISThrowCorpseThroughWindow";
            let field = if window { "window" } else { "fence" };
            let Some(Argument::Object(object)) = Argument::named(&args, field) else {
                return Err("throw destination missing");
            };
            let direction = match (
                window,
                Argument::named(&args, "dir").and_then(Argument::number),
            ) {
                (true, None) => None,
                (false, Some(0.0)) => Some(0),
                (false, Some(2.0)) => Some(2),
                (false, Some(4.0)) => Some(4),
                (false, Some(6.0)) => Some(6),
                _ => return Err("invalid throw direction"),
            };
            if !self.corpse_drags.get(&actor).is_some_and(Drag::available) {
                return Err("no available dragged corpse");
            }
            self.corpse_throw_landing(actor, (*object).into(), direction)?;
            return Ok(Job::Throw(*object, direction));
        }
        if request.kind == "ISDropCorpseAction" {
            if self.corpse_drags.get(&actor).is_some_and(Drag::can_drop)
                && matches!(
                    Argument::named(&args, "targetSquare"),
                    None | Some(Argument::Null)
                )
            {
                return Ok(Job::Drop);
            }
            return Err("no dragged corpse or unsupported drop destination");
        }
        let Some(Argument::Corpse(id, kind)) = Argument::named(&args, "corpseBody") else {
            return Err("corpse reference missing");
        };
        let identity = (*id, *kind);
        if self.corpse_drags.contains_key(&actor)
            || self.find_butchery_body(actor, identity).is_none()
        {
            return Err("corpse is unavailable");
        }
        Ok(Job::Grab(identity))
    }

    pub(super) fn finish_corpse_drag(&mut self, actor: i16, job: Job) -> Result<(), &'static str> {
        match job {
            Job::Retrieve(container, id) => {
                let item = self.stored_corpse_item(actor, &container, id)?;
                let (appearance, inventory) =
                    DeadBody::from_human_corpse_item(&item).map_err(|_| "invalid stored body")?;
                let identity =
                    DeadBody::saved_id(&appearance).map_err(|_| "missing stored body ID")?;
                let &(x, y, z) = self
                    .positions
                    .get(&actor)
                    .ok_or("missing grappler position")?;
                let appearance =
                    DeadBody::relocate_saved_human(appearance, [x, y, z.floor()], identity.0)
                        .map_err(|_| "invalid stored corpse position")?;
                let links =
                    DeadBody::saved_links(&appearance).map_err(|_| "invalid stored item links")?;
                self.start_corpse_drag(
                    actor,
                    identity,
                    appearance,
                    inventory,
                    links,
                    DragSource::Stored(container, id),
                )
            }
            Job::Store(container) => {
                let position = self
                    .positions
                    .get(&actor)
                    .copied()
                    .ok_or("missing grappler position")?;
                self.check_corpse_storage(actor, &container, Some(position))?;
                let expires_ms = self.now_ms() + CORPSE_THROW_FALLBACK_MS;
                let drag = self
                    .corpse_drags
                    .get_mut(&actor)
                    .filter(|drag| drag.available())
                    .ok_or("no available dragged corpse")?;
                drag.storage = Some(Deposit {
                    container,
                    expires_ms,
                    position,
                });
                Ok(())
            }
            Job::Grab(identity) => self.grab_human_corpse(actor, identity),
            Job::Drop => {
                // ISDropCorpseAction completes before the animation. Stock
                // ZombieOnGroundState retires the body only after it settles.
                let &(x, y, z) = self.positions.get(&actor).ok_or("missing grappler")?;
                let mut next = self.corpse_drags.clone();
                let drag = next
                    .get_mut(&actor)
                    .filter(|drag| drag.can_drop())
                    .ok_or("no available dragged corpse")?;
                drag.throw = None;
                drag.storage = None;
                drag.ground_drop = Some(GroundDrop {
                    anchor: [x, y, z.floor()],
                    expires_ms: self.now_ms() + CORPSE_THROW_FALLBACK_MS,
                });
                self.inventory.store_mut().commit(&[write(&next)?])
                    .map_err(|_| "could not save pending ground drop")?;
                self.corpse_drags = next;
                Ok(())
            }
            Job::Throw(object, direction) => {
                let object = object.into();
                let destination = self.corpse_throw_landing(actor, object, direction)?;
                let expires_ms = self.now_ms() + CORPSE_THROW_START_MS;
                let drag = self
                    .corpse_drags
                    .get_mut(&actor)
                    .filter(|drag| drag.available())
                    .ok_or("no available dragged corpse")?;
                drag.throw = Some(CorpseThrow {
                    object,
                    direction,
                    destination,
                    in_flight: false,
                    expires_ms,
                });
                Ok(())
            }
        }
    }

    fn stored_corpse_item(
        &mut self,
        actor: i16,
        container: &ContainerId,
        id: i32,
    ) -> Result<ItemRecord, &'static str> {
        if self.corpse_drags.contains_key(&actor) || !self.corpse_storage_allowed(actor, container)
        {
            return Err("stored corpse source is unavailable");
        }
        let item = self
            .inventory
            .items_in(container)
            .map_err(|_| "missing corpse source container")?
            .into_iter()
            .find(|item| {
                item.id() == id
                    && self
                        .inventory
                        .catalog()
                        .info(item.registry_id())
                        .is_some_and(|info| {
                            matches!(
                                info.full_type.as_str(),
                                "Base.CorpseMale" | "Base.CorpseFemale"
                            )
                        })
            })
            .ok_or("human corpse item is missing")?;
        Ok(item)
    }

    fn check_corpse_storage(
        &mut self,
        actor: i16,
        container: &ContainerId,
        vehicle_position: Option<(f32, f32, f32)>,
    ) -> Result<(), &'static str> {
        let vehicle_seat = match *container {
            ContainerId::Vehicle { vehicle, part, .. } => {
                self.vehicles.corpse_storage_is_seat(vehicle, part)
            }
            _ => false,
        };
        let organized = self.bodies.get(&actor).and_then(|body| {
            use nec_game::condition::has_trait;
            if has_trait(&body.condition, "organized") {
                Some(true)
            } else if has_trait(&body.condition, "disorganized") {
                Some(false)
            } else {
                None
            }
        });
        let allowed = if matches!(container, ContainerId::Vehicle { .. }) {
            self.services.house_container_allowed(actor, container)
                && self
                    .vehicles
                    .container_allowed(actor, vehicle_position, container)
        } else {
            self.corpse_storage_allowed(actor, container)
        };
        if !allowed
            || !self
                .inventory
                .corpse_storage_fits(container, organized, vehicle_seat)
                .unwrap_or(false)
        {
            return Err("corpse storage destination is unavailable");
        }
        Ok(())
    }

    fn corpse_storage_allowed(&self, actor: i16, container: &ContainerId) -> bool {
        self.services.house_container_allowed(actor, container)
            && match *container {
                ContainerId::ObjectContainer { x, y, z, .. } => {
                    self.near_site(actor, (x, y, i32::from(z)), 2.5)
                        && self
                            .topology
                            .container_allowed(container, self.map.as_deref())
                }
                ContainerId::Vehicle { .. } => self.vehicles.container_allowed(
                    actor,
                    self.positions.get(&actor).copied(),
                    container,
                ),
                _ => false,
            }
    }

    pub(super) fn on_corpse_deposit(&mut self, actor: i16, command: &nec_proto::table::Command) {
        use nec_proto::table::Value;
        if command.verb != "addBody"
            || Value::get(&command.args, "id").and_then(Value::as_i32) != Some(i32::from(actor))
        {
            return;
        }
        let Some(deposit) = self
            .corpse_drags
            .get(&actor)
            .and_then(|drag| drag.storage.clone())
        else {
            return;
        };
        let Some(&(x, y, z)) = self.positions.get(&actor) else {
            return;
        };
        let (start_x, start_y, start_z) = deposit.position;
        if self.now_ms() > deposit.expires_ms
            || (matches!(deposit.container, ContainerId::Vehicle { .. })
                && (x - start_x).hypot(y - start_y) > 2.0)
            || (z - start_z).abs() >= 0.75
        {
            return;
        }
        let result = self
            .check_corpse_storage(actor, &deposit.container, Some(deposit.position))
            .and_then(|()| self.finish_corpse_release(actor, Some(deposit.container)));
        if let Err(error) = result {
            eprintln!("could not deposit dragged corpse: {error}");
        }
    }

    #[cfg(test)]
    pub(super) fn check_built_fence_throws(&mut self, at: (i32, i32, i32), north: bool) {
        let (x, y, z) = at;
        let here = [x, y, z];
        let (other, dir) = if north { ([x, y - 1, z], 0) } else { ([x - 1, y, z], 2) };
        let index = self.site(at).unwrap().dynamic_index(0) as i16;
        let fence = ThrowObject { at: here, index };
        for (start, end, direction) in [(here, other, dir), (other, here, dir + 4)] {
            self.positions.insert(0, (start[0] as f32 + 0.5, start[1] as f32 + 0.5, z as f32));
            let result = self.corpse_throw_landing(0, fence, Some(direction)).unwrap();
            assert_eq!(result.landing, end);
            let stale = ThrowObject { index: index + 1, ..fence };
            assert!(self.corpse_throw_landing(0, stale, Some(direction)).is_err());
            assert!(self.corpse_throw_landing(0, fence, Some(direction ^ 2)).is_err());
        }
    }

    fn corpse_throw_landing(
        &self,
        actor: i16,
        fence: ThrowObject,
        direction: Option<u8>,
    ) -> Result<ThrowDestination, &'static str> {
        let &(x, y, z) = self
            .positions
            .get(&actor)
            .ok_or("missing grappler position")?;
        let [x, y, z] = [x, y, z].map(|value| value.floor() as i32);
        let Some(direction) = direction else {
            return self.corpse_window_landing(actor, fence, [x, y, z]);
        };
        let (dx, dy) = match direction {
            0 => (0, -1),
            2 => (-1, 0),
            4 => (0, 1),
            6 => (1, 0),
            _ => return Err("invalid fence direction"),
        };
        let (nx, ny) = (x + dx, y + dy);
        let edge = (x.max(nx), y.max(ny), z);
        if fence.at != [edge.0, edge.1, edge.2] {
            return Err("fence does not border the grappler square");
        }
        let tiles = self.map.as_ref().ok_or("missing fence map")?.tiles();
        let square = self.site(edge).ok_or("missing fence square")?;
        let north = dx == 0;
        let index = usize::try_from(fence.index).map_err(|_| "invalid fence index")?;
        let built = self.object_rows(edge);
        let sprite = match square.dynamic_slot(index) {
            Some(slot) => built.get(slot).map(|row| row.visible_sprite()),
            None => square.sprites.get(index).copied(),
        };
        if sprite.is_none_or(|sprite| !tiles.is_hoppable(sprite, north))
            || built.iter().any(|row| {
                row.is_built_window_frame()
                    && matches!(row.form, super::topology::Form::Thumpable { north: frame, .. } if frame == north)
            })
            || square
                .sprites
                .iter()
                .any(|&sprite| match tiles.class_of(sprite) {
                    Some(nec_world::ObjectClass::WindowFrame { north: frame }) => *frame == north,
                    Some(nec_world::ObjectClass::Window(window)) => window.north == north,
                    _ => false,
                })
        {
            return Err("not a hoppable fence");
        }
        Ok(ThrowDestination {
            landing: self.corpse_landing_floor(actor, [nx, ny, z])?,
            counter: None,
            counter_sides: None,
        })
    }

    fn corpse_window_landing(
        &self,
        actor: i16,
        object: ThrowObject,
        start: [i32; 3],
    ) -> Result<ThrowDestination, &'static str> {
        let [x, y, z] = object.at;
        let at = (x, y, z);
        let tiles = self.map.as_ref().ok_or("missing window map")?.tiles();
        let square = self.site(at).ok_or("missing window square")?;
        let index = usize::try_from(object.index).map_err(|_| "invalid window index")?;
        let Some(nec_world::ObjectClass::Window(window)) = square
            .sprites
            .get(index)
            .and_then(|&sprite| tiles.class_of(sprite))
        else {
            return Err("not a window");
        };
        let state = self.authored_window_state(at, object.index, window.perma_locked);
        if (!state.open && !state.destroyed)
            || self.authored_window_invincible(at, object.index, window.north)
            || self.aperture_is_barricaded(at, window.north)
        {
            return Err("window is obstructed");
        }
        let opposite = [x - i32::from(!window.north), y - i32::from(window.north), z];
        let mut landing = if start == object.at {
            opposite
        } else if start == opposite {
            object.at
        } else {
            return Err("window does not border the grappler square");
        };
        let [nx, ny, _] = landing;
        let mut counter = None;
        let mut counter_sides = None;
        if self.site((nx, ny, z)).is_some_and(|sq| {
            tiles.has_floor(&sq.sprites)
                && sq
                    .sprites
                    .iter()
                    .any(|&sprite| tiles.is_solid_trans(sprite))
                && sq.sprites.iter().all(|&sprite| {
                    !tiles.blocks_foot_traffic(sprite) || tiles.is_solid_trans(sprite)
                })
        }) {
            let beyond = [nx + (nx - start[0]), ny + (ny - start[1]), z];
            let [bx, by, _] = beyond;
            if self.corpse_landing_edge_clear(landing, beyond)
                && self
                    .site((bx, by, z))
                    .is_some_and(|sq| tiles.is_walkable_floor(&sq.sprites))
            {
                counter = Some(landing);
                counter_sides = Some([-1, 1].map(|step| {
                    let side = [
                        nx + step * i32::from(window.north),
                        ny + step * i32::from(!window.north),
                        z,
                    ];
                    (self.corpse_landing_edge_clear(landing, side)
                        && self.corpse_landing_floor(actor, side) == Ok(side))
                    .then_some(side)
                }));
                landing = beyond;
            }
        }
        Ok(ThrowDestination {
            landing: self.corpse_landing_floor(actor, landing)?,
            counter,
            counter_sides,
        })
    }

    fn corpse_landing_edge_clear(&self, [x, y, z]: [i32; 3], [nx, ny, _]: [i32; 3]) -> bool {
        let at = (x.max(nx), y.max(ny), z);
        let north = x == nx;
        let axis = usize::from(!north);
        let Some((map, site)) = self.map.as_ref().zip(self.site(at)) else {
            return false;
        };
        let tiles = map.tiles();
        site.sprites
            .into_iter()
            .chain(self.object_rows(at).iter().map(|object| object.sprite))
            .all(|sprite| {
                let vision = tiles.vision(sprite);
                !vision.collide[axis]
                    && !vision.door[axis]
                    && match tiles.class_of(sprite) {
                        Some(nec_world::ObjectClass::WindowFrame { north: frame }) => {
                            *frame != north
                        }
                        Some(nec_world::ObjectClass::Window(window)) => window.north != north,
                        _ => true,
                    }
            })
    }

    fn corpse_landing_floor(
        &self,
        actor: i16,
        [nx, ny, z]: [i32; 3],
    ) -> Result<[i32; 3], &'static str> {
        let tiles = self.map.as_ref().ok_or("missing landing map")?.tiles();
        let placeable = |level, sprites: &[i32]| {
            tiles.is_walkable_floor(sprites)
                && self
                    .object_rows((nx, ny, level))
                    .iter()
                    .all(|object| !tiles.blocks_foot_traffic(object.sprite))
                && self.house_interaction_allowed(actor, nx, ny)
                && self.inventory.corpses_on(nx, ny, level) < i16::MAX as usize
        };
        for level in (-32..=z).rev() {
            if let Some(sq) = self
                .site((nx, ny, level))
                .filter(|sq| tiles.has_floor(&sq.sprites))
            {
                if placeable(level, &sq.sprites) {
                    return Ok([nx, ny, level]);
                }
                break;
            }
        }
        Err("no placeable corpse landing")
    }

    pub(super) fn allow_corpse_drag_state(
        &mut self,
        actor: i16,
        target: i16,
        state: &nec_proto::player_state::PlayerLocomotionState,
    ) -> bool {
        let direction = state.corpse_drag_fence;
        let window = state.corpse_drag_window;
        let storage = state.corpse_drag_storage.as_ref();
        let entering = state.entering;
        let Some(drag) = self
            .corpse_drags
            .get(&actor)
            .filter(|drag| drag.zombie == target)
        else {
            return false;
        };
        // Let-go can arrive without ISDropCorpseAction. Only the owner
        // can start a ground drop, never superseding a pending operation.
        if state.corpse_drag_release && entering {
            if storage.is_some() && drag.retrieved_from.as_ref() != storage {
                return false;
            }
            return drag.ground_drop.is_some()
                || (drag.available() && self.finish_corpse_drag(actor, Job::Drop).is_ok());
        }
        if let Some(storage) = storage {
            return drag.throw.is_none()
                && (drag.retrieved_from.as_ref() == Some(storage)
                    || drag.storage.as_ref().is_some_and(|deposit| {
                        &deposit.container == storage && self.now_ms() <= deposit.expires_ms
                    }));
        }
        if direction.is_none() && window.is_none() {
            return true;
        }
        let Some(mut flight) = drag.throw.filter(|flight| {
            flight.direction == direction
                && match (direction, window) {
                    (Some(_), None) => true,
                    (None, Some(window)) => flight.object == window.into(),
                    _ => false,
                }
        }) else {
            return false;
        };
        if flight.in_flight {
            return true;
        }
        if !entering
            || self.now_ms() > flight.expires_ms
            || self.corpse_throw_landing(actor, flight.object, direction) != Ok(flight.destination)
        {
            return false;
        }
        flight.in_flight = true;
        flight.expires_ms = self.now_ms() + CORPSE_THROW_FALLBACK_MS;
        let mut next = self.corpse_drags.clone();
        next.get_mut(&actor).unwrap().throw = Some(flight);
        if !write(&next).is_ok_and(|record| self.inventory.store_mut().commit(&[record]).is_ok()) {
            return false;
        }
        self.corpse_drags = next;
        true
    }

    pub(super) fn tick_corpse_throws(&mut self, now: u64) {
        let mut ready = Vec::new();
        for (&actor, drag) in &mut self.corpse_drags {
            if let Some(drop) = drag.ground_drop {
                if now >= drop.expires_ms || self.zombies.packet(drag.zombie).is_some_and(|packet| {
                    packet.grapple.is_none() && packet.real_state == Some(ZOMBIE_ON_GROUND)
                }) {
                    ready.push(actor);
                }
                continue;
            }
            if drag
                .storage
                .as_ref()
                .is_some_and(|deposit| now > deposit.expires_ms)
            {
                drag.storage = None;
            }
            let Some(fence) = drag.throw else { continue };
            if !fence.in_flight && now >= fence.expires_ms {
                drag.throw = None;
            } else if fence.in_flight
                && (now >= fence.expires_ms
                    || self
                        .zombies
                        .packet(drag.zombie)
                        .is_some_and(|packet| fence.destination.finished(packet)))
            {
                ready.push(actor);
            }
        }
        for actor in ready {
            if let Err(error) = self.put_dragged_corpse_on_ground(actor) {
                eprintln!("could not save thrown corpse: {error}");
            }
        }
    }

    fn grab_human_corpse(&mut self, actor: i16, identity: (i16, u8)) -> Result<(), &'static str> {
        if self.corpse_drags.contains_key(&actor) {
            return Err("already dragging a corpse");
        }
        let square = self
            .find_butchery_body(actor, identity)
            .ok_or("corpse is unavailable")?;
        let (_, inventory, links) = self
            .inventory
            .corpse_at(square.x, square.y, square.z, identity)
            .ok_or("corpse inventory is unavailable")?;
        let appearance = self
            .inventory
            .store()
            .get(&Key::CorpseAppearance(square))
            .ok_or("corpse appearance is unavailable")?;
        self.start_corpse_drag(
            actor,
            identity,
            appearance,
            inventory,
            links,
            DragSource::Ground(square),
        )
    }

    fn start_corpse_drag(
        &mut self,
        actor: i16,
        identity: (i16, u8),
        appearance: Vec<u8>,
        inventory: ItemContainerData,
        links: lifecycle::CorpseLinks<i32>,
        source: DragSource,
    ) -> Result<(), &'static str> {
        let body = DeadBody::saved_human(&appearance)
            .map_err(|_| "invalid corpse appearance")?
            .filter(|body| !body.fake_dead)
            .ok_or("corpse cannot be dragged")?;
        let zombie = self
            .next_reanimated_zombie_id(None)
            .ok_or("no available zombie ID")?;
        let slot = self
            .reanimations
            .next_slot(self.corpse_drags.values().map(|drag| drag.slot))
            .ok_or("no available corpse descriptor slot")?;
        let [x, y, z] = body.position;
        let mut packet = ZombiePacket::new(zombie, x, y);
        packet.z = (z != 0.0).then_some(z as i8);
        packet.dir_angle_rads = body.angle;
        packet.outfit_id = self
            .outfits
            .as_ref()
            .and_then(|(_, table)| table.reanimated_player_id(body.female, slot))
            .unwrap_or_else(|| nec_game::outfit_table::pack(0x261, body.female, slot));
        packet.health = (nec_proto::zombie::HEALTH_SCALE * 1.8) as i16;
        packet.walk_type = 1;
        packet.boolean_variables =
            Some(0x0720 | (i16::from(body.skeleton) << 11) | (i16::from(body.fall_on_front) << 12));
        packet.skin_texture_index = i32::from(body.skin_texture_index);
        packet.reanimated_body = Some(BodyId {
            id: identity.0,
            type_index: identity.1,
        });
        packet.grapple = Some(GrappleBlock {
            grappled_by: actor,
            shared_grapple_type: match &source {
                DragSource::Ground(_) => "BwdDrag",
                DragSource::Stored(..) => "PickUpCorpseItem",
            }
            .into(),
        });
        let entity = Entity {
            outfit_slot: slot,
            packet: packet.clone(),
            inventory,
            links,
        };
        let entry = Entry {
            origin: Origin {
                position: body.position,
                angle: body.angle,
                deadline: -1.0,
                female: body.female,
                visual: body.visual.to_vec(),
            },
            phase: Phase::Waiting,
        };
        let descriptor = self.reanimated_descriptor(&entry, &entity);
        let mut next = self.corpse_drags.clone();
        next.insert(
            actor,
            Drag {
                zombie,
                slot,
                appearance,
                inventory: entity.inventory.encode(),
                descriptor: descriptor.clone(),
                throw: None,
                ground_drop: None,
                storage: None,
                retrieved_from: match &source {
                    DragSource::Ground(_) => None,
                    DragSource::Stored(container, _) => Some(container.clone()),
                },
            },
        );
        let writes = vec![write(&next)?];
        match &source {
            DragSource::Ground(square) => self
                .inventory
                .retire_corpse(*square, writes)
                .map_err(|_| "could not detach corpse")?,
            DragSource::Stored(container, id) => {
                let edit = ItemEdit {
                    container: container.clone(),
                    remove: Some(*id),
                    insert: None,
                };
                self.inventory
                    .apply_item_edits(&[edit], writes)
                    .map_err(|_| "could not remove stored corpse")?;
            }
        }
        self.corpse_drags = next;
        match source {
            DragSource::Ground(square) => {
                self.corpse_expiry.forget(identity.0);
                for (owner, reply) in self.transactions.corpse_removed(square) {
                    self.push(
                        Target::Player(owner as i16),
                        PacketType::ItemTransaction,
                        reply.encode(),
                    );
                }
            }
            DragSource::Stored(container, id) => {
                if let Some(at) = corpse_container_square(&container) {
                    self.announce_m8_square(
                        at,
                        PacketType::RemoveInventoryItemFromContainer,
                        nec_proto::inventory::encode_remove_items(&container, &[id]),
                    );
                }
            }
        }
        self.push(Target::Near, PacketType::ZombieDescriptors, descriptor);
        self.zombies.insert(packet);
        Ok(())
    }

    pub(super) fn put_dragged_corpse_on_ground(&mut self, actor: i16) -> Result<(), &'static str> {
        self.finish_corpse_release(actor, None)
    }

    fn finish_corpse_release(
        &mut self,
        actor: i16,
        storage: Option<ContainerId>,
    ) -> Result<(), &'static str> {
        let mut next = self.corpse_drags.clone();
        let mut drag = next.remove(&actor).ok_or("no corpse is being dragged")?;
        let body = DeadBody::saved_human(&drag.appearance)
            .map_err(|_| "invalid dragged corpse")?
            .ok_or("invalid dragged corpse")?;
        let mut angle = body.angle;
        let mut position = self
            .positions
            .get(&actor)
            .map_or(body.position, |&(x, y, z)| [x, y, z.floor()]);
        if let Some(drop) = drag.ground_drop {
            position = drop.anchor;
            // A delayed or invalid owner snapshot cannot carry a released
            // body along with the player, through a wall or onto another floor.
            if let Some(packet) = self.zombies.packet(drag.zombie) {
                let from = drop.anchor.map(|v| v.floor() as i32);
                let tile = [packet.x.floor() as i32, packet.y.floor() as i32, from[2]];
                if landed(packet, tile)
                    && packet.dir_angle_rads.is_finite()
                    && (packet.x - position[0]).hypot(packet.y - position[1]) <= 1.5
                    && (tile == from || (from[0].abs_diff(tile[0]) + from[1].abs_diff(tile[1]) == 1
                        && self.corpse_landing_edge_clear(from, tile)
                        && self.corpse_landing_floor(actor, tile) == Ok(tile)))
                {
                    position = [packet.x, packet.y, position[2]];
                    angle = packet.dir_angle_rads;
                }
            }
        }
        if let Some(fence) = drag.throw.filter(|fence| fence.in_flight) {
            let landing = fence.destination.landing;
            let [x, y, z] = landing.map(|coordinate| coordinate as f32);
            position = self
                .zombies
                .packet(drag.zombie)
                .filter(|packet| {
                    fence
                        .destination
                        .observed_landing(packet)
                        .is_some_and(|tile| {
                            tile == landing
                                || (self.corpse_landing_floor(actor, tile) == Ok(tile)
                                    && fence.destination.counter.is_some_and(|counter| {
                                        self.corpse_landing_edge_clear(counter, tile)
                                    }))
                        })
                })
                .map_or([x + 0.5, y + 0.5, z], |packet| [packet.x, packet.y, z]);
        }
        let [x, y, z] = position.map(|value| value.floor() as i32);
        let index =
            i16::try_from(self.inventory.corpses_on(x, y, z)).map_err(|_| "too many corpses")?;
        let mut death = lifecycle::PlayerDeath {
            position,
            object_id: None,
            character: (drag.zombie, CHARACTER_ZOMBIE),
            killer: (-1, 0),
            angle,
            fall_on_front: body.fall_on_front,
            reanimate_time: -1.0,
            index,
        };
        let inventory =
            ItemContainerData::decode(&drag.inventory).map_err(|_| "invalid detached inventory")?;
        let saved = saved_order(&inventory.items);
        let links =
            DeadBody::saved_links(&drag.appearance).map_err(|_| "invalid detached corpse links")?;
        let [worn, attached] = links.map(|links| {
            links
                .into_iter()
                .filter_map(|(location, id)| {
                    let index = saved.iter().position(|item| item.id() == id)?;
                    Some((location, i16::try_from(index).ok()?))
                })
                .collect::<Vec<_>>()
        });
        let (id, stored) = if let Some(container) = storage {
            let registry = self
                .inventory
                .catalog()
                .lookup(if body.female {
                    "Base.CorpseFemale"
                } else {
                    "Base.CorpseMale"
                })
                .ok_or("missing corpse item type")?;
            let skeleton = body.skeleton;
            let body_id = self
                .inventory
                .next_corpse_id()
                .ok_or("no available body ID")?;
            let appearance = DeadBody::relocate_saved_human(drag.appearance, position, body_id)
                .map_err(|_| "invalid body appearance")?;
            let saved = DeadBody::encode_saved(&appearance, &inventory)
                .map_err(|_| "invalid corpse loot")?;
            let item = ItemRecord::fresh_human_corpse(registry, body_id, &saved, skeleton)
                .ok_or("could not encode stored corpse item")?;
            let edit = ItemEdit {
                container,
                remove: None,
                insert: Some(item),
            };
            self.inventory
                .commit_stored_corpse(body_id, &edit, vec![write(&next)?])
                .map_err(|_| "could not save stored corpse")?;
            ((body_id, lifecycle::DEAD_BODY_TYPE), Some(edit))
        } else {
            if angle != body.angle {
                DeadBody::set_saved_human_angle(&mut drag.appearance, angle)
                    .map_err(|_| "invalid released corpse angle")?;
            }
            let (id, _) = self
                .inventory
                .restore_human_corpse(position, drag.appearance, &inventory, vec![write(&next)?])
                .map_err(|_| "could not return corpse to ground")?;
            // The released corpse now belongs to the temporary grapple zombie.
            self.corpse_expiry.remember_zombie(id.0, drag.zombie, CorpseSquare { x, y, z, index });
            self.corpse_expiry.released(id.0, actor);
            (id, None)
        };
        self.corpse_drags = next;
        if self.zombies.kill(drag.zombie) {
            death.object_id = Some(id);
            self.push(
                Target::Near,
                PacketType::ZombieDeath,
                death.encode_with_inventory(&inventory, &worn, &attached),
            );
        }
        if let Some(edit) = stored {
            let mut remove = id.0.to_be_bytes().to_vec();
            remove.push(id.1);
            remove.extend(drag.zombie.to_be_bytes());
            remove.push(CHARACTER_ZOMBIE);
            self.push(Target::Near, PacketType::RemoveCorpseFromMap, remove);
            if let (Some(at), Some(item)) = (corpse_container_square(&edit.container), edit.insert)
            {
                self.announce_m8_square(
                    at,
                    PacketType::AddInventoryItemToContainer,
                    nec_proto::inventory::encode_add_items(&edit.container, &[item]),
                );
            }
        }
        Ok(())
    }

    pub(super) fn release_corpse_on_exit(&mut self, actor: i16) {
        if self.corpse_drags.contains_key(&actor) {
            if let Err(error) = self.put_dragged_corpse_on_ground(actor) {
                eprintln!("could not release corpse for player {actor}: {error}");
            }
        }
    }

    pub(super) fn finish_dragged_zombie_death(&mut self, zombie: i16) -> bool {
        let actor = self
            .corpse_drags
            .iter()
            .find_map(|(&actor, drag)| (drag.zombie == zombie).then_some(actor));
        if let Some(actor) = actor {
            if let Err(error) = self.put_dragged_corpse_on_ground(actor) {
                eprintln!("could not release dragged corpse: {error}");
            }
        }
        actor.is_some()
    }

    pub(super) fn restore_detached_corpses(&mut self) {
        let Some(bytes) = self.inventory.store().meta(SAVE_KEY) else {
            return;
        };
        match serde_json::from_slice::<Drags>(&bytes) {
            Ok(drags) => self.corpse_drags = drags,
            Err(error) => {
                eprintln!("could not read detached corpses: {error}");
                return;
            }
        }
        for actor in self.corpse_drags.keys().copied().collect::<Vec<_>>() {
            if let Err(error) = self.put_dragged_corpse_on_ground(actor) {
                eprintln!("could not recover detached corpse: {error}");
            }
        }
    }
}

fn corpse_container_square(container: &ContainerId) -> Option<(i32, i32, i32)> {
    match *container {
        ContainerId::ObjectContainer { x, y, z, .. } | ContainerId::Vehicle { x, y, z, .. } => {
            Some((x, y, i32::from(z)))
        }
        _ => None,
    }
}

fn landed(packet: &ZombiePacket, destination: [i32; 3]) -> bool {
    let [x, y, z] = destination;
    packet.grapple.is_none()
        && packet.real_state == Some(ZOMBIE_ON_GROUND)
        && packet.x.is_finite()
        && packet.y.is_finite()
        && packet.x.floor() as i32 == x
        && packet.y.floor() as i32 == y
        && i32::from(packet.z.unwrap_or(0)) == z
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::{fixtures, inventory::Inventory, loot::LootTables};
    use nec_persist::SqliteStore;

    #[test]
    fn authored_windows_match_stock_counter_and_lower_floor_landings() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        game.prepare_character(1, "window-thrower", 0, &[], &[], &[])
            .unwrap();
        for (start, at, landing, counter) in [
            (
                [10784, 9426, 0],
                [10784, 9426, 0],
                [10784, 9424, 0],
                Some([10784, 9425, 0]),
            ),
            ([10747, 9416, 1], [10747, 9417, 1], [10747, 9417, 0], None),
        ] {
            let [x, y, z] = at;
            let index = game.site((x, y, z)).unwrap().sprites.iter().position(|&sprite| {
                matches!(data.world.tiles().class_of(sprite), Some(nec_world::ObjectClass::Window(window)) if window.north)
            }).unwrap() as i16;
            let window = ThrowObject { at, index };
            assert_eq!(
                game.corpse_window_landing(1, window, start),
                Err("window is obstructed")
            );
            game.positions.insert(
                1,
                (
                    start[0] as f32 + 0.5,
                    start[1] as f32 + 0.5,
                    start[2] as f32,
                ),
            );
            let mut smash = vec![1];
            smash.extend(index.to_be_bytes());
            smash.extend(x.to_be_bytes());
            smash.extend(y.to_be_bytes());
            smash.extend([z as u8, 0]);
            game.on_smash_window(1, &smash);
            let destination = game.corpse_window_landing(1, window, start).unwrap();
            assert_eq!(destination.landing, landing);
            assert_eq!(destination.counter, counter);
            let mut packet = ZombiePacket::new(1, landing[0] as f32 + 0.5, landing[1] as f32 + 0.5);
            packet.real_state = Some(ZOMBIE_ON_GROUND);
            assert!(destination.finished(&packet));
            if let Some([x, y, _]) = counter {
                packet.x = 10783.889;
                packet.y = 9425.127;
                assert_eq!(
                    destination.observed_landing(&packet),
                    Some([10783, 9425, 0])
                );
                packet.x -= 2.0;
                assert!(!destination.finished(&packet));
                packet.x = x as f32 + 0.2;
                packet.y = y as f32 + 0.6;
                assert!(destination.finished(&packet));
                assert!(!landed(&packet, landing));
                packet.grapple = Some(GrappleBlock {
                    grappled_by: 1,
                    shared_grapple_type: "BwdDragHeadOnFront".into(),
                });
                assert!(!destination.finished(&packet));
                packet.grapple = None;
                packet.z = Some(1);
                assert!(!destination.finished(&packet));
            }
        }
    }

    #[test]
    fn interrupted_corpse_drag_restores_one_body_with_its_loot() {
        let path = std::env::temp_dir().join(format!(
            "necrod-interrupted-corpse-drag-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let open = || {
            Game::new(Inventory::new(
                Box::new(fixtures::FakeMap),
                Box::new(SqliteStore::open(&path).unwrap()),
                fixtures::catalog(),
                LootTables::default(),
                1,
            ))
        };
        let mut game = open();
        let start = [10.5, 10.5, 1.0];
        let marker = ItemRecord::plain(7, 7_000_111);
        let mut inventory = ItemContainerData::new("inventorymale", 8);
        inventory.items.push(marker.clone());
        let (square, identity) = game.next_corpse(start).unwrap();
        let body = DeadBody {
            position: start,
            female: false,
            descriptor: None,
            was_zombie: true,
            persistent_outfit_id: 0,
            visual: &lifecycle::default_visual(),
            object_id: identity,
            container_id: 100,
            inventory: &inventory,
            worn: &[],
            attached: &[],
            fall_on_front: false,
            angle: 0.0,
            death_time: 0.0,
            reanimate_time: -1.0,
        };
        game.inventory.add_corpse(square, &body, None).unwrap();
        game.positions.insert(1, start.into());
        game.grab_human_corpse(1, identity).unwrap();
        assert_eq!(game.inventory.corpses_on(10, 10, 1), 0);

        // Model the durable state after a throw has entered its animation.
        let landing = [10, 9, 0];
        game.corpse_drags.get_mut(&1).unwrap().throw = Some(CorpseThrow {
            object: ThrowObject {
                index: 1,
                at: [10, 10, 1],
            },
            direction: None,
            destination: ThrowDestination {
                landing,
                counter: None,
                counter_sides: None,
            },
            in_flight: true,
            expires_ms: CORPSE_THROW_FALLBACK_MS,
        });
        game.inventory
            .store_mut()
            .commit(&[write(&game.corpse_drags).unwrap()])
            .unwrap();
        drop(game);

        let [x, y, z] = landing;
        for _ in 0..2 {
            let game = open();
            assert!(game.corpse_drags.is_empty());
            assert_eq!(game.inventory.corpses_on(10, 10, 1), 0);
            let bodies = game.inventory.store().corpses_in_chunk(x / 8, y / 8);
            let [restored] = bodies.as_slice() else {
                panic!("expected exactly one recovered corpse");
            };
            assert_eq!(
                (restored.square.x, restored.square.y, restored.square.z),
                (x, y, z)
            );
            let id = DeadBody::saved_id(&restored.appearance).unwrap();
            assert_eq!(
                game.inventory.corpse_at(x, y, z, id).unwrap().1.items,
                [marker.clone()]
            );
        }
        std::fs::remove_file(path).unwrap();
    }
}
