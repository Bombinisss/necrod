use super::*;

// IsoBuilding.setToxic is a last-writer flag, independent of the union
// of powered tiles. On cold load it stays clear until the next update.
impl Game {
    pub(in crate::game) fn update_generator_exhaust(&mut self, at: At, active: bool) {
        let Some(world) = &self.map else { return };
        let Some(building) = world.building_id_at(at.0, at.1, at.2) else {
            return;
        };
        let Some((x0, y0, x1, y1)) = world.building_bounds_at(at.0, at.1, at.2) else {
            return;
        };
        if self.generator_consumer_exterior(at) {
            return;
        }
        if active {
            self.toxic_buildings.insert(building);
        } else {
            self.toxic_buildings.remove(&building);
        }
        // World bounds are inclusive. Stock uses the full width and height.
        let mut bytes = Vec::with_capacity(9);
        put_i32(&mut bytes, x0 + (x1 - x0 + 1) / 2);
        put_i32(&mut bytes, y0 + (y1 - y0 + 1) / 2);
        bytes.push(active.into());
        self.push(Target::Near, PacketType::ToxicBuilding, bytes);
    }

    pub(in crate::game) fn exposed_to_generator(&self, player: i16) -> bool {
        if self.toxic_buildings.is_empty() {
            return false;
        }
        let Some(&(x, y, z)) = self.positions.get(&player) else {
            return false;
        };
        self.map
            .as_ref()
            .and_then(|world| {
                world.building_id_at(x.floor() as i32, y.floor() as i32, z.floor() as i32)
            })
            .is_some_and(|id| self.toxic_buildings.contains(&id))
    }
}
