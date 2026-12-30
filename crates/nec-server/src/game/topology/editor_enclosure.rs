//! Native debugScenario.addEnclosure. See 42.23 DebugAddEnclosure.lua.
use super::{
    editor, floors::Floor, put_i32, put_utf, At, Form, Game, Object, ObjectBody, PacketType,
    StoreWrite,
};
use nec_proto::classes::{LuaTable, LuaValue};
use std::collections::BTreeMap;

const NORTH: &str = "carpentry_02_41";
const WEST: &str = "carpentry_02_40";
const POST: &str = "walls_exterior_wooden_01_27";

// Stock uses ISSimpleFurniture:new("Fence", sprite, sprite) as the Lua
// table, not a crafted fence recipe. Both axes have getNorth() == false.
// The sprite carries the edge for collision. Keep that axis on the server
// so animal movement cannot walk through the north/south sides.
pub(super) fn fence_body(row: &Object) -> ObjectBody {
    use LuaValue::{Bool, Num, Str, Table};
    let sprite = if matches!(row.form, Form::Outdoor { north: true, .. }) {
        NORTH
    } else {
        WEST
    };
    let mut tab = LuaTable::default();
    for (key, value) in [
        ("nSprite", Num(1.)),
        ("isLeftDown", Bool(false)),
        ("canBeBuild", Bool(false)),
        ("build", Bool(false)),
        ("north", Bool(false)),
        ("south", Bool(false)),
        ("east", Bool(false)),
        ("west", Bool(false)),
        ("dragNilAfterPlace", Bool(false)),
        ("isWallLike", Bool(false)),
        ("isCorner", Bool(false)),
        ("canBeAlwaysPlaced", Bool(true)),
        ("isContainer", Bool(false)),
        ("canPassThrough", Bool(false)),
        ("canBarricade", Bool(false)),
        ("thumpDmg", Num(8.)),
        ("isDoor", Bool(false)),
        ("isDoorFrame", Bool(false)),
        ("crossSpeed", Num(1.)),
        ("blockAllTheSquare", Bool(true)),
        ("dismantable", Bool(true)),
        ("canBePlastered", Bool(false)),
        ("hoppable", Bool(false)),
        ("isThumpable", Bool(true)),
        ("isFloor", Bool(false)),
        ("modData", Table(LuaTable::default())),
        ("sprite", Str(sprite.into())),
        ("chosenSprite", Str(sprite.into())),
        ("northSprite", Str(sprite.into())),
        ("name", Str("Fence".into())),
        ("buildLow", Bool(true)),
    ] {
        tab.0.push((Str(key.into()), value));
    }
    let mut flags = 0x40_0120_0020_u64;
    if row.health != 500 {
        flags |= 16;
    }
    let mut body = flags.to_be_bytes().to_vec();
    if row.health != 500 {
        put_i32(&mut body, row.health);
    }
    put_i32(&mut body, row.sprite);
    tab.write(&mut body);
    put_utf(&mut body, "ZombieThumpGeneric");
    ObjectBody::Custom {
        class: 18,
        special: false,
        header: 32,
        body,
    }
}

impl Game {
    pub(in crate::game) fn build_debug_enclosure(
        &mut self,
        actor: i16,
        x: i32,
        y: i32,
        zone: StoreWrite,
    ) -> Option<()> {
        let map = self.map.clone()?;
        let tiles = map.tiles();
        let mut writes = vec![zone];
        let mut floors = Vec::new();
        let mut planned: BTreeMap<At, Vec<&str>> = BTreeMap::new();
        // Reject an occupied upper floor rather than replacing an existing
        // building, and check the whole designation, not only the fence.
        for i in x - 10..=x + 10 {
            for j in y - 10..=y + 10 {
                if !self.house_interaction_allowed(actor, i, j) {
                    return None;
                }
            }
        }
        let deck = tiles.sprite_id("carpentry_02_56")?;
        for i in x - 9..=x - 4 {
            for j in y - 9..=y - 4 {
                if (i == x - 9 || i == x - 4) && (j == y - 9 || j == y - 4) {
                    planned.entry((i, j, 0)).or_default().push(POST);
                }
                let at = (i, j, 1);
                if self.site(at).is_some_and(|sq| !sq.sprites.is_empty())
                    || !self.object_rows(at).is_empty()
                    || self.topology.floors.contains_key(&at)
                {
                    return None;
                }
                let floor = Floor::deck(deck);
                writes.push(Self::floor_record(at, &floor).ok()?);
                floors.push((at, floor));
            }
        }
        for d in -10..10 {
            for sign in [-10, 10] {
                planned.entry((x + d, y + sign, 0)).or_default().push(NORTH);
                planned.entry((x + sign, y + d, 0)).or_default().push(WEST);
            }
        }
        let mut changes = Vec::new();
        let mut added = Vec::new();
        let mut next = self.topology.next;
        for (at, parts) in planned {
            let site = self.site(at)?;
            let mut rows = self.objects_on_site(at);
            for name in parts {
                let sprite = tiles.sprite_id(name)?;
                if site.sprites.contains(&sprite) || rows.iter().any(|r| r.sprite == sprite) {
                    return None;
                }
                next = next.checked_add(1)?;
                let row = if name == POST {
                    editor::plain(next, sprite, name.into())
                } else {
                    Object {
                        id: next,
                        sprite,
                        name: "EnclosureFence".into(),
                        health: 500,
                        max_health: 500,
                        form: Form::Outdoor {
                            furniture: None,
                            style: String::new(),
                            north: name == NORTH,
                            blocks_placement: false,
                            can_pass_through: true,
                            hoppable: true,
                            thumpable: true,
                            materials: Default::default(),
                        },
                    }
                };
                added.push((at, site.dynamic_index(rows.len()), row.clone()));
                rows.push(row);
            }
            changes.push((at, rows));
        }
        self.commit_topologies(changes, &[], writes).ok()?;
        for (at, floor) in floors {
            let payload = floor.body().to_remote(floor.sprite, at, 0);
            self.install_floor(at, floor);
            self.announce_m8_square(at, PacketType::AddItemToMap, payload);
        }
        for (at, index, row) in added {
            self.tell_topology_added(at, index, &row);
        }
        Some(())
    }
}
