use super::topology::{At, CollectorState, Form};
use super::{Game, Reject};
use nec_game::inventory::ItemEdit;
use nec_persist::{Key, StoreWrite};
use nec_proto::inventory::{encode_external_water_change, ContainerId};
use nec_proto::map_object::ObjectBody;
use nec_proto::timed_action::{arguments, Argument, ObjectRef, TimedRequest};
use nec_proto::PacketType;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Job {
    fixture: ObjectRef,
    identity: FixtureIdentity,
    wrench: i32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct FixtureIdentity {
    sprite: i32,
    durable: Option<i32>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct CollectorSource {
    pub at: At,
    pub id: i32,
    pub water: f32,
    pub tainted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct AmphoraLid {
    target: ObjectRef,
    id: i32,
    sprite: i32,
    closing: bool,
}

#[derive(Clone, Copy)]
pub(super) struct CollectorDraw {
    pub at: At,
    pub id: i32,
    pub water: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct EmptyCollector {
    target: ObjectRef,
    id: i32,
    pub(super) duration: i64,
}

impl EmptyCollector {
    pub(super) fn targets(&self, at: At, id: i32) -> bool {
        self.id == id && fixture_at(self.target) == at
    }
}

fn fixture_at(fixture: ObjectRef) -> At {
    (fixture.x, fixture.y, i32::from(fixture.z))
}

fn connection_key(at: At, index: usize, sprite: i32) -> Key {
    Key::Meta(format!(
        "m6:plumbing:{}:{}:{}:{index}:{sprite}",
        at.0, at.1, at.2
    ))
}

impl Game {
    pub(super) fn prepare_plumbing(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args = arguments(&request.arguments).map_err(|_| "invalid plumbing arguments")?;
        if !matches!(Argument::named(&args, "character"), Some(Argument::Player(id, 0)) if self.wire_player_is(actor, *id))
        {
            return Err("wrong plumbing actor");
        }
        let Some(Argument::Object(fixture)) = Argument::named(&args, "itemToPipe") else {
            return Err("missing fixture");
        };
        let Some(Argument::Item(ContainerId::PlayerInventory { player }, wrench)) =
            Argument::named(&args, "wrench")
        else {
            return Err("missing plumbing wrench");
        };
        if !self.wire_player_is(actor, *player) {
            return Err("wrench belongs to another player");
        }
        let (identity, _) = self.piped_fixture(*fixture).ok_or("not a piped fixture")?;
        let job = Job {
            fixture: *fixture,
            identity,
            wrench: *wrench,
        };
        self.check_plumbing(actor, job)?;
        Ok(job)
    }

    fn piped_fixture(&self, fixture: ObjectRef) -> Option<(FixtureIdentity, bool)> {
        let at = fixture_at(fixture);
        let square = self.site(at)?;
        let index = usize::try_from(fixture.index).ok()?;
        let (sprite, durable, connected) = if let Some(&sprite) = square.sprites.get(index) {
            (
                sprite,
                None,
                self.has_plumbing_connection(at, index, sprite),
            )
        } else {
            let (_, row) = self.dynamic_object(at, i32::from(fixture.index))?;
            let connected = match row.form {
                Form::MovedPipedFixture { connected, .. } => connected,
                Form::MovedLaundry {
                    kind, connected, ..
                } => kind.plumbing(connected)?,
                _ => return None,
            };
            (row.sprite, Some(row.id), connected)
        };
        let source = self.map.as_ref()?.tiles().water_source(sprite)?;
        (source.piped && !source.infinite)
            .then_some((FixtureIdentity { sprite, durable }, connected))
    }

    fn check_plumbing(&mut self, actor: i16, job: Job) -> Result<(), &'static str> {
        let at = fixture_at(job.fixture);
        if self.dead.contains(&actor)
            || !self.near_site(actor, at, 2.75)
            || !self.house_interaction_allowed(actor, at.0, at.1)
            || self.piped_fixture(job.fixture) != Some((job.identity, false))
            || self
                .find_collector(job.fixture, job.identity.sprite)
                .is_none()
        {
            return Err("fixture or roof collector is unavailable");
        }
        if !self
            .hands
            .get(&actor)
            .is_some_and(|&hands| hands.0 == job.wrench || hands.1 == job.wrench)
        {
            return Err("equip a pipe wrench first");
        }
        let inventory = self
            .inventory
            .items_in(&ContainerId::PlayerInventory { player: actor })
            .map_err(|_| "plumbing inventory is unavailable")?;
        let wrench = inventory
            .iter()
            .find(|item| item.id() == job.wrench)
            .filter(|item| item.condition().unwrap_or(1) > 0)
            .and_then(|item| self.inventory.catalog().info(item.registry_id()));
        if wrench.is_none_or(|info| {
            info.full_type != "Base.PipeWrench"
                && !info.script.tags.iter().any(|tag| tag == "base:pipewrench")
        }) {
            return Err("invalid pipe wrench");
        }
        Ok(())
    }

    pub(super) fn finish_plumbing(&mut self, actor: i16, job: Job) -> Result<(), Reject> {
        self.check_plumbing(actor, job)
            .map_err(Reject::Unsupported)?;
        let at = fixture_at(job.fixture);
        let index = job.fixture.index;
        if let Some(id) = job.identity.durable {
            let mut rows = self.objects_on_site(at);
            let row = rows
                .iter_mut()
                .find(|row| row.id == id)
                .ok_or(Reject::Unsupported("moved fixture no longer exists"))?;
            let connected = match &mut row.form {
                Form::MovedPipedFixture { connected, .. }
                | Form::MovedLaundry { connected, .. } => connected,
                _ => {
                    return Err(Reject::Unsupported(
                        "target is no longer a moved piped fixture",
                    ))
                }
            };
            *connected = true;
            self.commit_topology(at, rows, &[], Vec::new())
                .map_err(Reject::Unsupported)?;
            let mut mod_data = vec![1];
            mod_data.extend(index.to_be_bytes());
            mod_data.extend(job.fixture.x.to_be_bytes());
            mod_data.extend(job.fixture.y.to_be_bytes());
            mod_data.extend([job.fixture.z as u8, 1]);
            nec_proto::map_object::write_fixture_plumbing(&mut mod_data, true);
            self.announce_m8_square(at, PacketType::ObjectModData, mod_data);
        } else {
            let key = connection_key(at, index as usize, job.identity.sprite);
            self.inventory
                .store_mut()
                .commit(&[StoreWrite::put(key, vec![1])])
                .map_err(|error| Reject::Storage(error.to_string()))?;
        }
        self.announce_m8_square(
            at,
            PacketType::ObjectChange,
            encode_external_water_change(at, i32::from(index)),
        );
        Ok(())
    }

    pub(super) fn fixture_plumbed(&self, fixture: ObjectRef, sprite: i32) -> bool {
        self.has_plumbing_connection(fixture_at(fixture), fixture.index as usize, sprite)
    }

    fn has_plumbing_connection(&self, at: At, index: usize, sprite: i32) -> bool {
        self.inventory
            .store()
            .get(&connection_key(at, index, sprite))
            .as_deref()
            == Some(&[1])
    }

    pub(super) fn shift_plumbing_connections(
        &self,
        at: At,
        sprites: &[i32],
        removed: usize,
    ) -> Vec<StoreWrite> {
        let mut writes = Vec::new();
        let mut shifted = Vec::new();
        for (index, &sprite) in sprites.iter().enumerate().skip(removed) {
            if self.has_plumbing_connection(at, index, sprite) {
                writes.push(StoreWrite::delete(connection_key(at, index, sprite)));
                if index > removed {
                    shifted.push(StoreWrite::put(
                        connection_key(at, index - 1, sprite),
                        vec![1],
                    ));
                }
            }
        }
        writes.extend(shifted);
        writes
    }

    pub(super) fn plumbed_fixture_body(
        &self,
        at: At,
        index: usize,
        sprite: i32,
    ) -> Option<ObjectBody> {
        let water = self.map.as_ref()?.tiles().water_source(sprite)?;
        (water.piped && self.has_plumbing_connection(at, index, sprite))
            .then_some(ObjectBody::ExternalWater)
    }

    fn find_collector(&self, fixture: ObjectRef, sprite: i32) -> Option<CollectorSource> {
        let (x, y, z) = fixture_at(fixture);
        let source = self.map.as_ref()?.tiles().water_source(sprite)?;
        let Some(footprint) = source.footprint else {
            return self.find_collector_above((x, y, z));
        };
        let (offset_x, offset_y) = footprint.offset;
        let (width, height) = footprint.size;
        // Stock visits columns first and takes the first footprint tile with
        // any result, including an empty collector.
        (0..width)
            .flat_map(|dx| (0..height).map(move |dy| (x - offset_x + dx, y - offset_y + dy, z)))
            .find_map(|at| self.find_collector_above(at))
    }

    fn find_collector_above(&self, (x, y, z): At) -> Option<CollectorSource> {
        let mut empty = None;
        let neighbors = (-1..=1)
            .flat_map(|dy| (-1..=1).map(move |dx| (dx, dy)))
            .filter(|&offset| offset != (0, 0));
        for (dx, dy) in std::iter::once((0, 0)).chain(neighbors) {
            let at = (x + dx, y + dy, z + 1);
            // Stock takes the first eligible object on each square.
            if let Some(source) = self.object_rows(at).iter().find_map(|object| {
                let Form::RainCollector(collector) = &object.form else {
                    return None;
                };
                Some(CollectorSource {
                    at,
                    id: object.id,
                    water: collector.water,
                    tainted: collector.tainted,
                })
            }) {
                if source.water > 0.0 {
                    return Some(source);
                }
                empty.get_or_insert(source);
            }
        }
        empty
    }

    pub(super) fn plumbed_collector(&mut self, fixture: ObjectRef) -> Option<CollectorSource> {
        let (identity, _) = self.piped_fixture(fixture)?;
        if let Some((_, previous)) = self
            .plumbing_sources
            .get(&fixture)
            .filter(|(cached, _)| *cached == identity)
        {
            if let Some(Form::RainCollector(collector)) = self
                .object_rows(previous.at)
                .iter()
                .find(|object| object.id == previous.id)
                .map(|object| &object.form)
            {
                if collector.water > 0.0 {
                    return Some(CollectorSource {
                        water: collector.water,
                        tainted: collector.tainted,
                        ..*previous
                    });
                }
            }
        }
        self.plumbing_sources.remove(&fixture);
        let source = self
            .find_collector(fixture, identity.sprite)
            .filter(|collector| collector.water > 0.0)?;
        self.plumbing_sources.insert(fixture, (identity, source));
        Some(source)
    }

    pub(super) fn collector_at(&self, at: At, index: usize) -> Option<CollectorSource> {
        if let Some((id, collector)) = self.authored_dispenser_at(at, index) {
            return Some(CollectorSource { at, id, water: collector.water, tainted: collector.tainted });
        }
        let (_, object) = self.dynamic_object(at, i32::try_from(index).ok()?)?;
        let Form::RainCollector(collector) = &object.form else {
            return None;
        };
        Some(CollectorSource {
            at,
            id: object.id,
            water: collector.water,
            tainted: collector.tainted,
        })
    }

    pub(super) fn collector_fluid(
        &self,
        at: At,
        id: i32,
    ) -> Option<nec_proto::fluid::FluidContainer> {
        if id < 0 {
            let live = self.authored_dispenser_index(at, id)?;
            return self.authored_dispenser_at(at, live).map(|(_, collector)| collector.fluid());
        }
        let object = self.object_rows(at).iter().find(|object| object.id == id)?;
        let Form::RainCollector(collector) = &object.form else {
            return None;
        };
        Some(collector.fluid())
    }

    pub(super) fn commit_collector_fluids(
        &mut self,
        changes: &[(At, i32, nec_proto::fluid::FluidContainer)],
        edits: &[ItemEdit],
    ) -> Result<(), Reject> {
        self.commit_collector_fluids_with(changes, edits, Vec::new())
    }

    pub(super) fn commit_collector_fluids_with(
        &mut self,
        changes: &[(At, i32, nec_proto::fluid::FluidContainer)],
        edits: &[ItemEdit],
        mut writes: Vec<StoreWrite>,
    ) -> Result<(), Reject> {
        if changes.is_empty() {
            return self.inventory.apply_item_edits(edits, writes);
        }
        let mut squares = Vec::new();
        let mut sync = Vec::new();
        for (at, id, fluid) in changes {
            if *id < 0 {
                let live = self.authored_dispenser_index(*at, *id)
                    .ok_or(Reject::Unsupported("dispenser is missing"))?;
                let (_, mut state) = self.authored_dispenser_at(*at, live)
                    .ok_or(Reject::Unsupported("dispenser is missing"))?;
                state.set_fluid(fluid);
                writes.push(super::topology::dispenser_write(*at, *id, fluid));
                sync.push((*at, live, 100, state));
                continue;
            }
            let base = self
                .site(*at)
                .ok_or(Reject::Unsupported("collector square missing"))?
                .sprites
                .len();
            let position =
                if let Some(position) = squares.iter().position(|(square, _)| square == at) {
                    position
                } else {
                    squares.push((*at, self.objects_on_site(*at)));
                    squares.len() - 1
                };
            let (index, object) = squares[position]
                .1
                .iter_mut()
                .enumerate()
                .find(|(_, object)| object.id == *id)
                .ok_or(Reject::Unsupported("collector is missing"))?;
            let Form::RainCollector(collector) = &mut object.form else {
                return Err(Reject::Unsupported("not a rain collector"));
            };
            collector.set_fluid(fluid);
            sync.push((*at, base + index, object.health, collector.clone()));
        }
        self.commit_topologies(squares, edits, writes)
            .map_err(Reject::Unsupported)?;
        for (at, index, health, state) in sync {
            self.sync_rain_collector(at, index, health, state);
        }
        Ok(())
    }

    pub(super) fn prepare_amphora_lid(
        &self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<AmphoraLid, &'static str> {
        let args = arguments(&request.arguments).map_err(|_| "invalid lid arguments")?;
        if !matches!(Argument::named(&args, "character"), Some(Argument::Player(id, 0)) if self.wire_player_is(actor, *id)) {
            return Err("wrong lid actor");
        }
        let Some(Argument::Object(target)) = Argument::named(&args, "barrel") else {
            return Err("missing amphora");
        };
        let source = self.empty_collector_source(actor, *target)?;
        let (_, object) = self.dynamic_object(source.at, i32::from(target.index))
            .ok_or("missing amphora")?;
        let tiles = self.map.as_ref().ok_or("missing amphora tile definitions")?.tiles();
        let closing = match object.name.as_str() {
            "Amphora" => true,
            "AmphoraClosed" => false,
            _ => return Err("target is not an amphora"),
        };
        let (current, next) = if closing { ([33, 35], [32, 34]) } else { ([32, 34], [33, 35]) };
        let facing = current.iter().position(|index| {
            tiles.sprite_id(&format!("crafted_04_{index}")) == Some(object.sprite)
        }).ok_or("invalid amphora sprite")?;
        let sprite = tiles.sprite_id(&format!("crafted_04_{}", next[facing]))
            .ok_or("missing amphora lid sprite")?;
        Ok(AmphoraLid { target: *target, id: source.id, sprite, closing })
    }

    pub(super) fn finish_amphora_lid(&mut self, actor: i16, job: AmphoraLid) -> Result<(), Reject> {
        let source = self.empty_collector_source(actor, job.target).map_err(Reject::Unsupported)?;
        if source.id != job.id {
            return Err(Reject::Unsupported("amphora was replaced"));
        }
        let index = job.target.index as usize;
        let (local, object) = self.dynamic_object(source.at, i32::from(job.target.index))
            .ok_or(Reject::Unsupported("missing amphora"))?;
        let mut replacement = object.clone();
        let Form::RainCollector(collector) = &mut replacement.form else {
            return Err(Reject::Unsupported("target is not an amphora"));
        };
        let (name, factor) = if job.closing { ("AmphoraClosed", 0.0) } else { ("Amphora", 0.4) };
        collector.set_amphora_rain_factor(factor);
        replacement.sprite = job.sprite;
        replacement.name = name.into();
        replacement.id = self.next_object_id().ok_or(Reject::Unsupported("object IDs exhausted"))?;
        let mut rows = self.objects_on_site(source.at);
        rows.remove(local);
        let new_index = index - local + rows.len();
        rows.push(replacement.clone());
        self.commit_topology(source.at, rows, &[], vec![]).map_err(Reject::Unsupported)?;
        self.tell_topology_removed(source.at, index);
        self.tell_topology_added(source.at, new_index, &replacement);
        Ok(())
    }

    pub(super) fn prepare_empty_collector(
        &self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<EmptyCollector, &'static str> {
        let args =
            arguments(&request.arguments).map_err(|_| "invalid empty-collector arguments")?;
        if !matches!(Argument::named(&args, "character"), Some(Argument::Player(id, 0)) if self.wire_player_is(actor, *id))
        {
            return Err("wrong empty-collector actor");
        }
        if self.timed.iter().any(|action| {
            action.online_id == actor && matches!(action.effect, super::Effect::EmptyCollector(_))
        }) {
            return Err("a collector emptying action is already in progress");
        }
        let Some(Argument::Object(target)) = Argument::named(&args, "object") else {
            return Err("missing rain collector");
        };
        let source = self.empty_collector_source(actor, *target)?;
        if self.timed.iter().any(|action| {
            matches!(&action.effect, super::Effect::FluidEmpty(job)
                if job.targets_collector(source.at, source.id))
        }) {
            return Err("collector already being emptied");
        }
        Ok(EmptyCollector {
            target: *target,
            id: source.id,
            duration: (source.water.max(100.0) * nec_proto::timed_action::DURATION_UNIT_MS as f32)
                .round() as i64,
        })
    }

    fn empty_collector_source(
        &self,
        actor: i16,
        target: ObjectRef,
    ) -> Result<CollectorSource, &'static str> {
        let &(x, y, z) = self
            .positions
            .get(&actor)
            .ok_or("unknown collector actor")?;
        if self.dead.contains(&actor)
            || self.pending_player_deaths.contains_key(&actor)
            || (x - target.x as f32 - 0.5).abs() > 2.0
            || (y - target.y as f32 - 0.5).abs() > 2.0
            || z.floor() != f32::from(target.z)
            || !self.house_interaction_allowed(actor, target.x, target.y)
        {
            return Err("collector is out of reach");
        }
        self.collector_at(fixture_at(target), target.index as usize)
            .ok_or("target is not a rain collector")
    }

    pub(super) fn empty_collector(
        &mut self,
        actor: i16,
        job: EmptyCollector,
        progress: f32,
    ) -> Result<(), Reject> {
        let source = self
            .empty_collector_source(actor, job.target)
            .map_err(Reject::Unsupported)?;
        if source.id != job.id {
            return Err(Reject::Unsupported("rain collector was replaced"));
        }
        let water = source.water * progress;
        if water <= 0.0 {
            return Ok(());
        }
        self.commit_collector_draw(
            CollectorDraw {
                at: source.at,
                id: source.id,
                water,
            },
            &[],
            Vec::new(),
        )
    }

    pub(super) fn commit_collector_draw(
        &mut self,
        draw: CollectorDraw,
        edits: &[ItemEdit],
        mut writes: Vec<StoreWrite>,
    ) -> Result<(), Reject> {
        if draw.id < 0 {
            let live = self.authored_dispenser_index(draw.at, draw.id)
                .ok_or(Reject::Unsupported("dispenser is missing"))?;
            let (_, mut state) = self.authored_dispenser_at(draw.at, live)
                .ok_or(Reject::Unsupported("dispenser is missing"))?;
            let mut fluid = state.fluid();
            fluid.consume(draw.water.min(fluid.amount()))
                .ok_or(Reject::Unsupported("invalid dispenser draw"))?;
            state.set_fluid(&fluid);
            writes.push(super::topology::dispenser_write(draw.at, draw.id, &fluid));
            self.inventory.apply_item_edits(edits, writes)?;
            self.sync_rain_collector(draw.at, live, 100, state);
            return Ok(());
        }
        let base = self
            .site(draw.at)
            .ok_or(Reject::Unsupported("collector square missing"))?
            .sprites
            .len();
        let mut rows = self.objects_on_site(draw.at);
        let (index, object) = rows
            .iter_mut()
            .enumerate()
            .find(|(_, object)| object.id == draw.id)
            .ok_or(Reject::Unsupported("collector is missing"))?;
        let Form::RainCollector(collector) = &mut object.form else {
            return Err(Reject::Unsupported("not a rain collector"));
        };
        if draw.water <= 0.0 || collector.water <= 0.0 {
            return Err(Reject::Unsupported("collector is empty"));
        }
        let mut fluid = collector.fluid();
        fluid
            .consume(draw.water.min(fluid.amount()))
            .ok_or(Reject::Unsupported("invalid collector draw"))?;
        collector.set_fluid(&fluid);
        let state: CollectorState = collector.clone();
        let health = object.health;
        self.commit_topology(draw.at, rows, edits, writes)
            .map_err(Reject::Unsupported)?;
        self.sync_rain_collector(draw.at, base + index, health, state);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::topology::Object;
    use nec_game::build_content::Collector;
    use nec_game::fixtures::store_with_failure_injection;
    use nec_persist::MemoryStore;
    use std::path::Path;

    #[test]
    fn collector_cancel_drains_the_current_volume_and_completion_clears_it() {
        use nec_proto::timed_action::NetTimedAction;
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let (store, fail_next) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 16));
        game.set_world(data.world.clone());
        let at = (10744, 9459, 0);
        let index = game.site(at).unwrap().sprites.len();
        let object = |id, water| {
            let mut state = CollectorState::new(Collector {
                capacity: 400.0,
                rain_factor: 0.4,
            });
            state.water = water;
            state.tainted = true;
            Object {
                id,
                name: "RainCollector".into(),
                sprite: data.world.tiles().sprite_id("carpentry_02_122").unwrap(),
                health: 100,
                max_health: 100,
                form: Form::RainCollector(state),
            }
        };
        game.commit_topology(at, vec![object(1, 200.0)], &[], vec![])
            .unwrap();
        game.prepare_character(1, "owner", 0, &[], &[], &[])
            .unwrap();
        game.positions.insert(1, (10744.5, 9458.5, 0.0));
        let peer = "127.0.0.1:30000".parse().unwrap();
        let message = |id| {
            use nec_proto::services::put_utf;
            let mut bytes = vec![id, 1, 0, 1];
            put_utf(&mut bytes, "ISEmptyRainBarrelAction");
            put_utf(&mut bytes, "");
            bytes.extend(2_i32.to_be_bytes());
            bytes.push(1);
            put_utf(&mut bytes, "character");
            bytes.extend([8, 0, 1, 0]);
            bytes.push(1);
            put_utf(&mut bytes, "object");
            bytes.extend([7, 1]);
            bytes.extend((index as i16).to_be_bytes());
            bytes.extend(at.0.to_be_bytes());
            bytes.extend(at.1.to_be_bytes());
            bytes.push(at.2 as u8);
            bytes
        };
        game.on_net_timed_action(peer, 1, &message(1));
        let pending = game.timed.last().unwrap();
        let super::super::Effect::EmptyCollector(first) = pending.effect else {
            panic!("empty collector was not queued");
        };
        assert_eq!(first.duration, 4000);
        game.on_net_timed_action(peer, 1, &message(3));
        assert_eq!(game.timed.len(), 1);

        game.commit_topology(at, vec![object(1, 120.0)], &[], vec![])
            .unwrap();
        fail_next();
        assert!(game.empty_collector(1, first, 0.5).is_err());
        assert_eq!(game.collector_at(at, index).unwrap().water, 120.0);
        game.skew_ms += 2000;
        game.on_net_timed_action(peer, 1, &NetTimedAction::reject(1, 1).encode());
        let partial = game.collector_at(at, index).unwrap();
        assert!((58.0..=60.0).contains(&partial.water), "{partial:?}");
        assert!(partial.tainted);
        assert!(game.timed.is_empty());

        game.commit_topology(at, vec![object(2, partial.water)], &[], vec![])
            .unwrap();
        assert!(game.empty_collector(1, first, 1.0).is_err());
        assert_eq!(game.collector_at(at, index).unwrap().water, partial.water);
        game.on_net_timed_action(peer, 1, &message(2));
        let pending = game.timed.last().unwrap();
        let super::super::Effect::EmptyCollector(second) = pending.effect else {
            panic!("empty collector was not queued");
        };
        assert_eq!(second.duration, 2000);
        game.skew_ms += 2000;
        game.tick();
        let done = game.collector_at(at, index).unwrap();
        assert_eq!(done.water, 0.0);
        assert!(!done.tainted);
    }

    #[test]
    fn plumbing_keeps_a_nonempty_source_until_it_empties_or_disappears() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let (store, fail_next) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 16));
        game.set_world(data.world.clone());
        let (x, y) = (10740, 9456);
        let sprite = data
            .world
            .tiles()
            .sprite_id("fixtures_bathroom_01_26")
            .unwrap();
        let index = game
            .site((x, y, 0))
            .unwrap()
            .sprites
            .iter()
            .position(|&tile| tile == sprite)
            .unwrap() as i16;
        let fixture = ObjectRef { x, y, z: 0, index };
        let direct = (x, y, 1);
        let mut adjacent = (-1..=1)
            .flat_map(|dy| (-1..=1).map(move |dx| (x + dx, y + dy, 1)))
            .filter(|&at| at != direct && game.site(at).is_some());
        let next = adjacent.next().unwrap();
        let other = adjacent.next().unwrap();
        let collector_sprite = data.world.tiles().sprite_id("carpentry_02_54").unwrap();
        let object = |id, water| {
            let mut state = CollectorState::new(Collector {
                capacity: 400.0,
                rain_factor: 0.4,
            });
            state.water = water;
            Object {
                id,
                name: "RainCollector".into(),
                sprite: collector_sprite,
                health: 100,
                max_health: 100,
                form: Form::RainCollector(state),
            }
        };
        game.commit_topologies(
            vec![
                (direct, vec![object(1, 0.0)]),
                (next, vec![object(2, 3.25)]),
                (other, vec![object(3, 3.0)]),
            ],
            &[],
            vec![],
        )
        .unwrap();
        game.prepare_character(1, "plumber", 0, &[], &[], &[])
            .unwrap();
        game.positions.insert(1, (10741.5, 9457.5, 0.0));
        let wrench = game.inventory.catalog().lookup("Base.PipeWrench").unwrap();
        let wrench = game.inventory.build_item(wrench, 9001).unwrap();
        game.inventory
            .insert_item(&ContainerId::PlayerInventory { player: 1 }, wrench)
            .unwrap();
        game.hands.insert(1, (9001, -1));
        let job = Job {
            fixture,
            identity: FixtureIdentity {
                sprite,
                durable: None,
            },
            wrench: 9001,
        };
        fail_next();
        assert!(game.finish_plumbing(1, job).is_err());
        assert!(!game.fixture_plumbed(fixture, sprite));
        game.finish_plumbing(1, job).unwrap();
        assert_eq!(
            game.plumbed_fixture_body((x, y, 0), index as usize, sprite),
            Some(ObjectBody::ExternalWater)
        );
        let source = game.plumbed_collector(fixture).unwrap();
        assert_eq!(source.id, 2);
        game.commit_topology(direct, vec![object(1, 4.0)], &[], vec![])
            .unwrap();
        assert_eq!(game.plumbed_collector(fixture).unwrap().id, 2);
        let draw = CollectorDraw {
            at: source.at,
            id: source.id,
            water: 1.0,
        };
        let key = Key::Meta("plumbing-test-atomic".into());
        fail_next();
        assert!(game
            .commit_collector_draw(draw, &[], vec![StoreWrite::put(key.clone(), vec![1])])
            .is_err());
        assert_eq!(game.plumbed_collector(fixture).unwrap().water, 3.25);
        assert!(game.inventory.store().get(&key).is_none());
        game.commit_collector_draw(draw, &[], vec![StoreWrite::put(key.clone(), vec![1])])
            .unwrap();
        assert_eq!(game.plumbed_collector(fixture).unwrap().water, 2.25);
        assert_eq!(game.inventory.store().get(&key), Some(vec![1]));
        game.commit_topology(next, vec![], &[], vec![]).unwrap();
        assert_eq!(game.plumbed_collector(fixture).unwrap().id, 1);
        game.commit_collector_draw(
            CollectorDraw {
                at: direct,
                id: 1,
                water: 4.0,
            },
            &[],
            vec![],
        )
        .unwrap();
        assert_eq!(game.plumbed_collector(fixture).unwrap().id, 3);

        let beyond_first_tile = (x + 2, y - 1, 1);
        game.commit_topologies(
            vec![
                (direct, vec![]),
                (other, vec![]),
                (beyond_first_tile, vec![object(4, 2.0)]),
            ],
            &[],
            vec![],
        )
        .unwrap();
        assert!(game.find_collector_above((x, y, 0)).is_none());
        assert_eq!(game.plumbed_collector(fixture).unwrap().id, 4);

        game.commit_topology(direct, vec![object(1, 0.0)], &[], vec![])
            .unwrap();
        assert_eq!(game.plumbed_collector(fixture).unwrap().id, 4);
        game.plumbing_sources.clear();
        assert_eq!(game.find_collector(fixture, sprite).unwrap().id, 1);
        assert!(game.plumbed_collector(fixture).is_none());

        let at = (x, y, 0);
        let index = game.site(at).unwrap().sprites.len() as i16;
        let placed = ObjectRef { index, ..fixture };
        let make_fixture = |id| Object {
            id,
            name: "Moved fixture".into(),
            sprite,
            health: 100,
            max_health: 100,
            form: Form::MovedPipedFixture {
                connected: false,
                render_y_offset: 0,
                item_registry: None,
            },
        };
        game.commit_topologies(
            vec![(at, vec![make_fixture(8)]), (direct, vec![object(1, 3.5)])],
            &[],
            vec![],
        )
        .unwrap();
        let moved_job = Job {
            fixture: placed,
            identity: FixtureIdentity {
                sprite,
                durable: Some(8),
            },
            wrench: 9001,
        };
        assert_eq!(
            game.piped_fixture(placed),
            Some((moved_job.identity, false))
        );
        fail_next();
        assert!(game.finish_plumbing(1, moved_job).is_err());
        assert_eq!(
            game.piped_fixture(placed),
            Some((moved_job.identity, false))
        );

        game.commit_topology(at, vec![make_fixture(9)], &[], vec![])
            .unwrap();
        assert!(game.finish_plumbing(1, moved_job).is_err());
        let moved_job = Job {
            identity: FixtureIdentity {
                sprite,
                durable: Some(9),
            },
            ..moved_job
        };
        game.finish_plumbing(1, moved_job).unwrap();
        assert_eq!(game.plumbed_collector(placed).unwrap().water, 3.5);
        let rows = game.objects_on_site(at);
        assert!(matches!(
            rows[0].form,
            Form::MovedPipedFixture {
                connected: true,
                ..
            }
        ));
    }
}
