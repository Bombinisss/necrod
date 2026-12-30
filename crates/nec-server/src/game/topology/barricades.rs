use super::{At, BuildJob, Edit, EditJob, Form, Game, Object, Target};
use nec_game::build_content::{BarricadeMaterial, BuildRecipe};
use nec_game::inventory::ItemEdit;
use nec_persist::StoreWrite;
use nec_proto::inventory::ContainerId;
use nec_proto::item::ItemRecord;
use nec_proto::services::{put_i16, put_i32};
use nec_proto::timed_action::{ObjectRef, TimedRequest};
use nec_proto::PacketType;
use nec_world::{DoorKind, ObjectClass};

const NORTH: u8 = 0;
const EAST: u8 = 2;
const SOUTH: u8 = 4;
const WEST: u8 = 6;
const STRENGTH: [f32; 11] = [1.0, 1.0, 1.1, 1.14, 1.18, 1.22, 1.26, 1.3, 1.34, 1.4, 1.5];

pub(in crate::game) fn aperture_sides((x, y, z): At, north: bool) -> [(At, u8); 2] {
    if north {
        [((x, y, z), NORTH), ((x, y - 1, z), SOUTH)]
    } else {
        [((x, y, z), WEST), ((x - 1, y, z), EAST)]
    }
}

pub(super) fn write_health(out: &mut Vec<u8>, planks: &[i16; 4], sheet: i16, bars: i16) {
    for health in planks.iter().copied().chain([sheet, bars]) {
        put_i16(out, health);
    }
}

// IsoBarricade.Damage uses SyncIsoObject, distinct from the short STATE
// fields used by construction and the extra zombie sprite refresh.
pub(super) fn damage_sync(at: At, index: i32, form: &Form) -> Option<Vec<u8>> {
    let Form::Barricade { planks, metal_health, metal_bar_health, .. } = *form else {
        return None;
    };
    let count = planks.iter().filter(|&&hp| hp > 0).count() as i32;
    let health = if metal_health > 0 || metal_bar_health > 0 {
        i32::from(metal_health.max(metal_bar_health))
    } else {
        planks.iter().map(|&hp| i32::from(hp.max(0))).sum::<i32>() / count.max(1)
    };
    let mut body = vec![0; 5]; // no reserve water or fluid container
    put_i32(&mut body, health);
    for hp in [metal_health, metal_bar_health].into_iter().chain(planks) {
        put_i32(&mut body, i32::from(hp));
    }
    Some(nec_proto::inventory::SyncIsoObject {
        class_id: nec_proto::map_object::CLASS_BARRICADE,
        x: at.0, y: at.1, z: at.2, index: index as i8, exist: 1, state: 0, body,
    }.encode())
}

impl Game {
    pub(in crate::game) fn aperture_is_barricaded(&self, at: At, north: bool) -> bool {
        aperture_sides(at, north).into_iter().any(|(square, direction)| {
            self.barricade_on_side(square, direction).is_some()
        })
    }

    fn barricade_on_side(&self, at: At, direction: u8) -> Option<(usize, &Object)> {
        self.object_rows(at).iter().enumerate().find(|(_, row)| {
            matches!(row.form, Form::Barricade { direction: side, .. } if side == direction)
        })
    }

    pub(super) fn barricade_for_weapon_contact(
        &self,
        actor: i16,
        at: At,
        north: bool,
    ) -> Option<(At, i32)> {
        self.barricades_for_weapon_contact(actor, at, north).into_iter().flatten().next()
    }

    pub(super) fn barricade_blocks_vision(&self, at: At, index: i32) -> bool {
        self.dynamic_object(at, index).is_some_and(|(_, row)| {
            matches!(row.form, Form::Barricade { planks, metal_health, .. }
                if metal_health > 0 || planks.iter().filter(|&&hp| hp > 0).count() > 2)
        })
    }

    pub(super) fn hit_barricade(&mut self, actor: i16, at: At, index: i32, loss: i32) -> bool {
        let Some((_, row)) = self.dynamic_object(at, index) else { return false };
        let id = row.id;
        let metal = is_metal_barricade(row);
        if !self.house_interaction_allowed(actor, at.0, at.1) {
            return false;
        }
        if loss == 0 {
            // A shove against bars still produces an impact and a health snapshot.
            let Some(payload) = damage_sync(at, index, &row.form) else { return false };
            self.announce_m8_square(at, PacketType::SyncIsoObject, payload);
        } else if !self.damage_topology(at, index, loss) {
            return false;
        }
        let impact = if metal { "HitBarricadeMetal" } else { "HitBarricadePlank" };
        self.emit_structure_audio(at, impact);
        self.emit_structure_impact_noise(actor, at);
        if !self.object_rows(at).iter().any(|row| row.id == id) {
            let broken = if metal { "BreakBarricadeMetal" } else { "BreakBarricadePlank" };
            if let Some(position) = self.positions.get(&actor)
                .and_then(|&(x, y, z)| super::position_square([x, y, z]))
            {
                self.emit_structure_audio(position, broken);
            }
        }
        true
    }

    pub(super) fn barricades_for_weapon_contact(
        &self,
        actor: i16,
        at: At,
        north: bool,
    ) -> [Option<(At, i32)>; 2] {
        let Some(&(px, py, _)) = self.positions.get(&actor) else { return [None, None] };
        let mut sides = aperture_sides(at, north);
        let on_opposite_square = if north { py < at.1 as f32 } else { px < at.0 as f32 };
        if on_opposite_square {
            sides.swap(0, 1);
        }
        sides.map(|(square, direction)| {
            let (local, _) = self.barricade_on_side(square, direction)?;
            Some((square, self.site(square)?.dynamic_index(local) as i32))
        })
    }

    fn build_barricade_direction(&self, job: &BuildJob, recipe: &BuildRecipe) -> Option<u8> {
        let tiles = self.map.as_ref()?.tiles();
        [
            (NORTH, &recipe.north),
            (EAST, &recipe.east),
            (SOUTH, &recipe.south),
            (WEST, &recipe.west),
        ]
        .into_iter()
        .find_map(|(direction, sprite)| {
            (sprite.as_deref().and_then(|name| tiles.sprite_id(name)) == Some(job.sprite))
                .then_some(direction)
        })
    }

    fn aperture_north(&self, object: ObjectRef, require_closed: bool) -> Option<bool> {
        let at = (object.x, object.y, i32::from(object.z));
        if let Some((_, row)) = self.dynamic_object(at, i32::from(object.index)) {
            return match row.form {
                // Stock permits barricading an open built door. The closed-door
                // requirement applies to authored IsoDoor objects.
                Form::Thumpable { north, door: true, .. } => Some(north),
                Form::Thumpable { north, .. } if row.is_built_window_frame() => {
                    Some(north)
                }
                _ => None,
            };
        }
        match self.object_of(&object)? {
            ObjectClass::Window(window) => Some(window.north),
            ObjectClass::WindowFrame { north } if self.site(at).is_some_and(|square| {
                let Some(map) = self.map.as_ref() else { return false };
                !square.sprites.iter().any(|&sprite| {
                    matches!(map.tiles().class_of(sprite), Some(ObjectClass::Window(window)) if window.north == north)
                })
            }) => Some(north),
            ObjectClass::Door(door)
                if door.kind == DoorKind::Plain
                    && (!require_closed || !self.door_state(at, object.index, &door).0) =>
            {
                Some(door.north)
            }
            _ => None,
        }
    }

    pub(super) fn check_barricade_placement(
        &self,
        job: &BuildJob,
        recipe: &BuildRecipe,
        material: BarricadeMaterial,
        rows: &[Object],
    ) -> Result<Option<usize>, &'static str> {
        let direction = self
            .build_barricade_direction(job, recipe)
            .ok_or("invalid barricade side")?;
        let (x, y, z) = job.at;
        let (x, y) = (
            x + i32::from(direction == EAST),
            y + i32::from(direction == SOUTH),
        );
        let north = matches!(direction, NORTH | SOUTH);
        let target = (x, y, z);
        let square = self
            .site(target)
            .ok_or("barricade aperture square missing")?;
        let count = square.authored_len() + self.object_rows(target).len();
        if !self.house_interaction_allowed(job.actor, x, y)
            || !(0..count).any(|index| {
                self.aperture_north(
                    ObjectRef {
                        x,
                        y,
                        z: z as i8,
                        index: index as i16,
                    },
                    true,
                ) == Some(north)
            })
        {
            return Err("barricade needs a compatible door or window");
        }
        let found = rows.iter().enumerate().find(|(_, row)| {
            matches!(row.form, Form::Barricade { direction: side, .. } if side == direction)
        });
        match found {
            None => Ok(None),
            Some((index, row))
                if material == BarricadeMaterial::Plank
                    && matches!(row.form,
                Form::Barricade { planks, metal_health: 0, metal_bar_health: 0, .. }
                if planks.contains(&0)) =>
            {
                Ok(Some(index))
            }
            Some(_) => Err("barricade side is occupied"),
        }
    }

    // IsoBarricade.getNewBarricadeIndex places a near panel directly after
    // its aperture. On the far side it precedes the matching curtain.
    fn barricade_slot(&self, at: At, direction: u8, rows: &[Object]) -> usize {
        if matches!(direction, WEST | NORTH) {
            let Some(site) = self.site(at) else { return rows.len() };
            for slot in 0..rows.len() {
                let target = ObjectRef {
                    x: at.0, y: at.1, z: at.2 as i8, index: site.dynamic_index(slot) as i16,
                };
                if self.aperture_north(target, true) == Some(direction == NORTH) {
                    return slot + 1;
                }
            }
            // Authored apertures precede the dynamic object list.
            return 0;
        }
        let edge = if direction == EAST { 1 } else { 3 };
        rows.iter().position(|row| matches!(row.form, Form::Sheet { .. })
            && row.sprite.rem_euclid(4) == edge).unwrap_or(0)
    }

    // DebugContextMenu passes nil for both character and material. Do not
    // grant XP, multiply health by skill or mint salvage on debug removal.
    // Derive the side from the authoritative position, never client input.
    pub(super) fn editor_barricade(
        &mut self, actor: i16, opening: At, north: bool, action: &str, expected: i32,
    ) -> Option<()> {
        let &(x,y,_) = self.positions.get(&actor)?;
        let opposite = if north { y < opening.1 as f32 } else { x < opening.0 as f32 };
        let (at, direction) = aperture_sides(opening,north)[usize::from(opposite)];
        if !self.house_interaction_allowed(actor,at.0,at.1) { return None; }
        let site = self.site(at)?;
        let mut rows = self.objects_on_site(at);
        let found = self.barricade_on_side(at,direction).map(|(i,_)|i);
        let local = found.unwrap_or_else(||self.barricade_slot(at,direction,&rows));
        let mut row = if found.is_some() {
            rows[local].clone()
        } else {
            Object {
                id: self.next_object_id()?, sprite: 0, name: "Barricade".into(),
                health: 0, max_health: match action {
                    "WindowAddMetal" => 5000,
                    "WindowAddMetalBar" => 3000,
                    "WindowAddPlank" => 4000,
                    _ => return None,
                },
                form: Form::Barricade { direction, planks: [0; 4], metal_health: 0, metal_bar_health: 0 },
            }
        };
        let Form::Barricade { planks, metal_health, metal_bar_health, .. } = &mut row.form else { return None };
        let current = if *metal_health > 0 { 5 } else if *metal_bar_health > 0 { 6 }
            else { planks.iter().filter(|&&hp|hp>0).count() as i32 };
        if current != expected { return None; }
        match (action,current) {
            ("WindowAddPlank",0..=3) => *planks.iter_mut().find(|hp| **hp==0)?=1000,
            ("WindowRemovePlank",1..=4) => *planks.iter_mut().rev().find(|hp| **hp>0)?=0,
            ("WindowAddMetal",0) => *metal_health=5000,
            ("WindowRemoveMetal",5) => *metal_health=0,
            ("WindowAddMetalBar",0) => *metal_bar_health=3000,
            ("WindowRemoveMetalBar",6) => *metal_bar_health=0,
            _ => return None,
        }
        self.refresh_barricade(&mut row);
        if row.health == 0 {
            rows.remove(local);
        } else if found.is_some() {
            rows[local]=row.clone();
        } else {
            rows.insert(local,row.clone());
        }
        self.commit_topology(at,rows,&[],Vec::new()).ok()?;
        if row.health == 0 {
            self.tell_topology_removed(at,site.dynamic_index(local));
        } else if found.is_some() {
            self.tell_barricade_state(at,site.dynamic_index(local),&row);
        } else {
            let index=self.site(at).unwrap_or(site).dynamic_index(local);
            self.tell_topology_added(at,index,&row);
        }
        Some(())
    }

    pub(super) fn finish_barricade_build(
        &mut self,
        job: &BuildJob,
        recipe: &BuildRecipe,
        material: BarricadeMaterial,
        replacement: Option<usize>,
        input: Option<ItemRecord>,
        edits: Vec<ItemEdit>,
        mut records: Vec<StoreWrite>,
    ) -> Result<(), &'static str> {
        let actor = job.actor;
        let at = job.at;
        let direction = self
            .build_barricade_direction(job, recipe)
            .ok_or("invalid barricade side")?;
        let mut rows = self.objects_on_site(at);
        let local = replacement.unwrap_or_else(|| self.barricade_slot(at, direction, &rows));
        let site = self.site(at).ok_or("barricade square missing")?;
        let carpentry = self.build_skill(actor);
        let welding = self.build_skill_level(actor, "MetalWelding");
        let strength_level = if material == BarricadeMaterial::Plank || welding < 2 {
            carpentry
        } else {
            welding
        };
        let (base_health, max_health) = match material {
            BarricadeMaterial::Plank => (1000, 4000),
            BarricadeMaterial::MetalSheet => (5000, 5000),
            BarricadeMaterial::MetalBar => (if input.is_some() { 5000 } else { 3000 }, 3000),
        };
        let scaled_health = input
            .as_ref()
            .and_then(|item| {
                let info = self.inventory.catalog().info(item.registry_id())?;
                let max = info.script.condition_max.max(1);
                Some(
                    (f32::from(item.condition().unwrap_or(max)) / f32::from(max)
                        * base_health as f32) as i32,
                )
            })
            .unwrap_or(base_health);
        let health = (scaled_health as f32 * STRENGTH[usize::from(strength_level.min(10))]) as i16;
        if health <= 0 {
            return Err("barricade material is broken");
        }
        let mut row = if replacement.is_some() {
            rows[local].clone()
        } else {
            Object {
                id: self.next_object_id().ok_or("object IDs exhausted")?,
                name: recipe.name.clone(),
                sprite: job.sprite,
                health: 0,
                max_health,
                form: Form::Barricade {
                    direction,
                    planks: [0; 4],
                    metal_health: 0,
                    metal_bar_health: 0,
                },
            }
        };
        let Form::Barricade {
            planks,
            metal_health,
            metal_bar_health,
            ..
        } = &mut row.form
        else {
            return Err("barricade changed");
        };
        match material {
            BarricadeMaterial::Plank => {
                *planks
                    .iter_mut()
                    .find(|hp| **hp == 0)
                    .ok_or("barricade is full")? = health
            }
            BarricadeMaterial::MetalSheet => *metal_health = health,
            BarricadeMaterial::MetalBar => *metal_bar_health = health,
        }
        self.refresh_barricade(&mut row);
        if replacement.is_some() {
            rows[local] = row.clone();
        } else {
            rows.insert(local, row.clone());
        }

        let xp = if material == BarricadeMaterial::Plank {
            self.stage_build_xp(actor, recipe.experience as f32, &mut records)?
        } else if let Some((skill, amount)) = &recipe.skill_xp {
            let mut body = self.bodies.get(&actor).cloned().ok_or("missing builder")?;
            self.award_xp(actor, &mut body.condition, skill, *amount);
            Some(body)
        } else {
            None
        };
        let hands = self.hands_after_edits(actor, &edits);
        let old_hands = self.hands.get(&actor).copied().unwrap_or((-1, -1));
        if xp.is_some() || hands != old_hands {
            let body = xp
                .as_ref()
                .or_else(|| self.bodies.get(&actor))
                .ok_or("missing builder")?;
            records.push(
                self.profile_write_with_hands(actor, body, hands)
                    .ok_or("missing builder profile")?,
            );
        }
        self.commit_topology(at, rows, &edits, records)?;
        let index = self.site(at).unwrap_or(site).dynamic_index(local);
        if let Some(body) = xp {
            if material == BarricadeMaterial::Plank {
                self.publish_build_xp(actor, body);
            } else {
                let packet = body.condition.player_xp(actor);
                self.bodies.insert(actor, body);
                self.push(Target::Player(actor), PacketType::PlayerXp, packet);
            }
        }
        self.publish_build_materials(actor, edits);
        self.publish_edited_hands(actor, hands);
        self.sync_carry_change(actor);
        if replacement.is_some() {
            self.tell_barricade_state(at, index, &row);
        } else {
            self.tell_topology_added(at, index, &row);
        }
        Ok(())
    }

    pub(in crate::game) fn refresh_barricade(&self, row: &mut Object) {
        let Form::Barricade {
            direction,
            planks,
            metal_health,
            metal_bar_health,
        } = row.form
        else {
            return;
        };
        let (tileset, index) = if metal_health > 0 {
            let healthy = match direction {
                NORTH => 25,
                EAST => 28,
                SOUTH => 29,
                _ => 24,
            };
            (
                "constructedobjects_01",
                healthy + if metal_health <= 2500 { 2 } else { 0 },
            )
        } else if metal_bar_health > 0 {
            (
                "constructedobjects_01",
                match direction {
                    NORTH => 53,
                    EAST => 52,
                    SOUTH => 54,
                    _ => 55,
                },
            )
        } else {
            let count = planks.iter().filter(|hp| **hp > 0).count();
            let base = match direction {
                NORTH => 9,
                EAST => 0,
                SOUTH => 1,
                _ => 8,
            };
            ("carpentry_01", base + count.saturating_sub(1) * 2)
        };
        if let Some(sprite) = self
            .map
            .as_ref()
            .and_then(|map| map.tiles().sprite_id(&format!("{tileset}_{index}")))
        {
            row.sprite = sprite;
        }
        row.health = planks
            .into_iter()
            .chain([metal_health, metal_bar_health])
            .map(i32::from)
            .sum();
    }

    pub(in crate::game) fn tell_barricade_state(&mut self, at: At, index: usize, row: &Object) {
        let Form::Barricade {
            planks,
            metal_health,
            metal_bar_health,
            ..
        } = row.form
        else {
            return;
        };
        let mut payload = vec![0]; // square object selector
        for coordinate in [at.0, at.1, at.2] {
            payload.extend_from_slice(&(coordinate as f32).to_be_bytes());
        }
        put_i32(&mut payload, index as i32);
        payload.push(10); // IsoObjectChange.STATE
        write_health(&mut payload, &planks, metal_health, metal_bar_health);
        self.announce_m8_square(at, PacketType::ObjectChange, payload);
    }

    fn unbarricade_target(
        &self,
        actor: i16,
        aperture: ObjectRef,
    ) -> Result<(At, i16, i32), &'static str> {
        let north = self
            .aperture_north(aperture, false)
            .ok_or("missing barricaded door or window")?;
        let (x, y, z) = (aperture.x, aperture.y, i32::from(aperture.z));
        let &(px, py, _) = self
            .positions
            .get(&actor)
            .ok_or("missing player's position")?;
        let (at, direction) = match (north, if north { py < y as f32 } else { px < x as f32 }) {
            (true, false) => ((x, y, z), NORTH),
            (false, false) => ((x, y, z), WEST),
            (true, true) => ((x, y - 1, z), SOUTH),
            (false, true) => ((x - 1, y, z), EAST),
        };
        if self.dead.contains(&actor)
            || !self.near_site(actor, at, 2.75)
            || !self.house_interaction_allowed(actor, x, y)
            || !self.house_interaction_allowed(actor, at.0, at.1)
        {
            return Err("barricade is out of reach or protected");
        }
        let square = self.site(at).ok_or("missing barricade square")?;
        let (local, row) = self.object_rows(at).iter().enumerate().find(|(_, row)| {
            matches!(row.form, Form::Barricade { direction: side, .. } if side == direction)
        }).ok_or("missing barricade on the player's side")?;
        Ok((at, square.dynamic_index(local) as i16, row.id))
    }

    fn check_unbarricade_tool(&mut self, actor: i16, metal: bool) -> Result<(), &'static str> {
        let id = self.hands.get(&actor).map_or(-1, |hands| hands.0);
        let root = ContainerId::PlayerInventory { player: actor };
        let tool = self
            .own_inventory_item(actor, &root, id)
            .ok_or("unbarricading tool is not held")?;
        let info = self
            .inventory
            .catalog()
            .info(tool.registry_id())
            .ok_or("unbarricading tool is missing")?;
        if (metal && info.full_type == "Base.BlowTorch")
            || (!metal
                && info
                    .script
                    .tags
                    .iter()
                    .any(|tag| tag == "base:removebarricade"))
        {
            Ok(())
        } else {
            Err("wrong tool for barricade")
        }
    }

    pub(super) fn prepare_unbarricade(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<EditJob, &'static str> {
        let aperture = request
            .object
            .ok_or("unbarricading needs a door or window")?;
        let (at, index, durable) = self.unbarricade_target(actor, aperture)?;
        let metal = self
            .dynamic_object(at, i32::from(index))
            .is_some_and(|(_, row)| is_metal_barricade(row));
        self.check_unbarricade_tool(actor, metal)?;
        let units = 200
            - i64::from(self.build_skill(actor)) * 5
            - if self.player_has_trait(actor, "handy") {
                20
            } else {
                0
            };
        Ok(EditJob {
            at,
            index,
            durable,
            edit: Edit::Unbarricade { aperture },
            duration: units * 20,
        })
    }

    pub(super) fn finish_unbarricade(
        &mut self,
        actor: i16,
        job: &EditJob,
        aperture: ObjectRef,
    ) -> Result<(), &'static str> {
        let (at, index, durable) = self.unbarricade_target(actor, aperture)?;
        if (at, durable) != (job.at, job.durable) {
            return Err("barricade changed during removal");
        }
        let local = self
            .dynamic_object(at, i32::from(index))
            .ok_or("barricade missing")?
            .0;
        let mut rows = self.objects_on_site(at);
        let mut row = rows[local].clone();
        let metal = is_metal_barricade(&row);
        self.check_unbarricade_tool(actor, metal)?;
        let Form::Barricade {
            planks,
            metal_health,
            metal_bar_health,
            ..
        } = &mut row.form
        else {
            return Err("barricade changed during removal");
        };
        let (returned, count, fraction) = if *metal_health > 0 {
            (
                "Base.SheetMetal",
                1,
                f32::from(std::mem::take(metal_health)) / 5000.0,
            )
        } else if *metal_bar_health > 0 {
            (
                "Base.MetalBar",
                3,
                f32::from(std::mem::take(metal_bar_health)) / 3000.0,
            )
        } else {
            let hp = planks
                .iter_mut()
                .rfind(|hp| **hp > 0)
                .ok_or("barricade is empty")?;
            ("Base.Plank", 1, f32::from(std::mem::take(hp)) / 1000.0)
        };
        self.refresh_barricade(&mut row);
        let removed = row.health <= 0;
        if removed {
            rows.remove(local);
        } else {
            rows[local] = row.clone();
        }
        let catalog = self.inventory.catalog();
        let registry = catalog
            .lookup(returned)
            .ok_or("missing recovered barricade material")?;
        let max = catalog
            .info(registry)
            .ok_or("missing recovered material script")?
            .script
            .condition_max;
        let scaled = f32::from(max) * fraction.min(1.0);
        // Stock's metal-bar recovery caps each returned bar at one condition.
        let condition = if count == 3 {
            scaled.min(1.0)
        } else {
            scaled.max(1.0)
        } as u8;
        let mut edits = Vec::new();
        let root = ContainerId::PlayerInventory { player: actor };
        for _ in 0..count {
            let id = self.inventory.allocate_container_id();
            let mut item = self
                .inventory
                .build_item(registry, id)
                .ok_or("could not recover barricade material")?;
            item.set_condition(condition)
                .ok_or("invalid recovered material condition")?;
            edits.push(ItemEdit {
                container: root.clone(),
                remove: None,
                insert: Some(item),
            });
        }
        let mut records = Vec::new();
        let xp = if metal {
            None
        } else {
            let mut body = self.bodies.get(&actor).cloned().ok_or("missing builder")?;
            body.condition.add_skill_xp("Woodwork", 2.0);
            self.award_xp(actor, &mut body.condition, "Strength", 2.0);
            records.push(
                self.profile_write(actor, &body)
                    .ok_or("missing builder profile")?,
            );
            Some(body)
        };
        // Stock removes the object server-side. The client's conditional Use runs
        // after that removal, so ordinary multiplayer removal leaves the torch charge.
        self.commit_topology(at, rows, &edits, records)?;
        if removed {
            self.tell_topology_removed(at, index as usize);
        } else {
            self.tell_barricade_state(at, index as usize, &row);
        }
        self.publish_item_edits(actor, edits);
        if let Some(body) = xp {
            let packet = body.condition.player_xp(actor);
            self.bodies.insert(actor, body);
            self.push(Target::Player(actor), PacketType::PlayerXp, packet);
        }
        self.sync_carry_change(actor);
        Ok(())
    }
}

fn is_metal_barricade(row: &Object) -> bool {
    matches!(row.form, Form::Barricade { metal_health, metal_bar_health, .. }
        if metal_health > 0 || metal_bar_health > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_proto::map_object::ObjectBody;
    use std::path::Path;

    #[test]
    fn damage_sync_matches_stock_sheet_bars_and_average_plank_health() {
        let sync = |planks, metal_health, metal_bar_health| {
            damage_sync((10639, 10265, 0), 4, &Form::Barricade {
                direction: EAST, planks, metal_health, metal_bar_health,
            }).unwrap()
        };
        // Stock Rosewood captures, metalimpact frame 39 and barmatch frame 59.
        assert_eq!(sync([0; 4], 5600, 0), [
            0x00, 0x00, 0x29, 0x8f, 0x00, 0x00, 0x28, 0x19, 0x00, 0x00, 0x00, 0x00,
            0x04, 0x01, 0x00, 0x1b, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x15, 0xe0,
            0x00, 0x00, 0x15, 0xe0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00
        ]);
        assert_eq!(sync([0; 4], 0, 3000), [
            0x00, 0x00, 0x29, 0x8f, 0x00, 0x00, 0x28, 0x19, 0x00, 0x00, 0x00, 0x00,
            0x04, 0x01, 0x00, 0x1b, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0b, 0xb8,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0b, 0xb8, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00
        ]);
        let packet = sync([1000, 751, 0, 0], 0, 0);
        assert_eq!(&packet[21..25], &875_i32.to_be_bytes());
        assert_eq!(&packet[33..37], &1000_i32.to_be_bytes());
        assert_eq!(&packet[37..41], &751_i32.to_be_bytes());
    }

    #[test]
    fn barricade_wire_body_preserves_saved_planks_and_metal_health() {
        let legacy = serde_json::from_str(r#"{"Barricade":{"direction":6,"planks":[1000,0,0,0]}}"#)
            .expect("load the old west-facing plank save");
        for (form, direction, health) in [
            (legacy, 2, [1000, 0, 0, 0, 0, 0]),
            (
                Form::Barricade {
                    direction: EAST,
                    planks: [0; 4],
                    metal_health: 2850,
                    metal_bar_health: 0,
                },
                6,
                [0, 0, 0, 0, 2850, 0],
            ),
            (
                Form::Barricade {
                    direction: NORTH,
                    planks: [0; 4],
                    metal_health: 0,
                    metal_bar_health: 3562,
                },
                0,
                [0, 0, 0, 0, 0, 3562],
            ),
        ] {
            let row = Object {
                id: 1,
                name: "Barricade".into(),
                sprite: 1,
                health: 0,
                max_health: 0,
                form,
            };
            let ObjectBody::Custom {
                class,
                special,
                body,
                ..
            } = row.body(None)
            else {
                panic!("expected a stock barricade record");
            };
            assert_eq!(class, 27);
            assert!(special);
            let mut reader = nec_proto::Reader::new(&body);
            assert_eq!((reader.u8().unwrap(), reader.u8().unwrap()), (direction, 4));
            for value in health {
                assert_eq!(reader.i16().unwrap(), value);
            }
            reader.finish().unwrap();
        }
    }

    #[test]
    fn bathroom_panel_shifts_both_authored_neighbors_and_restores_their_indices() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let map = data.world;
        let at = (10662, 10246, 0);
        let square = || map.square(at.0, at.1, at.2).unwrap();
        let revision = || map.chunk_layout_revision(at.0 / 8, at.1 / 8);
        let original = square();
        assert_eq!(original.sprites.len(), 5);
        let before = revision();
        map.set_panel_sides(at, vec![NORTH]);
        let placed = square();
        assert_eq!(placed.dynamic_slot(3), Some(0));
        assert_eq!(placed.dynamic_index(1), 6);
        assert_eq!(&placed.sprites[4..], &original.sprites[3..]);
        for i in 3..5 {
            let saved = original.legacy_object_index(i);
            assert_eq!(placed.live_object_index(saved), Some(i + 1));
            assert_eq!(placed.legacy_object_index(i + 1), saved);
        }
        let after = revision();
        assert!(after > before);
        map.set_panel_sides(at, vec![]);
        assert!(revision() > after);
        assert_eq!(square(), original);
    }

    #[test]
    fn authored_curtain_keeps_pose_and_neighbors_when_a_plank_is_inserted() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(
            Box::new(nec_persist::MemoryStore::new()),
        );
        let mut game = Game::new(data.inventory(store, 19));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.prepare_character(1, "builder", 0, &[], &[], &[]).unwrap();
        let at = (10639, 10265, 0);
        game.positions.insert(1, (10639.5, 10265.5, 0.0));
        let root = ContainerId::PlayerInventory { player: 1 };
        for (id, name) in [(1, "Base.Hammer"), (2, "Base.Plank"), (3, "Base.Nails"), (4, "Base.Nails")] {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            let item = game.inventory.build_item(registry, id).unwrap();
            game.inventory.insert_item(&root, item).unwrap();
        }
        let job = BuildJob {
            actor: 1, id: 1, at, recipe: "BarricadePlanks".into(), north: false,
            sprite: data.world.tiles().sprite_id("carpentry_01_0").unwrap(),
            open_sprite: None, due: 0, material_sources: vec![root], entity_recipe: false, special: None,
        };
        let before = game.site(at).unwrap().sprites;
        assert_eq!(before.len(), 5);
        let mut curtain = ObjectRef { x: at.0, y: at.1, z: 0, index: 4 };
        game.toggle_curtain(1, curtain).unwrap();
        // 42.23 spends two nails on every plank. Losing one before the
        // action completes must leave the opening and other inputs intact.
        game.check_build(&job).unwrap();
        let bag = &job.material_sources[0];
        let nail = game.inventory.remove_item(bag, 4).unwrap();
        let remaining = game.inventory.items_in(bag).unwrap();
        assert_eq!(game.finish_build(&job), Err("construction material or tool is missing"));
        assert_eq!(game.inventory.items_in(bag).unwrap(), remaining);
        assert!(game.object_rows(at).is_empty());
        game.inventory.insert_item(bag, nail).unwrap();
        fail();
        assert!(game.finish_build(&job).is_err());
        assert_eq!(game.site(at).unwrap().sprites, before);
        assert!(game.object_rows(at).is_empty());
        game.finish_build(&job).unwrap();
        let shifted = game.site(at).unwrap();
        assert_eq!(shifted.dynamic_index(0), 4);
        assert_eq!(shifted.sprites[5], before[4]);
        assert_eq!(shifted.legacy_object_index(5), 4);
        let rows = game.object_rows(at);
        assert!(matches!(rows[0].form, Form::Barricade { direction: EAST, .. }));
        assert_eq!(rows.len(), 1);
        assert!(!nec_game::object_state::curtain_of(game.inventory.store(), at, 5));
        assert!(game.toggle_curtain(1, curtain).is_err());
        curtain.index = 5;
        game.toggle_curtain(1, curtain).unwrap();
        assert!(nec_game::object_state::curtain_of(game.inventory.store(), at, 5));

        let outside = (10640, 10265, 0);
        let before = game.site(outside).unwrap().sprites;
        assert_eq!(before.len(), 4);
        game.positions.insert(1, (10640.5, 10265.5, 0.0));
        for (id, name) in [(7, "Base.Plank"), (8, "Base.Nails"), (9, "Base.Nails")] {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            let item = game.inventory.build_item(registry, id).unwrap();
            game.inventory.insert_item(&ContainerId::PlayerInventory { player: 1 }, item).unwrap();
        }
        let job = BuildJob {
            at: outside, sprite: data.world.tiles().sprite_id("carpentry_01_8").unwrap(), ..job
        };
        game.check_build(&job).unwrap();
        game.finish_build(&job).unwrap();
        assert_eq!(game.site(outside).unwrap().dynamic_index(0), 3);
        let rows = game.object_rows(outside);
        assert!(matches!(rows[0].form, Form::Barricade { direction: WEST, .. }));
        assert_eq!(rows.len(), 1);
        assert_eq!(game.site(outside).unwrap().sprites[4], before[3]);
    }

    #[test]
    fn native_plank_barricade_accepts_open_built_doors_and_window_frames() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        game.load_topology(Some(&assets)).unwrap();
        game.prepare_character(1, "builder", 0, &[], &[], &[]).unwrap();
        let at = (10760, 9426, 0);
        game.positions.insert(1, (10760.5, 9426.5, 0.0));
        let tiles = data.world.tiles();
        let door = Object {
            id: game.next_object_id().unwrap(),
            name: "WoodenDoorLvl2".into(),
            sprite: tiles.sprite_id("carpentry_01_52").unwrap(),
            health: 100,
            max_health: 100,
            form: Form::Thumpable {
                materials: Default::default(),
                north: false,
                frame: false,
                door: true,
                open: true,
                open_sprite: Some(tiles.sprite_id("carpentry_01_54").unwrap()),
                lock_key: -1,
                lock_code: 0,
                padlocked: false, entity_build: None, finish: None,
                container: false,
            },
        };
        game.commit_topology(at, vec![door], &[], vec![]).unwrap();
        let root = ContainerId::PlayerInventory { player: 1 };
        for (id, name) in [(1, "Base.Hammer"), (2, "Base.Plank"), (3, "Base.Nails"), (4, "Base.Nails")] {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            let item = game.inventory.build_item(registry, id).unwrap();
            game.inventory.insert_item(&root, item).unwrap();
        }
        let job = BuildJob {
            actor: 1,
            id: 1,
            at,
            recipe: "BarricadePlanks".into(),
            north: false,
            sprite: tiles.sprite_id("carpentry_01_8").unwrap(),
            open_sprite: None,
            due: 0,
            material_sources: vec![root],
            entity_recipe: false,
            special: None,
        };
        let across = (10759, 9426, 0);
        assert!(game.can_reach_ignition_tile(1, across));
        game.check_build(&job).unwrap();
        game.finish_build(&job).unwrap();
        assert!(matches!(game.objects_on_site(at)[0].form, Form::Thumpable { open: true, .. }));
        assert!(game.aperture_is_barricaded(at, false));
        assert!(!game.can_reach_ignition_tile(1, across));
        let barricade = game.objects_on_site(at).remove(1);

        for (name, sprite) in [
            ("BrickWindowFrameLvl1", "walls_exterior_house_01_28"),
            ("BrickWindowFrameLvl2", "walls_exterior_house_01_12"),
            ("LogWindowFrameLvl1", "walls_logs_48"),
            ("StoneWindowFrame", "walls_logs_104"),
            ("MetalWindowFrameLvl1", "constructedobjects_01_72"),
            ("MetalWindowFrameLvl2", "constructedobjects_01_56"),
            ("WoodenWindowFrameLvl1", "walls_exterior_wooden_01_52"),
            ("WoodenWindowFrameLvl2", "walls_exterior_wooden_01_48"),
            ("WoodenWindowFrameLvl3", "walls_exterior_wooden_01_32"),
        ] {
            let mut frame = game.objects_on_site(at).remove(0);
            frame.name = name.into();
            frame.sprite = tiles.sprite_id(sprite).unwrap();
            assert!(matches!(tiles.class_of(frame.sprite), Some(ObjectClass::WindowFrame { north: false })));
            if let Form::Thumpable { door, open, open_sprite, .. } = &mut frame.form {
                *door = false;
                *open = false;
                *open_sprite = None;
            }
            let super::super::ObjectBody::Custom { body, .. } = frame.body(None) else {
                panic!("expected built thumpable");
            };
            let script = format!("Base.{name}");
            let offset = body.windows(script.len()).position(|v| v == script.as_bytes())
                .map_or(3 + name.len(), |start| start + script.len());
            let flags = u64::from_be_bytes(body[offset..offset + 8].try_into().unwrap());
            assert_ne!(flags & 32_768, 0, "{name}");
            let mut curtain = frame.clone();
            curtain.id = game.next_object_id().unwrap();
            curtain.name = "Curtain".into();
            curtain.sprite = tiles.sprite_id("fixtures_windows_curtains_01_20").unwrap();
            curtain.form = Form::Sheet {
                north: false, open: true,
                closed_sprite: tiles.sprite_id("fixtures_windows_curtains_01_16").unwrap(),
            };
            game.commit_topology(at, vec![frame.clone(), curtain.clone()], &[], vec![]).unwrap();
            assert_eq!(game.barricade_slot(at, WEST, game.object_rows(at)), 1);
            curtain.sprite = tiles.sprite_id("fixtures_windows_curtains_01_21").unwrap();
            assert_eq!(game.barricade_slot(across, EAST, &[barricade.clone(), curtain.clone()]), 1);
            assert_eq!(game.barricade_slot(across, SOUTH, &[barricade.clone(), curtain]), 0);
            game.commit_topology(at, vec![frame], &[], vec![]).unwrap();
            let recipe = &game.topology.recipes["BarricadePlanks"];
            assert_eq!(
                game.check_barricade_placement(&job, recipe, BarricadeMaterial::Plank, &[]),
                Ok(None),
                "{name}",
            );
        }

        let bat = game.inventory.catalog().lookup("Base.BaseballBat").unwrap();
        let item = game.inventory.build_item(bat, 123).unwrap();
        game.inventory.insert_item(&ContainerId::PlayerInventory { player: 1 }, item).unwrap();
        let index = game.site(at).unwrap().sprites.len() as i32;
        let mut rows = game.objects_on_site(at);
        let frame_health = rows[0].health;
        assert!(game.hit_built_structure(1, 123, at, index, 1));
        assert_eq!(game.objects_on_site(at)[0].health, frame_health);
        let barricade_health = barricade.health;
        rows.push(barricade);
        game.commit_topology(at, rows, &[], vec![]).unwrap();
        assert!(game.hit_built_structure(1, 123, at, index, 1));
        let rows = game.objects_on_site(at);
        assert_eq!(rows[0].health, frame_health);
        assert_eq!(rows[1].health, barricade_health - 25);
    }

    #[test]
    fn installed_metal_barricades_build_on_the_opposite_side_of_a_window() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let at = (10639, 10265, 0);
        for (recipe, sprite, health, uses) in [
            ("BarricadeMetalSheet", "constructedobjects_01_28", 2850, 4),
            ("BarricadeMetalBar", "constructedobjects_01_52", 3562, 2),
        ] {
            let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
            game.set_world(data.world.clone());
            game.load_topology(Some(&assets)).unwrap();
            game.prepare_character(1, "builder", 0, &[], &[], &[])
                .unwrap();
            game.positions.insert(1, (10638.5, 10266.5, 0.0));
            let root = ContainerId::PlayerInventory { player: 1 };
            for (id, name) in [
                (1, "Base.BlowTorch"),
                (2, "Base.WeldingRods"),
                (3, "Base.SheetMetal"),
                (4, "Base.MetalBar"),
                (5, "Base.MetalBar"),
                (6, "Base.MetalBar"),
            ] {
                let registry = game.inventory.catalog().lookup(name).unwrap();
                let mut item = game.inventory.build_item(registry, id).unwrap();
                if id == 1 {
                    item = item.with_uses(5).unwrap().with_custom_weight(0.65).unwrap();
                }
                if id >= 3 {
                    item.set_condition(5).unwrap();
                }
                game.inventory.insert_item(&root, item).unwrap();
            }
            let job = BuildJob {
                actor: 1,
                id: 1,
                at,
                recipe: recipe.into(),
                north: false,
                sprite: game
                    .map
                    .as_ref()
                    .unwrap()
                    .tiles()
                    .sprite_id(sprite)
                    .unwrap(),
                open_sprite: None,
                due: 0,
                material_sources: vec![root.clone()],
                entity_recipe: false,
                special: None,
            };
            assert_eq!(game.finish_build(&job), Err(super::super::METAL_SKILL_TOO_LOW));
            assert!(!game.aperture_is_barricaded((10640, 10265, 0), false));
            assert_eq!(game.inventory.items_in(&root).unwrap().len(), 6);
            game.bodies.get_mut(&1).unwrap().condition.set_skill_level("MetalWelding", 3);
            if recipe == "BarricadeMetalBar" {
                for id in [6, 1, 2] {
                    let original = game.inventory.remove_item(&root, id).unwrap();
                    if id != 6 {
                        game.inventory.insert_item(&root, original.with_uses(2).unwrap()).unwrap();
                    }
                    let remaining = game.inventory.items_in(&root).unwrap();
                    assert_eq!(game.finish_build(&job), Err("construction material or tool is missing"));
                    assert_eq!(game.inventory.items_in(&root).unwrap(), remaining);
                    assert!(game.object_rows(at).is_empty());
                    if id != 6 {
                        game.inventory.remove_item(&root, id).unwrap();
                    }
                    game.inventory.insert_item(&root, original).unwrap();
                }
            }
            game.finish_build(&job)
                .unwrap_or_else(|error| panic!("{recipe}: {error}"));
            assert!(game.aperture_is_barricaded((10640, 10265, 0), false));
            assert_eq!(game.object_rows(at)[0].health, health);
            assert!(game.check_build(&job).is_err());
            let items = game.inventory.items_in(&root).unwrap();
            let tool = items.iter().find(|item| item.id() == 1).unwrap();
            assert_eq!(tool.base_fields().unwrap().uses, Some(uses));

            let window = (10640, 10265, 0);
            let index = (0..game.site(window).unwrap().sprites.len())
                .find(|&index| {
                    matches!(
                        game.inventory.object_class_at(window.0, window.1, window.2, index as i16),
                        Some(ObjectClass::Window(_))
                    )
                })
                .unwrap();
            let bat = game.inventory.catalog().lookup("Base.BaseballBat").unwrap();
            let item = game.inventory.build_item(bat, 123).unwrap();
            game.inventory.insert_item(&root, item).unwrap();
            assert!(game.hit_built_structure(1, 123, window, index as i32, 1));
            assert_eq!(game.object_rows(at)[0].health, health - 25);
            assert!(nec_game::object_state::window_sync_of(
                game.inventory.store(), window, index as i16
            ).is_none());

            let knife = game.inventory.catalog().lookup("Base.HuntingKnife").unwrap();
            let item = game.inventory.build_item(knife, 124).unwrap();
            game.inventory.insert_item(&root, item).unwrap();
            assert!(game.hit_built_structure(1, 124, window, index as i32, 1));
            let transparent = recipe == "BarricadeMetalBar";
            let glass_health = if transparent { 45 } else { 50 };
            assert_eq!(game.object_rows(at)[0].health, health - if transparent { 25 } else { 30 });
            let ObjectClass::Window(tile) = game.inventory
                .object_class_at(window.0, window.1, window.2, index as i16).unwrap()
                else { panic!("expected authored window") };
            assert_eq!(game.authored_window_state(window, index as i16, tile.perma_locked).health, glass_health);

            let barricade_index = game.site(at).unwrap().dynamic_index(0) as i32;
            game.outbox.clear();
            let before = game.object_rows(at)[0].health;
            assert!(game.hit_barricade(1, at, barricade_index, 0));
            assert_eq!(game.object_rows(at)[0].health, before);
            assert!(game.outbox.iter().any(|m| m.kind == PacketType::SyncIsoObject
                && m.payload[15] == nec_proto::map_object::CLASS_BARRICADE
                && m.payload[21..25] == before.to_be_bytes()));
            assert!(game.outbox.iter().any(|m| m.kind == PacketType::PlayWorldSound
                && &m.payload[11..28] == b"HitBarricadeMetal"));
            if !transparent {
                assert!(game.damage_topology(at, barricade_index, before - 2504));
                game.outbox.clear();
                assert!(game.damage_topology_from_zombie(at, barricade_index));
                assert_eq!(game.object_rows(at)[0].health, 2496);
                assert!(game.outbox.iter().any(|m| m.kind == PacketType::ObjectChange));
                game.outbox.clear();
                assert!(game.damage_topology_from_zombie(at, barricade_index));
                assert!(!game.outbox.iter().any(|m| m.kind == PacketType::ObjectChange));
            }
            game.outbox.clear();
            assert!(game.hit_barricade(1, at, barricade_index, health));
            let zero = game.outbox.iter().position(|m| m.kind == PacketType::SyncIsoObject
                && m.payload[21..] == [0; 28]).unwrap();
            let removed = game.outbox.iter().position(|m| m.kind == PacketType::RemoveItemFromSquare).unwrap();
            assert!(zero < removed);
            assert!(game.outbox.iter().any(|m| m.kind == PacketType::PlayWorldSound
                && &m.payload[11..m.payload.len()-4] == b"BreakBarricadeMetal"));
            assert!(game.hit_built_structure(1, 123, window, index as i32, 1));
            let state = |game: &Game| {
                nec_game::object_state::window_sync_of(
                    game.inventory.store(), window, index as i16
                ).unwrap()
            };
            assert_eq!(state(&game).health, glass_health - 25);
            assert!(!state(&game).destroyed);
            assert!(game.hit_built_structure(1, 123, window, index as i32, 1));
            assert_eq!(state(&game).health, 0);
            assert!(state(&game).destroyed);
            assert!(!state(&game).glass_removed);
        }
    }
}
