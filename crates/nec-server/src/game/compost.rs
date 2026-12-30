//! Authored and player-built IsoCompost, shared by chunk loads and timed actions.
use super::{topology::At, Game, Target};
use nec_game::inventory::ItemEdit;
use nec_persist::{Key, StoreWrite};
use nec_proto::{
    inventory::ContainerId,
    map_object::ObjectBody,
    services::{put_f32, put_i32, put_utf},
    timed_action::{self, Argument, TimedRequest},
    PacketType, Reader,
};
mod conversion;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Job {
    at: At,
    index: i16,
    item: i32,
    add: bool,
}

impl Job {
    pub(super) fn duration(&self) -> i64 {
        (if self.add { 150 } else { 100 }) * timed_action::DURATION_UNIT_MS
    }
}

struct Bin {
    at: At,
    index: i16,
    sprites: [&'static str; 2],
    amount: f32,
    capacity: i32,
}

impl Bin {
    fn clock_key(at: At) -> Key {
        Key::Meta(format!("compost-clock:{}:{}:{}", at.0, at.1, at.2))
    }

    fn key(at: At) -> Key {
        Key::Meta(format!("compost:{}:{}:{}", at.0, at.1, at.2))
    }

    fn write(&self) -> StoreWrite {
        StoreWrite::put(Self::key(self.at), self.amount.to_be_bytes().to_vec())
    }

    fn sprite(&self) -> &'static str {
        self.sprites[usize::from(self.amount >= 10.0)]
    }

    fn sync(&self, sprite: &str) -> Vec<u8> {
        let mut bytes = Vec::new();
        for n in [self.at.0, self.at.1, self.at.2] {
            put_i32(&mut bytes, n);
        }
        put_utf(&mut bytes, sprite);
        put_f32(&mut bytes, self.amount);
        bytes
    }
}

impl Game {
    pub(super) fn stage_new_composter(
        &self,
        at: At,
        index: usize,
        sprite: i32,
        writes: &mut Vec<StoreWrite>,
    ) -> Result<i32, &'static str> {
        let mut bin = self
            .compost_bin(at, index as i16, sprite)
            .ok_or("invalid bin sprite")?;
        // BuildRecipeCode.composter.OnCreate starts empty, unlike MOCompost.
        bin.amount = 0.;
        writes.push(bin.write());
        writes.push(StoreWrite::delete(Bin::clock_key(at)));
        Ok(bin.capacity)
    }

    pub(super) fn clear_composter(at: At, writes: &mut Vec<StoreWrite>) {
        writes.push(StoreWrite::delete(Bin::key(at)));
        writes.push(StoreWrite::delete(Bin::clock_key(at)));
    }

    pub(super) fn send_built_composter(&mut self, at: At, index: usize, sprite: i32) {
        if let Some(bin) = self.compost_bin(at, index as i16, sprite) {
            self.announce_m8_square(at, PacketType::SyncCompost, bin.sync(bin.sprite()));
        }
    }

    fn compost_bin(&self, at: At, index: i16, sprite: i32) -> Option<Bin> {
        let tiles = self.map.as_ref()?.tiles();
        let container = tiles.containers_of(sprite)?;
        if container.primary.as_deref() != Some("composter") {
            return None;
        }
        let sprites = [
            ["camping_01_19", "camping_01_20"],
            ["carpentry_02_116", "carpentry_02_117"],
        ]
        .into_iter()
        .find(|pair| {
            pair.iter()
                .any(|name| tiles.sprite_id(name) == Some(sprite))
        })?;
        let amount = if let Some(value) = self.inventory.store().get(&Bin::key(at)) {
            f32::from_be_bytes(value.try_into().ok()?)
        } else {
            // MOCompost rolls once per bin. Keep the existing world seed mapping.
            let seed = self.inventory.world_seed()
                ^ ((at.0 as u64) << 32)
                ^ ((at.1 as u64) << 8)
                ^ at.2 as u64
                ^ sprite as u64;
            let mut rng = nec_game::loot::Rng::new(seed);
            if tiles.sprite_id(sprites[1]) == Some(sprite) {
                10.0 + rng.below(90) as f32
            } else {
                rng.below(10) as f32
            }
        };
        Some(Bin {
            at,
            index,
            sprites,
            amount,
            capacity: container.primary_capacity.unwrap_or(30),
        })
    }

    pub(super) fn compost_chunk(
        &self,
        at: At,
        index: i16,
        sprite: i32,
    ) -> Option<(i32, ObjectBody)> {
        use nec_proto::item::ItemContainerData;
        let bin = self.compost_bin(at, index, sprite)?;
        // IsoCompost is already explored on the client. Include the saved
        // contents in its first baseline instead of waiting for a request.
        let saved = self.inventory.store().get(&Key::ObjectContainer {
            x: at.0,
            y: at.1,
            z: at.2,
            object: index,
            container: 0,
        });
        let container = match saved {
            Some(data) => ItemContainerData::decode(&data).ok()?,
            None => ItemContainerData::new("composter", bin.capacity),
        };
        self.compost_baseline(bin, container)
    }

    pub(super) fn built_compost_baseline(
        &self,
        at: At,
        index: i16,
        sprite: i32,
        container: nec_proto::item::ItemContainerData,
    ) -> Option<(i32, ObjectBody)> {
        self.compost_baseline(self.compost_bin(at, index, sprite)?, container)
    }

    fn compost_baseline(
        &self,
        bin: Bin,
        container: nec_proto::item::ItemContainerData,
    ) -> Option<(i32, ObjectBody)> {
        let last = self
            .inventory
            .store()
            .get(&Bin::clock_key(bin.at))
            .and_then(|b| b.try_into().ok())
            .map(f32::from_be_bytes)
            .unwrap_or(-1.);
        Some((
            self.map.as_ref()?.tiles().sprite_id(bin.sprite())?,
            nec_proto::map_object::compost_body(container, bin.amount, last),
        ))
    }

    fn nearby_bin(&self, actor: i16, at: At) -> Option<Bin> {
        if self.dead.contains(&actor)
            || !self.near_site(actor, at, 2.0)
            || !self.house_interaction_allowed(actor, at.0, at.1)
        {
            return None;
        }
        self.bin_at(at)
    }

    fn bin_at(&self, at: At) -> Option<Bin> {
        let site = self.site(at)?;
        site.sprites
            .iter()
            .enumerate()
            .find_map(|(i, &sprite)| self.compost_bin(at, i as i16, sprite))
            .or_else(|| {
                self.object_rows(at)
                    .iter()
                    .enumerate()
                    .find_map(|(local, row)| {
                        if !row.is_composter() {
                            return None;
                        }
                        self.compost_bin(at, site.dynamic_index(local) as i16, row.sprite)
                    })
            })
    }

    pub(super) fn set_editor_compost(
        &mut self, at: At, index: i16, sprite: &str, amount: f64,
    ) -> Option<()> {
        let mut bin = self.bin_at(at)?;
        if index != bin.index || sprite != bin.sprite() || !(0.0..=100.0).contains(&amount) {
            return None;
        }
        bin.amount = amount as f32;
        self.inventory.store_mut().commit(&[bin.write()]).ok()?;
        self.announce_m8_square(at, PacketType::SyncCompost, bin.sync(sprite));
        if sprite != bin.sprite() {
            self.send_compost_sprite(&bin);
        }
        Some(())
    }

    pub(crate) fn on_sync_compost(&mut self, actor: i16, payload: &[u8]) {
        // Native gameplay transfers are committed server-side by finish_compost.
        // An unsolicited 207 must not bypass the menu's edit permission.
        if self.has_capability(actor, "UseDebugContextMenu")
            && !self.pending_player_deaths.contains_key(&actor)
        {
            self.apply_compost_sync(actor, payload);
        }
    }

    fn apply_compost_sync(&mut self, actor: i16, payload: &[u8]) {
        let mut r = Reader::new(payload);
        let (Ok(x), Ok(y), Ok(z), Ok(sprite), Ok(value), Ok(())) =
            (r.i32(), r.i32(), r.i32(), r.utf(), r.f32(), r.finish())
        else {
            return;
        };
        let at = (x, y, z);
        let Some(mut bin) = self.nearby_bin(actor, at) else {
            return;
        };
        if !value.is_finite() || !bin.sprites.contains(&sprite.as_str()) {
            return;
        }
        bin.amount = value.clamp(0.0, 100.0);
        if self.inventory.store_mut().commit(&[bin.write()]).is_err() {
            return;
        }
        let msg = bin.sync(&sprite);
        for id in self.m8_recipients(at, 88.0) {
            if self.connection_owner(id) != self.connection_owner(actor) {
                self.push(Target::Player(id), PacketType::SyncCompost, msg.clone());
            }
        }
    }

    pub(super) fn prepare_compost(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args =
            timed_action::arguments(&request.arguments).map_err(|_| "invalid compost arguments")?;
        let Some(Argument::Object(obj)) = Argument::named(&args, "compost") else {
            return Err("missing compost bin");
        };
        let Some(Argument::Item(c, id)) = Argument::named(&args, "item") else {
            return Err("missing bag");
        };
        let mut container = c.clone();
        self.resolve_container_player(actor, &mut container);
        if container != (ContainerId::PlayerInventory { player: actor }) {
            return Err("bag must be carried");
        }
        let job = Job {
            at: (obj.x, obj.y, i32::from(obj.z)),
            index: obj.index,
            item: *id,
            add: request.kind == "ISAddCompost",
        };
        self.compost_transfer(actor, &job)?;
        Ok(job)
    }

    fn compost_transfer(
        &mut self,
        actor: i16,
        job: &Job,
    ) -> Result<(Bin, nec_proto::item::ItemRecord, i32, bool), &'static str> {
        let mut bin = self
            .nearby_bin(actor, job.at)
            .filter(|b| b.index == job.index)
            .ok_or("composter unavailable")?;
        let item = self
            .own_inventory_item(
                actor,
                &ContainerId::PlayerInventory { player: actor },
                job.item,
            )
            .ok_or("bag missing")?;
        let catalog = self.inventory.catalog();
        let reg = catalog
            .lookup("Base.CompostBag")
            .ok_or("missing compost bag definition")?;
        let delta = catalog
            .info(reg)
            .and_then(|i| i.script.use_delta)
            .filter(|d| *d > 0.0 && *d <= 1.0)
            .ok_or("invalid compost use delta")?;
        let empty = catalog.lookup("Base.EmptySandbag") == Some(item.registry_id());
        if item.registry_id() != reg && (!empty || job.add) {
            return Err("wrong bag");
        }
        let old = if empty {
            0
        } else {
            item.base_fields().and_then(|f| f.uses).unwrap_or(1)
        };
        let (amount, uses) =
            transfer(bin.amount, old, delta, job.add).ok_or("no whole compost use available")?;
        bin.amount = amount;
        Ok((bin, item, uses, empty))
    }

    pub(super) fn finish_compost(&mut self, actor: i16, job: Job) -> Result<(), &'static str> {
        let before = self.nearby_bin(actor, job.at).ok_or("no bin")?.sprite();
        let (bin, item, uses, empty) = self.compost_transfer(actor, &job)?;
        let container = ContainerId::PlayerInventory { player: actor };
        let mut writes = vec![bin.write()];
        let mut hands = self.hands.get(&actor).copied().unwrap_or((-1, -1));
        let old_hands = hands;
        let mut edits = Vec::new();
        let replace = empty || uses == 0;
        let mut result = if replace {
            let name = if empty {
                "Base.CompostBag"
            } else {
                "Base.EmptySandbag"
            };
            let reg = self
                .inventory
                .catalog()
                .lookup(name)
                .ok_or("missing replacement")?;
            let id = self.inventory.allocate_container_id();
            let bag = self
                .inventory
                .build_item(reg, id)
                .ok_or("cannot create bag")?;
            // ISGetCompost removes the empty bag then adds and equips a
            // fresh one. Use() replaces a depleted bag in the same hand.
            if empty {
                edits.push(ItemEdit {
                    container: container.clone(),
                    remove: Some(job.item),
                    insert: None,
                });
            }
            if empty || hands.0 == job.item {
                hands.0 = id;
            }
            if hands.1 == job.item {
                hands.1 = if empty { -1 } else { id };
            }
            bag
        } else {
            item
        };
        if uses > 0 {
            result = self
                .inventory
                .catalog()
                .with_item_uses(&result, uses)
                .ok_or("cannot set bag uses")?;
        }
        let fields = if !replace && !job.add {
            let info = self
                .inventory
                .catalog()
                .info(result.registry_id())
                .ok_or("missing bag")?;
            result.base_field_sync(
                actor,
                &container,
                info.script.condition_max,
                info.script.weight,
            )
        } else {
            None
        };
        edits.push(ItemEdit {
            container,
            remove: (!empty).then_some(job.item),
            insert: Some(result),
        });
        if hands != old_hands {
            let body = self.bodies.get(&actor).ok_or("missing profile")?;
            writes.push(
                self.profile_write_with_hands(actor, body, hands)
                    .ok_or("cannot save bag hands")?,
            );
        }
        self.inventory
            .apply_item_edits(&edits, writes)
            .map_err(|_| "cannot save compost")?;
        if let Some(fields) = fields {
            self.push(Target::Player(actor), PacketType::SyncItemFields, fields);
        } else {
            self.send_medical_edits(actor, edits);
        }
        if hands != old_hands {
            self.hands.insert(actor, hands);
            self.send_equip(actor, Target::Near);
        }
        self.announce_m8_square(job.at, PacketType::SyncCompost, bin.sync(before));
        if before != bin.sprite() && !job.add {
            self.send_compost_sprite(&bin);
        }
        Ok(())
    }

    fn send_compost_sprite(&mut self, bin: &Bin) {
        if let Some(sprite) = self
            .map
            .as_ref()
            .and_then(|m| m.tiles().sprite_id(bin.sprite()))
        {
            let mut packet = Vec::new();
            put_i32(&mut packet, sprite);
            put_utf(&mut packet, "");
            for v in [bin.at.0, bin.at.1, bin.at.2, i32::from(bin.index)] {
                put_i32(&mut packet, v);
            }
            packet.push(0);
            self.announce_m8_square(bin.at, PacketType::UpdateItemSprite, packet);
        }
    }
}

fn transfer(amount: f32, uses: i32, delta: f32, add: bool) -> Option<(f32, i32)> {
    let capacity = (1.0 / delta).round() as i32;
    if !(0..=capacity).contains(&uses) || !(0.0..=100.0).contains(&amount) {
        return None;
    }
    let unit = 10.0 * delta;
    let (space, available) = if add {
        (100.0 - amount, uses)
    } else {
        (amount, capacity - uses)
    };
    let n = available.min((space / unit).floor() as i32);
    if n <= 0 {
        return None;
    }
    let change = if add { -n } else { n };
    Some((amount - change as f32 * unit, uses + change))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compost_moves_whole_uses_only() {
        assert_eq!(transfer(6.25, 0, 0.25, false), Some((1.25, 2)));
        assert_eq!(transfer(17.5, 2, 0.25, false), Some((12.5, 4)));
        assert_eq!(transfer(12.5, 0, 0.25, false), Some((2.5, 4)));
        assert_eq!(transfer(2.5, 4, 0.25, true), Some((12.5, 0)));
        assert_eq!(transfer(96.0, 4, 0.25, true), Some((98.5, 3)));
        assert_eq!(transfer(98.5, 3, 0.25, true), None);
        assert_eq!(transfer(2.49, 0, 0.25, false), None);
        assert_eq!(transfer(100.0, 4, 0.25, false), None);
    }

    #[test]
    fn compost_commit_rechecks_the_bin_and_keeps_bag_and_world_atomic() {
        let assets = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 4242));
        game.set_world(data.world.clone());
        game.prepare_character(1, "tester", 0, &[], &[], &[])
            .unwrap();
        let at = (10758, 9407, 0);
        let pos = (10757.0, 9407.0, 0.0);
        game.positions.insert(1, pos);
        let mut bin = game.nearby_bin(1, at).unwrap();
        assert_eq!(bin.index, 1);
        bin.amount = 12.5;
        let msg = bin.sync("carpentry_02_116");
        let baseline = game.nearby_bin(1, at).unwrap().amount;
        assert!(game.set_editor_compost(at, 2, "carpentry_02_116", 80.).is_none());
        assert!(game.set_editor_compost(at, 1, "carpentry_02_117", 80.).is_none());
        assert!(game.set_editor_compost(at, 1, "carpentry_02_116", f64::NAN).is_none());
        fail();
        assert!(game.set_editor_compost(at, 1, "carpentry_02_116", 80.).is_none());
        assert_eq!(game.nearby_bin(1, at).unwrap().amount, baseline);
        game.on_sync_compost(1, &msg);
        assert_ne!(game.nearby_bin(1, at).unwrap().amount, 12.5);
        game.apply_compost_sync(1, &msg);
        assert_eq!(game.nearby_bin(1, at).unwrap().amount, 12.5);
        bin.amount = f32::NAN;
        game.apply_compost_sync(1, &bin.sync("carpentry_02_116"));
        bin.amount = 0.0;
        game.apply_compost_sync(1, &bin.sync("camping_01_19"));
        let mut trailing = bin.sync("carpentry_02_116");
        trailing.push(0);
        game.apply_compost_sync(1, &trailing);
        assert_eq!(game.nearby_bin(1, at).unwrap().amount, 12.5);
        let bag = ContainerId::PlayerInventory { player: 1 };
        let reg = game
            .inventory
            .catalog()
            .lookup("Base.EmptySandbag")
            .unwrap();
        let id = game.inventory.allocate_container_id();
        let item = game.inventory.build_item(reg, id).unwrap();
        game.inventory.insert_item(&bag, item).unwrap();
        game.hands.insert(1, (id, -1));
        game.save_profile(1);
        let job = Job {
            at,
            index: 1,
            item: id,
            add: false,
        };
        game.outbox.clear();
        game.positions.insert(1, (10700., 9407., 0.));
        assert!(game.finish_compost(1, job.clone()).is_err());
        game.positions.insert(1, pos);
        fail();
        assert!(game.finish_compost(1, job.clone()).is_err());
        assert_eq!(game.nearby_bin(1, at).unwrap().amount, 12.5);
        assert_eq!(game.hands[&1], (id, -1));
        assert!(game.outbox.is_empty());
        game.finish_compost(1, job.clone()).unwrap();
        assert!(game.finish_compost(1, job).is_err());
        assert_eq!(game.nearby_bin(1, at).unwrap().amount, 2.5);
        let held = game.hands[&1].0;
        assert_ne!(held, id);
        assert_eq!(
            game.own_inventory_item(1, &bag, held)
                .unwrap()
                .base_fields()
                .unwrap()
                .uses,
            Some(4)
        );
        let sprite = game
            .map
            .as_ref()
            .unwrap()
            .tiles()
            .sprite_id("carpentry_02_116")
            .unwrap();
        assert_eq!(game.compost_chunk(at, 1, sprite).unwrap().0, sprite);
        assert!(game
            .outbox
            .iter()
            .any(|e| e.kind == PacketType::SyncCompost));
        assert!(game
            .outbox
            .iter()
            .any(|e| e.kind == PacketType::UpdateItemSprite));
        bin.amount = 96.0;
        game.apply_compost_sync(1, &bin.sync("carpentry_02_116"));
        let pour = Job {
            at,
            index: 1,
            item: held,
            add: true,
        };
        game.finish_compost(1, pour.clone()).unwrap();
        assert_eq!(game.nearby_bin(1, at).unwrap().amount, 98.5);
        assert_eq!(game.hands[&1].0, held);
        assert_eq!(
            game.own_inventory_item(1, &bag, held)
                .unwrap()
                .base_fields()
                .unwrap()
                .uses,
            Some(3)
        );
        assert!(game.finish_compost(1, pour.clone()).is_err());
        bin.amount = 0.0;
        game.apply_compost_sync(1, &bin.sync("carpentry_02_117"));
        game.finish_compost(1, pour).unwrap();
        let replacement = game.hands[&1].0;
        assert_ne!(replacement, held);
        assert_eq!(
            game.own_inventory_item(1, &bag, replacement)
                .unwrap()
                .registry_id(),
            reg
        );
        assert_eq!(game.nearby_bin(1, at).unwrap().amount, 7.5);
    }

    #[test]
    fn compost_amount_and_sprite_reopen_from_the_saved_world() {
        let assets = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let path = std::env::temp_dir().join(format!("necrod-compost-{}.db", std::process::id()));
        let open = || {
            let store = nec_persist::SqliteStore::open(&path).unwrap();
            let mut game = Game::new(data.inventory(Box::new(store), 4242));
            game.set_world(data.world.clone());
            game.positions.insert(1, (10757.0, 9407.0, 0.0));
            game
        };
        let at = (10758, 9407, 0);
        let mut game = open();
        let mut bin = game.nearby_bin(1, at).unwrap();
        bin.amount = 17.5;
        game.set_editor_compost(at, bin.index, "carpentry_02_116", bin.amount.into()).unwrap();
        drop(game);
        let game = open();
        let tiles = game.map.as_ref().unwrap().tiles();
        let (sprite, body) = game
            .compost_chunk(at, 1, tiles.sprite_id("carpentry_02_116").unwrap())
            .unwrap();
        assert_eq!(Some(sprite), tiles.sprite_id("carpentry_02_117"));
        let ObjectBody::Custom {
            class: 23, body, ..
        } = body
        else {
            panic!("not a compost bin")
        };
        let end = body.len() - 16;
        assert_eq!(&body[end..end + 4], &17.5f32.to_be_bytes());
        drop(game);
        std::fs::remove_file(path).unwrap();
    }
}
