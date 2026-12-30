//! ISMoveableSpriteProps.repairObject for single player-built objects.
//! Enabling Moveable Cheat bypasses the parts gate, but repairObjectInternal
//! still consumes complete stacks before the guaranteed repair.
use super::*;

#[derive(Default)]
pub(super) struct Parts(HashMap<String, Vec<Part>>);

#[derive(Clone, Debug)]
struct Part {
    name: String,
    amount: usize,
    required: bool,
    threshold: f64,
}

impl Parts {
    pub(super) fn load(media: &Path) -> io::Result<Self> {
        let path = media.join("lua/shared/Moveables/ISMoveableDefinitions.lua");
        let text = std::fs::read_to_string(path)?;
        let mut parts = Self::default();
        for (i, line) in text.lines().enumerate() {
            // These declarations in 42.23 have only literal arguments.
            let Some(call) = line
                .trim()
                .strip_prefix("moveableDefinitions.addRepairItem(")
            else {
                continue;
            };
            let invalid = || {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid repair item declaration on line {}", i + 1),
                )
            };
            let args = call
                .split_once(')')
                .ok_or_else(invalid)?
                .0
                .split(',')
                .map(|v| v.trim().trim_matches('"'))
                .collect::<Vec<_>>();
            if !(4..=5).contains(&args.len()) {
                return Err(invalid());
            }
            parts.0.entry(args[0].to_owned()).or_default().push(Part {
                name: args[1].to_owned(),
                amount: args[2].parse().map_err(|_| invalid())?,
                required: args[3].parse().map_err(|_| invalid())?,
                threshold: args.get(4).unwrap_or(&"0").parse().map_err(|_| invalid())?,
            });
        }
        Ok(parts)
    }

    fn for_damage(&self, materials: &[String], damage: f64) -> Vec<Part> {
        let mut parts: Vec<Part> = Vec::new();
        for material in materials {
            for part in self.0.get(material).into_iter().flatten() {
                if damage < part.threshold {
                    continue;
                }
                let amount = (part.amount as f64 * damage).max(1.0) as usize;
                if let Some(old) = parts
                    .iter_mut()
                    .find(|p| p.name == part.name && p.required == part.required)
                {
                    old.amount += amount;
                } else {
                    parts.push(Part {
                        amount,
                        ..part.clone()
                    });
                }
            }
        }
        parts
    }
}

impl Game {
    pub(super) fn check_moveable_repair(
        &mut self,
        actor: i16,
        job: &EditJob,
    ) -> Result<(), &'static str> {
        if !self.player_movables_cheat(actor) {
            return Err("moveable repair power required");
        }
        self.check_moveable_cursor_access(actor, job.at)?;
        let (_, row) = self
            .dynamic_object(job.at, i32::from(job.index))
            .filter(|(_, row)| row.id == job.durable)
            .ok_or("repair object changed")?;
        if !matches!(row.form, Form::Thumpable { .. })
            || row.health <= 0
            || row.max_health <= 0
            || !self.topology.recipes.get(&row.name).is_some_and(|recipe| {
                matches!(
                    recipe.kind,
                    Kind::Frame | Kind::Wall | Kind::Window | Kind::Door | Kind::Container
                ) && recipe.footprint.is_empty()
            })
        {
            return Err("unsupported repair object");
        }
        let materials = self
            .map
            .as_ref()
            .ok_or("world unavailable")?
            .tiles()
            .scrap_materials(row.sprite);
        if materials.is_empty() || !self.topology.repairs.0.contains_key(&materials[0]) {
            return Err("missing repair definition");
        }
        Ok(())
    }

    fn repair_edits(
        &mut self,
        actor: i16,
        parts: Vec<Part>,
    ) -> Result<Vec<ItemEdit>, &'static str> {
        let mut containers = vec![ContainerId::PlayerInventory { player: actor }];
        let mut seen = HashSet::new();
        let mut owned: HashMap<i16, Vec<_>> = HashMap::new();
        let mut index = 0;
        while index < containers.len() {
            let container = containers[index].clone();
            index += 1;
            for item in self
                .inventory
                .items_in(&container)
                .map_err(|_| "missing repair inventory")?
            {
                if !seen.insert(item.id()) {
                    return Err("ambiguous repair item");
                }
                if self
                    .inventory
                    .catalog()
                    .info(item.registry_id())
                    .is_some_and(|i| i.script.kind == "container")
                    && item.bag().is_some()
                {
                    containers.push(ContainerId::InventoryContainer {
                        player: actor,
                        world_item_id: item.id(),
                    });
                }
                owned
                    .entry(item.registry_id())
                    .or_default()
                    .push((container.clone(), item.id()));
            }
        }
        let mut edits = Vec::new();
        let mut optional = false;
        for part in parts {
            if optional && !part.required {
                continue;
            }
            let Some(registry) = self.inventory.catalog().lookup(&part.name) else {
                continue;
            };
            let Some(items) = owned.get_mut(&registry) else {
                continue;
            };
            // Partial stacks remain untouched, including required parts.
            if items.len() < part.amount {
                continue;
            }
            optional |= !part.required;
            edits.extend(items.drain(..part.amount).map(|(container, id)| ItemEdit {
                container,
                remove: Some(id),
                insert: None,
            }));
        }
        Ok(edits)
    }

    pub(super) fn finish_moveable_repair(
        &mut self,
        actor: i16,
        job: &EditJob,
        mut rows: Vec<Object>,
        local: usize,
    ) -> Result<(), &'static str> {
        let row = &mut rows[local];
        let materials = self
            .map
            .as_ref()
            .ok_or("world unavailable")?
            .tiles()
            .scrap_materials(row.sprite);
        let damage = 1.0 - f64::from(row.health) / f64::from(row.max_health);
        let parts = self.topology.repairs.for_damage(materials, damage);
        let edits = self.repair_edits(actor, parts)?;
        let hands = self.hands_after_edits(actor, &edits);
        let mut writes = Vec::new();
        if self.hands.get(&actor).copied().unwrap_or((-1, -1)) != hands {
            let body = self.bodies.get(&actor).ok_or("missing builder")?;
            writes.push(
                self.profile_write_with_hands(actor, body, hands)
                    .ok_or("missing builder profile")?,
            );
        }
        if row.health != row.max_health || !edits.is_empty() {
            row.health = row.max_health;
            self.commit_topology(job.at, rows, &edits, writes)?;
            self.publish_edited_hands(actor, hands);
            self.publish_item_edits(actor, edits);
            self.sync_carry_change(actor);
        }
        self.tell_thumpable_state(job.at, job.index, -1);
        Ok(())
    }
}
