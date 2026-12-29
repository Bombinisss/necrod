use super::{At, CollectorState, Form, Game, Object};
use crate::game::Reject;
use nec_game::{
    build_content::Collector,
    inventory::{item_fluid, ItemEdit},
};
use nec_persist::{Key, StoreWrite};
use nec_proto::{
    fluid::FluidContainer,
    inventory::ContainerId,
    map_object::ObjectBody,
    timed_action::{arguments, Argument, ObjectRef, TimedRequest},
};

const BOTTLE: &str = "Base.WaterDispenserBottle";
const FULL: [i32; 4] = [48, 49, 56, 57];
const EMPTY: [i32; 4] = [58, 59, 60, 61];
const CAPACITY: f32 = 15.0;

#[derive(Clone, Debug, PartialEq)]
pub(in crate::game) struct DispenserSwap {
    at: At,
    index: i16,
    identity: Fixture,
    bottle: Option<i32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Fixture {
    Authored { index: usize, sprite: i32 },
    Placed(i32),
}

impl Game {
    fn dispenser_sprites(&self, sprite: i32) -> Option<(bool, i32)> {
        let tiles = self.map.as_ref()?.tiles();
        for (full, empty) in FULL.into_iter().zip(EMPTY) {
            let full = tiles.sprite_id(&format!("location_business_office_generic_01_{full}"))?;
            let empty = tiles.sprite_id(&format!("location_business_office_generic_01_{empty}"))?;
            if sprite == full {
                return Some((true, empty));
            }
            if sprite == empty {
                return Some((false, full));
            }
        }
        None
    }

    fn original_dispenser(&self, at: At, index: usize, sprite: i32, bottled: bool) -> Object {
        let fluid = bottled.then(|| {
            if let Some(fluid) = self
                .inventory
                .store()
                .get(&dispenser_key(at, index))
                .as_deref()
                .and_then(FluidContainer::from_encoded)
            {
                return fluid;
            }
            let seed = (at.0 as u64).rotate_left(17)
                ^ (at.1 as u64).rotate_left(33)
                ^ (at.2 as u64).rotate_left(49)
                ^ index as u64;
            let amount = nec_game::loot::Rng::new(seed).below(15_001) as f32 / 1000.0;
            FluidContainer::filled(CAPACITY, "Dispenser", "Water", amount)
                .unwrap()
                .with_input_locked(true)
        });
        Self::dispenser_object(-(index as i32) - 1, sprite, fluid.as_ref())
    }

    fn dispenser_object(id: i32, sprite: i32, fluid: Option<&FluidContainer>) -> Object {
        let (name, form) = match fluid {
            Some(fluid) => {
                let mut state = CollectorState::new(Collector {
                    capacity: CAPACITY,
                    rain_factor: 0.0,
                });
                state.set_fluid(fluid);
                ("WaterDispenser", Form::RainCollector(state))
            }
            None => ("WaterDispenserNoBottle", Form::EmptyDispenser),
        };
        Object {
            id,
            sprite,
            name: name.into(),
            health: 100,
            max_health: 100,
            form,
        }
    }

    pub(super) fn authored_dispenser_body(
        &self,
        at: At,
        index: usize,
        sprite: i32,
    ) -> Option<ObjectBody> {
        let (bottled, _) = self.dispenser_sprites(sprite)?;
        Some(
            self.original_dispenser(at, index, sprite, bottled)
                .body(None),
        )
    }

    pub(in crate::game) fn authored_dispenser_at(
        &self,
        at: At,
        live: usize,
    ) -> Option<(i32, CollectorState)> {
        let site = self.site(at)?;
        let sprite = *site.sprites.get(live)?;
        let (bottled, _) = self.dispenser_sprites(sprite)?;
        let object = self.original_dispenser(at, site.legacy_object_index(live), sprite, bottled);
        let Form::RainCollector(state) = object.form else {
            return None;
        };
        Some((object.id, state))
    }

    pub(in crate::game) fn authored_dispenser_index(&self, at: At, id: i32) -> Option<usize> {
        let stable = usize::try_from(id.checked_neg()?.checked_sub(1)?).ok()?;
        let live = self.site(at)?.live_object_index(stable)?;
        self.authored_dispenser_at(at, live)
            .filter(|(found, _)| *found == id)?;
        Some(live)
    }

    fn dispenser_target(
        &self,
        actor: i16,
        at: At,
        index: i16,
    ) -> Result<(Fixture, Object, i32), &'static str> {
        let &(x, y, z) = self
            .positions
            .get(&actor)
            .ok_or("unknown dispenser actor")?;
        if self.dead.contains(&actor)
            || self.pending_player_deaths.contains_key(&actor)
            || (x - at.0 as f32 - 0.5).abs() > 2.0
            || (y - at.1 as f32 - 0.5).abs() > 2.0
            || z.floor() != at.2 as f32
            || !self.house_interaction_allowed(actor, at.0, at.1)
        {
            return Err("dispenser is out of reach");
        }
        if let Some((_, object)) = self.dynamic_object(at, i32::from(index)) {
            let (_, next) = self
                .dispenser_sprites(object.sprite)
                .ok_or("target is not a dispenser")?;
            return Ok((Fixture::Placed(object.id), object.clone(), next));
        }
        let site = self.site(at).ok_or("dispenser square is missing")?;
        let live = usize::try_from(index).map_err(|_| "invalid dispenser index")?;
        let &sprite = site.sprites.get(live).ok_or("dispenser is missing")?;
        let (bottled, next) = self
            .dispenser_sprites(sprite)
            .ok_or("target is not a dispenser")?;
        let index = site.legacy_object_index(live);
        Ok((
            Fixture::Authored { index, sprite },
            self.original_dispenser(at, index, sprite, bottled),
            next,
        ))
    }

    pub(in crate::game) fn prepare_dispenser_swap(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<DispenserSwap, &'static str> {
        let args = arguments(&request.arguments).map_err(|_| "invalid dispenser arguments")?;
        if !matches!(Argument::named(&args, "character"), Some(Argument::Player(id, 0)) if self.wire_player_is(actor, *id))
        {
            return Err("wrong dispenser actor");
        }
        let Some(Argument::Object(ObjectRef { x, y, z, index })) =
            Argument::named(&args, "waterdispenser")
        else {
            return Err("missing dispenser");
        };
        let bottle = match Argument::named(&args, "bottle") {
            None | Some(Argument::Null) => None,
            Some(Argument::Item(ContainerId::PlayerInventory { player }, id))
                if self.wire_player_is(actor, *player) =>
            {
                Some(*id)
            }
            _ => return Err("bottle must be in the main inventory"),
        };
        let at = (*x, *y, i32::from(*z));
        let (identity, object, _) = self.dispenser_target(actor, at, *index)?;
        if matches!(object.form, Form::EmptyDispenser) != bottle.is_some() {
            return Err("dispenser bottle state changed");
        }
        if let Some(id) = bottle {
            self.dispenser_bottle(actor, id)?;
        }
        Ok(DispenserSwap {
            at,
            index: *index,
            identity,
            bottle,
        })
    }

    fn dispenser_bottle(&mut self, actor: i16, id: i32) -> Result<FluidContainer, &'static str> {
        let registry = self
            .inventory
            .catalog()
            .lookup(BOTTLE)
            .ok_or("missing dispenser bottle definition")?;
        let script = self
            .inventory
            .catalog()
            .info(registry)
            .map(|info| info.script.clone());
        self.inventory
            .items_in(&ContainerId::PlayerInventory { player: actor })
            .map_err(|_| "inventory unavailable")?
            .iter()
            .find(|item| item.id() == id && item.registry_id() == registry)
            .and_then(|item| item_fluid(item, script.as_ref()))
            .ok_or("dispenser bottle is missing")
    }

    pub(in crate::game) fn finish_dispenser_swap(
        &mut self,
        actor: i16,
        job: DispenserSwap,
    ) -> Result<(), Reject> {
        let (identity, object, sprite) = self
            .dispenser_target(actor, job.at, job.index)
            .map_err(Reject::Unsupported)?;
        if identity != job.identity {
            return Err(Reject::Unsupported("dispenser was replaced"));
        }
        let root = ContainerId::PlayerInventory { player: actor };
        let id = self
            .next_object_id()
            .ok_or(Reject::Unsupported("object IDs exhausted"))?;
        let (replacement, edit) = if let Some(bottle) = job.bottle {
            let contents = self
                .dispenser_bottle(actor, bottle)
                .map_err(Reject::Unsupported)?;
            let installed = FluidContainer::filled(CAPACITY, "Dispenser", "Water", 0.0)
                .unwrap()
                .with_input_locked(true)
                .with_contents_from(&contents)
                .ok_or(Reject::Unsupported("bottle exceeds dispenser capacity"))?;
            (
                Self::dispenser_object(id, sprite, Some(&installed)),
                ItemEdit {
                    container: root,
                    remove: Some(bottle),
                    insert: None,
                },
            )
        } else {
            let Form::RainCollector(state) = object.form else {
                return Err(Reject::Unsupported("dispenser has no bottle"));
            };
            let registry = self
                .inventory
                .catalog()
                .lookup(BOTTLE)
                .ok_or(Reject::Unsupported("missing dispenser bottle definition"))?;
            let item_id = self.inventory.allocate_container_id();
            let item = self
                .inventory
                .build_item(registry, item_id)
                .ok_or(Reject::Unsupported("cannot create dispenser bottle"))?;
            let script = self
                .inventory
                .catalog()
                .info(registry)
                .map(|info| &info.script);
            let item = item_fluid(&item, script)
                .and_then(|bottle| bottle.with_contents_from(&state.fluid()))
                .and_then(|bottle| bottle.write_item(&item))
                .ok_or(Reject::Unsupported("cannot fill dispenser bottle"))?;
            (
                Self::dispenser_object(id, sprite, None),
                ItemEdit {
                    container: root,
                    remove: None,
                    insert: Some(item),
                },
            )
        };
        let index = job.index as usize;
        let new_index = match identity {
            Fixture::Authored { index, .. } => {
                self.commit_authored_object_removal(
                    job.at,
                    job.index,
                    index,
                    &[],
                    vec![edit.clone()],
                    Some(replacement.clone()),
                )?;
                let base = self
                    .site(job.at)
                    .ok_or(Reject::Unsupported("dispenser square is missing"))?
                    .sprites
                    .len();
                base + self.object_rows(job.at).len() - 1
            }
            Fixture::Placed(_) => {
                let (local, _) = self
                    .dynamic_object(job.at, i32::from(job.index))
                    .ok_or(Reject::Unsupported("dispenser is missing"))?;
                let mut rows = self.objects_on_site(job.at);
                rows.remove(local);
                let new_index = index - local + rows.len();
                rows.push(replacement.clone());
                self.commit_topology(job.at, rows, &[edit.clone()], vec![])
                    .map_err(Reject::Unsupported)?;
                new_index
            }
        };
        self.tell_topology_removed(job.at, index);
        self.tell_topology_added(job.at, new_index, &replacement);
        self.publish_item_edits(actor, vec![edit]);
        self.sync_carry_change(actor);
        Ok(())
    }
}

fn dispenser_key(at: At, index: usize) -> Key {
    Key::Meta(format!(
        "water-dispenser:{}:{}:{}:{index}",
        at.0, at.1, at.2
    ))
}

pub(in crate::game) fn dispenser_write(at: At, id: i32, fluid: &FluidContainer) -> StoreWrite {
    StoreWrite::put(
        dispenser_key(at, (-i64::from(id) - 1) as usize),
        fluid.encode(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_persist::MemoryStore;
    use std::path::Path;

    #[test]
    fn dispenser_swap_preserves_contents_and_invalidates_the_previous_fixture() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 82));
        game.set_world(data.world.clone());
        game.prepare_character(1, "owner", 0, &[], &[], &[])
            .unwrap();
        let at = (8070, 11612, 2);
        game.positions.insert(1, (8070.5, 11613.5, 2.0));
        // Stock attaches wall trim to object 1, leaving the dispenser at 3.
        let original_index = 3;
        let (identity, original, _) = game.dispenser_target(1, at, original_index).unwrap();
        let Fixture::Authored { index: stable, .. } = identity else {
            unreachable!()
        };
        let body = game.authored_dispenser_body(at, stable, original.sprite).unwrap();
        assert_eq!(body.class_id(), nec_proto::map_object::CLASS_OBJECT);
        assert_eq!(body.flags_obj(), 0);
        let squares = [nec_proto::chunk::TerrainSquare {
            x: 0, y: 0, z: 0, sprites: &[original.sprite],
        }];
        let blob = nec_proto::chunk::terrain_chunk_classified(&squares, &[], &|_, _| body.clone()).unwrap();
        assert_eq!(nec_proto::chunk::map_object_classes(&blob).unwrap()[0].3,
                   [(0, original.sprite, false)]);
        let Form::RainCollector(state) = original.form else {
            unreachable!()
        };
        let initial = state.fluid().amount();
        let draw = crate::game::plumbing::CollectorDraw {
            at,
            id: original.id,
            water: 0.6,
        };
        game.commit_collector_draw(draw, &[], vec![]).unwrap();
        let expected = game.collector_fluid(at, original.id).unwrap().amount();
        assert!((expected - (initial - 0.6)).abs() < 0.00001);
        let take = DispenserSwap {
            at,
            index: original_index,
            identity,
            bottle: None,
        };
        game.finish_dispenser_swap(1, take.clone()).unwrap();
        assert!(game.finish_dispenser_swap(1, take).is_err());
        let site = game.site(at).unwrap();
        assert_eq!(site.live_object_index(stable), None);
        let index = site.sprites.len() as i16;
        let empty = &game.object_rows(at)[0];
        assert!(matches!(empty.form, Form::EmptyDispenser));
        assert_eq!(empty.body(None).class_id(), 18);
        assert_ne!(empty.body(None).flags_obj(), 0);
        let identity = Fixture::Placed(empty.id);
        let root = ContainerId::PlayerInventory { player: 1 };
        let registry = game.inventory.catalog().lookup(BOTTLE).unwrap();
        let bottle = game
            .inventory
            .items_in(&root)
            .unwrap()
            .into_iter()
            .find(|item| item.registry_id() == registry)
            .unwrap();
        assert_eq!(
            FluidContainer::from_item(&bottle).unwrap().amount(),
            expected
        );
        game.finish_dispenser_swap(
            1,
            DispenserSwap {
                at,
                index,
                identity,
                bottle: Some(bottle.id()),
            },
        )
        .unwrap();
        let Form::RainCollector(state) = &game.object_rows(at)[0].form else {
            unreachable!()
        };
        assert_eq!(state.fluid().amount(), expected);
        assert!(game
            .inventory
            .items_in(&root)
            .unwrap()
            .iter()
            .all(|item| item.id() != bottle.id()));
    }
}
