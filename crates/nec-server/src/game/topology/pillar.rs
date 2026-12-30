//! Player-built flashlight pillars (IsoThumpable, not IsoLightSwitch).
use super::*;
use nec_game::dictionary::PILLAR_SPRITE;
use nec_proto::classes::{LuaTable, LuaValue};

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(in crate::game) struct Pillar {
    pub fuel: i16,
    pub radius: i32,
    pub offset: (i32, i32),
    pub charge: f32,
    pub delta: f32,
    pub installed: bool,
    pub active: bool,
    pub last_minute: Option<i32>,
}

impl Game {
    pub(super) fn build_pillar(
        &mut self,
        job: &BuildJob,
        recipe: &BuildRecipe,
        edits: &[ItemEdit],
    ) -> Result<Pillar, &'static str> {
        let config = recipe.light.as_ref().ok_or("missing light configuration")?;
        let tiles = self.map.as_ref().ok_or("no map")?.tiles();
        let offset = config
            .offsets
            .iter()
            .find_map(|(name, &offset)| {
                (tiles.sprite_id(name) == Some(job.sprite)).then_some(offset)
            })
            .ok_or("missing pillar face")?;
        let fuel = self
            .inventory
            .catalog()
            .lookup(&config.fuel)
            .ok_or("missing light fuel")?;
        let mut torch = None;
        for edit in edits {
            let Some(id) = edit.remove else { continue };
            let Some(item) = self.own_inventory_item(job.actor, &edit.container, id) else {
                continue;
            };
            let Some(info) = self.inventory.catalog().info(item.registry_id()) else {
                continue;
            };
            if info
                .script
                .tags
                .iter()
                .any(|tag| tag == "base:flashlightpillar")
            {
                // CraftRecipe consumes one use before createLightSource reads the torch.
                let uses = item.base_fields().and_then(|b| b.uses).unwrap_or(1);
                torch = Some((item.registry_id(), (uses - 1).max(0)));
                break;
            }
        }
        let (id, uses) = match torch {
            Some(pair) => pair,
            None if self.player_build_cheat(job.actor) => {
                let id = self
                    .inventory
                    .catalog()
                    .lookup("Base.Torch")
                    .ok_or("missing debug torch")?;
                let info = self
                    .inventory
                    .catalog()
                    .info(id)
                    .ok_or("unknown debug torch")?;
                (id, nec_game::item_build::full_uses(info.script.use_delta))
            }
            None => return Err("missing pillar flashlight"),
        };
        let info = self
            .inventory
            .catalog()
            .info(id)
            .ok_or("unknown flashlight")?;
        let delta = info
            .script
            .use_delta
            .ok_or("missing flashlight use delta")?;
        Ok(Pillar {
            fuel,
            radius: config.radius,
            offset,
            charge: uses as f32 * delta,
            delta,
            installed: info.full_type != "Base.HandTorch" || uses > 0,
            active: false,
            last_minute: None,
        })
    }
}

impl Pillar {
    pub(super) fn body(self, row: &Object) -> ObjectBody {
        let mut body = vec![8];
        put_utf(&mut body, &row.name);
        put_i16(&mut body, 4096);
        put_master_sprite_config(&mut body, PILLAR_SPRITE.1, 5);
        let mut ui = vec![1];
        put_utf(&mut ui, "default");
        ui.push(1);
        put_utf(&mut ui, "ES_LampPillar");
        ui.push(0);
        put_entity_component(&mut body, 11, &ui);
        put_entity_component(&mut body, 23, &[]); // ContextMenuConfig
        put_entity_component(&mut body, 20, &[]); // CraftRecipe
        let mut script = vec![0, 1];
        put_utf(&mut script, PILLAR_SPRITE.0);
        put_entity_component(&mut body, 9, &script);
        let mut flags = 8_u64 | 16 | 32 | 131072 | 8388608 | 16777216;
        flags |= (1 << 27) | (1 << 30) | (1 << 32);
        if self.offset.0 != 0 {
            flags |= 1 << 28;
        }
        if self.offset.1 != 0 {
            flags |= 1 << 29;
        }
        if self.delta != 0.0 {
            flags |= 1 << 31;
        }
        if self.installed {
            flags |= 1 << 40;
        }
        if self.active {
            flags |= 1 << 41;
        }
        body.extend(flags.to_be_bytes());
        put_i32(&mut body, row.max_health);
        put_i32(&mut body, row.health);
        put_i32(&mut body, row.sprite);
        put_i32(&mut body, self.radius);
        for value in [self.offset.0, self.offset.1] {
            if value != 0 {
                put_i32(&mut body, value);
            }
        }
        put_i16(&mut body, self.fuel);
        if self.delta != 0.0 {
            body.extend(self.delta.to_be_bytes());
        }
        body.extend(self.charge.to_be_bytes());
        ObjectBody::Custom {
            class: 18,
            special: true,
            header: 0x64,
            body,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Action {
    Toggle,
    Remove,
    Insert(i32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::game) struct Job {
    at: At,
    index: i16,
    id: i32,
    action: Action,
}

impl Job {
    pub(in crate::game) fn duration(self) -> i64 {
        match self.action {
            Action::Toggle => 100,
            _ => 1000,
        }
    }
}

impl Pillar {
    fn signal(self, at: At, index: i16) -> Vec<u8> {
        let mut out = vec![0];
        for v in [at.0, at.1, at.2] {
            out.extend((v as f32).to_be_bytes());
        }
        put_i32(&mut out, i32::from(index));
        out.extend([37, self.active as u8, self.installed as u8]);
        out.extend(self.charge.to_be_bytes());
        out.extend(self.delta.to_be_bytes());
        out
    }

    fn advance(&mut self, minute: i32) -> bool {
        if !self.active {
            return false;
        }
        let Some(last) = self.last_minute else {
            self.last_minute = Some(minute);
            return true;
        };
        let elapsed = last.abs_diff(minute);
        if elapsed <= 10 {
            return false;
        }
        self.last_minute = Some(minute);
        if last > 1 {
            self.charge = (self.charge - self.delta * (elapsed as f32 / 10.0)).max(0.0);
        }
        if self.charge == 0.0 {
            self.active = false;
            self.last_minute = None;
        }
        true
    }
}

impl Game {
    pub(in crate::game) fn prepare_pillar(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args =
            timed_action::arguments(&request.arguments).map_err(|_| "invalid light arguments")?;
        if !matches!(Argument::named(&args, "character"), Some(Argument::Player(id, 0)) if self.wire_player_is(actor, *id))
        {
            return Err("wrong light actor");
        }
        let Some(Argument::Object(obj)) = Argument::named(&args, "lightSource") else {
            return Err("no light source");
        };
        let action = match request.kind.as_str() {
            "ISToggleLightSourceAction" => Action::Toggle,
            "ISRemoveLightSourceFuelAction" => Action::Remove,
            "ISInsertLightSourceFuelAction" => {
                let Some(Argument::Item(ContainerId::PlayerInventory { player }, id)) =
                    Argument::named(&args, "fuel")
                else {
                    return Err("missing light battery");
                };
                if !self.wire_player_is(actor, *player) {
                    return Err("not your battery");
                }
                Action::Insert(*id)
            }
            _ => return Err("unknown light action"),
        };
        let at = (obj.x, obj.y, i32::from(obj.z));
        let (_, row) = self
            .dynamic_object(at, i32::from(obj.index))
            .ok_or("missing pillar")?;
        let job = Job {
            at,
            index: obj.index,
            id: row.id,
            action,
        };
        self.check_pillar(actor, job)?;
        Ok(job)
    }

    fn check_pillar(
        &mut self,
        actor: i16,
        job: Job,
    ) -> Result<(usize, Pillar, Option<(f32, f32)>), &'static str> {
        if self.dead.contains(&actor)
            || !self.near_site(actor, job.at, 2.75)
            || !self.house_interaction_allowed(actor, job.at.0, job.at.1)
        {
            return Err("inaccessible light");
        }
        let (local, row) = self
            .dynamic_object(job.at, i32::from(job.index))
            .filter(|(_, row)| row.id == job.id)
            .ok_or("light moved")?;
        let Form::Pillar(light) = row.form else {
            return Err("not a pillar");
        };
        let incoming = match job.action {
            Action::Insert(id) => {
                let item = self
                    .own_inventory_item(actor, &ContainerId::PlayerInventory { player: actor }, id)
                    .filter(|item| item.registry_id() == light.fuel)
                    .ok_or("incorrect battery")?;
                let uses = item.base_fields().and_then(|b| b.uses).unwrap_or(1);
                let delta = self
                    .inventory
                    .catalog()
                    .info(light.fuel)
                    .and_then(|i| i.script.use_delta)
                    .ok_or("missing battery rate")?;
                if uses <= 0 {
                    return Err("empty battery");
                }
                Some(((uses as f32 * delta).min(1.0), delta))
            }
            Action::Remove if !light.installed => return Err("no battery"),
            Action::Toggle if !light.active && (!light.installed || light.charge <= 0.0) => {
                return Err("unpowered light")
            }
            _ => None,
        };
        Ok((local, light, incoming))
    }

    pub(in crate::game) fn finish_pillar(&mut self, actor: i16, job: Job) -> Result<(), Reject> {
        let (local, mut light, incoming) =
            self.check_pillar(actor, job).map_err(Reject::Unsupported)?;
        let container = ContainerId::PlayerInventory { player: actor };
        let mut edits = Vec::new();
        if matches!(job.action, Action::Toggle) {
            light.active = !light.active;
        } else {
            if let Action::Insert(id) = job.action {
                edits.push(ItemEdit {
                    container: container.clone(),
                    remove: Some(id),
                    insert: None,
                });
            }
            if light.installed {
                let rate = self
                    .inventory
                    .catalog()
                    .info(light.fuel)
                    .and_then(|i| i.script.use_delta);
                let max = nec_game::item_build::full_uses(rate);
                let uses = (max as f32 * light.charge) as i32;
                let id = self.inventory.allocate_container_id();
                let item = self
                    .inventory
                    .build_item(light.fuel, id)
                    .and_then(|item| item.with_uses(uses))
                    .ok_or(Reject::Unsupported("cannot create battery"))?;
                edits.push(ItemEdit {
                    container,
                    remove: None,
                    insert: Some(item),
                });
            }
            (light.charge, light.delta) = incoming.unwrap_or((0.0, -1.0));
            light.installed = incoming.is_some();
            light.active = light.installed;
        }
        light.last_minute = light.active.then_some((self.world_age * 60.0) as i32);
        let mut rows = self.objects_on_site(job.at);
        rows[local].form = Form::Pillar(light);
        self.commit_topologies(vec![(job.at, rows)], &edits, vec![])
            .map_err(Reject::Unsupported)?;
        self.publish_item_edits(actor, edits);
        self.announce_m8_square(
            job.at,
            PacketType::ObjectChange,
            light.signal(job.at, job.index),
        );
        Ok(())
    }

    pub(in crate::game) fn tick_pillars(&mut self) {
        let minute = (self.world_age * 60.0) as i32;
        if self.topology.pillar_minute == Some(minute) {
            return;
        }
        self.topology.pillar_minute = Some(minute);
        let sites: Vec<_> = self.topology.pillar_sites.iter().copied().collect();
        for at in sites {
            let mut rows = self.objects_on_site(at);
            let mut changed = false;
            for row in &mut rows {
                if let Form::Pillar(light) = &mut row.form {
                    changed |= light.advance(minute);
                }
            }
            if changed {
                if let Err(e) = self.commit_topologies(vec![(at, rows)], &[], vec![]) {
                    eprintln!("pillar {at:?}: {e}");
                }
            }
        }
    }
}

impl Game {
    pub(super) fn pillar_offset(&self, sprite: i32) -> Option<(i32, i32)> {
        let config = self
            .topology
            .recipes
            .get("WoodLampPillar")?
            .light
            .as_ref()?;
        let tiles = self.map.as_ref()?.tiles();
        // IsoThumpable.afterRotated uses five tiles for all four facings.
        config.offsets.iter().find_map(|(name, &(x, y))| {
            (tiles.sprite_id(name) == Some(sprite)).then_some((5 * x.signum(), 5 * y.signum()))
        })
    }

    pub(super) fn unpack_pillar(
        &self,
        item: &ItemRecord,
        sprite: i32,
    ) -> Option<(Pillar, i32, i32)> {
        let offset = self.pillar_offset(sprite)?;
        let config = self
            .topology
            .recipes
            .get("WoodLampPillar")?
            .light
            .as_ref()?;
        let data = item.mod_data()?;
        let light = data.0.iter().find_map(|(k, v)| match (k, v) {
            (LuaValue::Str(name), LuaValue::Table(t)) if name == "lightSource" => Some(t),
            _ => None,
        })?;
        let charge = light.get_num("life")? as f32;
        if light.get_str("fuel")? != config.fuel || !(0.0..=1.0).contains(&charge) {
            return None;
        }
        let max = data.get_num("maxHealth")? as i32;
        let health = data.get_num("health")? as i32;
        // A novice using Build Cheat can build an intact 0/0 pillar.
        if health < 0 || health > max || (health == 0 && max != 0) {
            return None;
        }
        Some((
            Pillar {
                fuel: self.inventory.catalog().lookup(&config.fuel)?,
                radius: config.radius,
                offset,
                charge,
                delta: 0.0,
                installed: charge > 0.0,
                active: false,
                last_minute: None,
            },
            health,
            max,
        ))
    }
}

impl Pillar {
    pub(super) fn pack(self, row: &Object, item: &ItemRecord, fuel: &str) -> Option<ItemRecord> {
        let mut data = item.mod_data().unwrap_or_default();
        data.insert_str("name", &row.name);
        data.insert_num("health", row.health.into());
        data.insert_num("maxHealth", row.max_health.into());
        data.insert_str("thumpSound", "ZombieThumpGeneric");
        let mut light = LuaTable::default();
        light.insert_num("radius", self.radius.into());
        light.insert_num("xoffset", self.offset.0.into());
        light.insert_num("yoffset", self.offset.1.into());
        light.insert_num("life", self.charge.into());
        light.insert_str("fuel", fuel);
        data.0
            .push((LuaValue::Str("lightSource".into()), LuaValue::Table(light)));
        item.with_mod_data(&data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::fixtures::store_with_failure_injection;
    use nec_persist::MemoryStore;

    fn light(fuel: i16) -> Pillar {
        Pillar {
            fuel,
            radius: 10,
            offset: (-4, 0),
            charge: 0.99,
            delta: 0.006,
            installed: true,
            active: false,
            last_minute: None,
        }
    }

    #[test]
    fn stock_signal_and_minute_gate_keep_empty_battery_installed() {
        let mut l = light(1);
        l.active = true;
        let signal = l.signal((10635, 9465, 0), 2);
        // 42.23 dedicated server, first toggle.
        let hex: String = signal.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "0046262c004613e40000000000000000022501013f7d70a43bc49ba6"
        );
        assert!(l.advance(90));
        assert!(!l.advance(100));
        assert!(l.advance(101));
        assert!((l.charge - 0.9834).abs() < 0.00001);
        assert!(l.advance(2000));
        assert!(l.installed && !l.active && l.charge == 0.0);
    }

    #[test]
    fn pillar_exchange_rechecks_charge_and_identity_then_preserves_state_on_pickup() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut g = Game::new(data.inventory(store, 82));
        g.set_world(data.world.clone());
        g.load_topology(Some(&media)).unwrap();
        let at = (10635, 9465, 0);
        g.prepare_character(1, "builder", 0, &[], &[], &[]).unwrap();
        g.positions.insert(1, (10635.5, 9466.5, 0.0));
        let root = ContainerId::PlayerInventory { player: 1 };
        let fuel = g.inventory.catalog().lookup("Base.Battery").unwrap();
        let sprite = data.world.tiles().sprite_id("carpentry_02_61").unwrap();
        let row = Object {
            id: 77,
            sprite,
            name: "WoodLampPillar".into(),
            health: 1000,
            max_health: 1200,
            form: Form::Pillar(light(fuel)),
        };
        let index = g.site(at).unwrap().dynamic_index(0) as i16;
        g.commit_topology(at, vec![row.clone()], &[], vec![])
            .unwrap();
        for (name, id, uses) in [
            ("Base.Battery", 11, 50),
            ("Base.Battery", 12, 0),
            ("Base.HandTorch", 13, 25),
        ] {
            let item = g
                .inventory
                .build_item(g.inventory.catalog().lookup(name).unwrap(), id)
                .unwrap()
                .with_uses(uses)
                .unwrap();
            g.inventory.insert_item(&root, item).unwrap();
        }
        let job = Job {
            at,
            index,
            id: 77,
            action: Action::Insert(11),
        };
        for id in [12, 13, 14] {
            assert!(g
                .finish_pillar(
                    1,
                    Job {
                        action: Action::Insert(id),
                        ..job
                    }
                )
                .is_err());
        }
        assert!(g.finish_pillar(1, Job { id: 78, ..job }).is_err());
        assert!(g.check_pillar(1, job).is_ok());
        fail();
        assert!(g.finish_pillar(1, job).is_err());
        assert!(g.own_inventory_item(1, &root, 11).is_some());
        assert!(matches!(g.object_rows(at)[0].form,Form::Pillar(l) if l.charge==0.99 && !l.active));
        g.finish_pillar(1, job).unwrap();
        assert!(g.finish_pillar(1, job).is_err());
        assert!(g.own_inventory_item(1, &root, 11).is_none());
        let returned = g
            .inventory
            .items_in(&root)
            .unwrap()
            .into_iter()
            .filter(|i| i.registry_id() == fuel && i.id() != 12)
            .collect::<Vec<_>>();
        assert_eq!(returned.len(), 1);
        assert_eq!(returned[0].base_fields().unwrap().uses, Some(140));
        let Form::Pillar(l) = g.object_rows(at)[0].form else {
            panic!()
        };
        assert!(l.active && (l.charge - 0.35).abs() < 0.00001);
        g.topology.squares.clear();
        g.topology.pillar_sites.clear();
        g.load_topology(Some(&media)).unwrap();
        assert!(g.topology.pillar_sites.contains(&at));
        let Form::Pillar(restored) = g.object_rows(at)[0].form else {
            panic!()
        };
        assert_eq!(restored.charge, l.charge);
        assert!(restored.active);
        g.world_age = 2.0;
        g.tick_pillars();
        g.world_age += 0.2;
        g.tick_pillars();
        assert!(matches!(g.object_rows(at)[0].form, Form::Pillar(now) if now.charge < l.charge));
        let tile = data.world.tiles().moveable_by_id(sprite).unwrap();
        let item = nec_game::item_build::picked_up_moveable(
            g.inventory.catalog().lookup("Base.Moveable").unwrap(),
            100,
            "carpentry_02_61",
            tile,
        )
        .unwrap();
        let packed = l.pack(&row, &item, "Base.Battery").unwrap();
        let north = data.world.tiles().sprite_id("carpentry_02_60").unwrap();
        let (moved, hp, max) = g.unpack_pillar(&packed, north).unwrap();
        assert_eq!((hp, max, moved.offset), (1000, 1200, (0, -5)));
        assert_eq!(moved.charge, l.charge);
        assert!(moved.installed && !moved.active && moved.delta == 0.0);
        for (health, max_health, valid) in [(0, 0, true), (0, 300, false), (-1, 0, false), (1, 0, false)] {
            let pillar = Object { health, max_health, ..row.clone() };
            let packed = l.pack(&pillar, &item, "Base.Battery").unwrap();
            let restored = g.unpack_pillar(&packed, north);
            assert_eq!(restored.map(|(_, hp, max)| (hp, max)), valid.then_some((health, max_health)));
        }
    }
}
