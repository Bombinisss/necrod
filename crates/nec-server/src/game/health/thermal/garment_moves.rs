use super::{armor, Game, WetDry};
use nec_game::{
    inventory::{ItemCatalog, Move, Reject},
    thermal::loose_clothing,
};
use nec_proto::{inventory::ContainerId, item::ItemRecord};

impl Game {
    pub(in crate::game) fn garment_move_update(
        &self,
        player: i16,
    ) -> impl FnMut(&Move, &mut ItemRecord, &ItemCatalog, Option<[i32; 3]>) -> Result<(), Reject> + use<>
    {
        let world_hour = self.world_age as f32;
        let rain = self.thermal_weather().rain;
        let map = self.map.clone();
        let hands = self.hands.get(&player).copied().unwrap_or((-1, -1));
        let worn = self.worn_garments.get(&player).cloned().unwrap_or_default();
        let owner_square = self
            .positions
            .get(&player)
            .map(|&(x, y, z)| [x.floor() as i32, y.floor() as i32, z.floor() as i32]);

        let lookup = move |[x, y, z]: [i32; 3]| {
            let chunk = map.as_ref()?.chunk(x.div_euclid(8), y.div_euclid(8))?;
            chunk.squares.into_iter().find_map(|square| {
                (i32::from(square.x) == x.rem_euclid(8)
                    && i32::from(square.y) == y.rem_euclid(8)
                    && square.z == z)
                    .then_some(square.room.is_some())
            })
        };
        let exposed = move |at| match lookup(at) {
            Some(true) => WetDry::Dryer,
            Some(false) => rain.map_or(WetDry::Dryer, WetDry::Wetter),
            None => WetDry::Unknown,
        };
        let owner = ContainerId::PlayerInventory { player };
        move |entry, record, catalog, floor| {
            let Some(info) = catalog.info(record.registry_id()) else {
                return Ok(());
            };
            let script = &info.script;
            let Some(mut tail) = armor::clothing(record, script) else {
                return Ok(());
            };
            let id = record.id();
            let equipped = entry.source == owner
                && (id == hands.0 || id == hands.1 || worn.iter().any(|worn| worn.item_id == id));
            if !equipped {
                let source = if let Some(at) = floor {
                    exposed(at)
                } else {
                    match &entry.source {
                        ContainerId::DeadBody { x, y, z, .. } => exposed([*x, *y, i32::from(*z)]),
                        ContainerId::PlayerInventory { .. } if owner_square.is_none() => {
                            WetDry::Unknown
                        }
                        _ => WetDry::Dryer,
                    }
                };
                let breaks = loose_clothing::update(
                    &mut tail,
                    world_hour,
                    source,
                    false,
                    !script.blood_location.is_empty(),
                    script.tags.iter().any(|tag| tag == "base:breakwhenwet"),
                );
                if breaks {
                    record
                        .set_condition(0)
                        .ok_or(Reject::Unsupported("invalid soaked clothing".into()))?;
                }
            }
            if entry.source != entry.destination {
                tail.last_wetness_update = Some(world_hour);
            }
            record
                .set_clothing_tail(&tail)
                .ok_or(Reject::Unsupported("invalid clothing wetness".into()))?;
            Ok(())
        }
    }
}
