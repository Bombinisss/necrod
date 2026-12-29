//! Vehicle portion of LineClearCollideMain for short, ground-level feeding paths.
use super::{Game, Live, Script};

type Point = [f32; 2];
type Quad = [Point; 4];
const RADIUS: f32 = 0.15;

fn edges(q: &Quad) -> impl Iterator<Item = (Point, Point)> + '_ {
    (0..4).map(|i| (q[i], q[(i + 1) % 4]))
}

fn contains(q: &Quad, [x, y]: Point) -> bool {
    let mut winding = 0;
    for ([ax, ay], [bx, by]) in edges(q) {
        let side = (bx - ax) * (y - ay) - (x - ax) * (by - ay);
        if ay <= y && by > y && side > 0.0 {
            winding += 1;
        } else if ay > y && by <= y && side < 0.0 {
            winding -= 1;
        }
    }
    winding != 0
}

fn crosses([ax, ay]: Point, [bx, by]: Point, [cx, cy]: Point, [dx, dy]: Point) -> bool {
    let det = (dy - cy) * (bx - ax) - (dx - cx) * (by - ay);
    if det == 0.0 {
        return false;
    }
    let u = ((dx - cx) * (ay - cy) - (dy - cy) * (ax - cx)) / det;
    let v = ((bx - ax) * (ay - cy) - (by - ay) * (ax - cx)) / det;
    (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v)
}

struct Sweep {
    quad: Quad,
    end: Point,
}

impl Sweep {
    fn new([x, y]: Point, [tx, ty]: Point) -> Self {
        // All three candidates are exactly half a tile from the body.
        let nx = (ty - y) * 2.0 * RADIUS;
        let ny = (x - tx) * 2.0 * RADIUS;
        Self {
            quad: [
                [x + nx, y + ny],
                [tx + nx, ty + ny],
                [tx - nx, ty - ny],
                [x - nx, y - ny],
            ],
            end: [tx, ty],
        }
    }

    fn intersects(&self, vehicle: &Quad) -> bool {
        // Stock tests strict overlap of integer bounds before edge contact.
        for axis in 0..2 {
            let lo = self
                .quad
                .iter()
                .map(|p| p[axis])
                .fold(f32::INFINITY, f32::min)
                .floor();
            let hi = self
                .quad
                .iter()
                .map(|p| p[axis])
                .fold(f32::NEG_INFINITY, f32::max)
                .ceil();
            if vehicle.iter().all(|p| p[axis] <= lo) || vehicle.iter().all(|p| p[axis] >= hi) {
                return false;
            }
        }
        edges(&self.quad).any(|(a, b)| edges(vehicle).any(|(c, d)| crosses(a, b, c, d)))
    }
}

impl Live {
    fn blocks_sweep(&self, script: &Script, sweep: &Sweep, garage: bool) -> bool {
        let margin = if garage { -RADIUS } else { RADIUS };
        self.footprint(script, [0.0; 2], margin)
            .is_some_and(|q| contains(&q, sweep.end))
            || self
                .footprint(script, [0.0; 2], 0.0)
                .is_some_and(|q| sweep.intersects(&q))
    }
}

impl Game {
    pub(in crate::game) fn vehicle_blocks_feeding_path(&self, body: Point, end: Point) -> bool {
        let sweep = Sweep::new(body, end);
        // canStandAtOld's chunk window also covers the shorter edge sweep.
        let [cols, rows] =
            end.map(|v| ((v.floor() as i32 - 4) / 8 - 1)..(((v + 4.0) / 8.0).ceil() as i32 + 1));
        self.vehicles.live.values().any(|car| {
            let [x, y, z] = car.tile();
            let (cx, cy) = car.chunk();
            if z != 0 || !cols.contains(&cx) || !rows.contains(&cy) {
                return false;
            }
            let Some(script) = self.vehicles.content.scripts.get(&car.saved.script) else {
                return false;
            };
            let garage = self
                .site((x, y, z))
                .and_then(|s| s.room)
                .is_some_and(|room| room.contains("garagestorage"));
            car.blocks_sweep(script, &sweep, garage)
        })
    }
}

#[test]
fn feeding_uses_vehicle_edges_instead_of_whole_tiles() {
    let mut game = super::tests::game();
    game.player_ready(1, (11.5, 10.5, 0.0));
    game.vehicle_chunk(1, 1, 1);
    game.tick_vehicles();
    let content = std::sync::Arc::get_mut(&mut game.vehicles.content).unwrap();
    content.scripts.get_mut("Base.CarNormal").unwrap().extents = [2., 1., 4.];
    game.vehicles.live.retain(|&id, _| id == 1);
    let car = game.vehicles.live.get_mut(&1).unwrap();
    car.physics.quaternion = [0., 0., 0., 1.];
    car.saved.position = [11.8, 10., 0.];
    assert!(game.vehicle_intersects_square((10, 10, 0)));
    assert!(!game.vehicle_blocks_feeding_path([10., 10.], [10.5, 10.]));
    // The destination is outside the expanded vehicle but the path exits it.
    game.vehicles.live.get_mut(&1).unwrap().saved.position = [9.25, 10., 0.];
    assert!(game.vehicle_blocks_feeding_path([10., 10.], [10.5, 10.]));
    // Only the destination margin reaches the vehicle.
    game.vehicles.live.get_mut(&1).unwrap().saved.position = [11.6, 10., 0.];
    assert!(game.vehicle_blocks_feeding_path([10., 10.], [10.5, 10.]));
    game.vehicles.live.get_mut(&1).unwrap().saved.position[2] = 1.;
    assert!(!game.vehicle_blocks_feeding_path([10., 10.], [10.5, 10.]));

    // Same 0.1-tile gap at the farm's authored indoor parking stall.
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    game.set_world(std::sync::Arc::new(
        nec_game::WorldMap::open(&media, "Muldraugh, KY").unwrap(),
    ));
    game.vehicles.live.get_mut(&1).unwrap().saved.position = [10492.6, 10077., 0.];
    assert_eq!(
        game.site((10492, 10077, 0)).unwrap().room.as_deref(),
        Some("garagestorage")
    );
    assert!(!game.vehicle_blocks_feeding_path([10491., 10077.], [10491.5, 10077.]));
}

#[test]
fn feeding_sweeps_match_stock_vehicle_geometry() {
    let mut game = super::tests::game();
    game.player_ready(1, (11.5, 10.5, 0.0));
    game.vehicle_chunk(1, 1, 1);
    game.tick_vehicles();
    let car = game.vehicles.live.get_mut(&1).unwrap();
    let script = Script {
        extents: [2., 1., 4.],
        ..Default::default()
    };
    // Stock VehiclePoly.containsPoint and LineClearCollideMain.polyVehicleIntersect.
    // 49x49 translations at 1/8 tile spacing, hashed in x-major order.
    let cases: [(bool, bool, usize, usize, u64); 12] = [
        (false, false, 0, 735, 0x0c95e3bf4cc523a1),
        (false, false, 1, 735, 0x512ddd67acac9461),
        (false, false, 2, 703, 0xfeaedbece916b5a1),
        (false, true, 0, 671, 0x9052e8eda721a5a1),
        (false, true, 1, 671, 0x5a2602609adc1261),
        (false, true, 2, 671, 0x9c2c8d6c052019a1),
        (true, false, 0, 753, 0xededdff00608b29f),
        (true, false, 1, 755, 0x84bb98adbbec123f),
        (true, false, 2, 760, 0xb9c914e55c2fb1c0),
        (true, true, 0, 722, 0x58b6464efc215720),
        (true, true, 1, 717, 0x4cec65e9b4a169df),
        (true, true, 2, 717, 0xf2ae9332d00ffb41),
    ];
    for (diagonal, garage, dir, count, hash) in cases {
        car.physics.quaternion = if diagonal {
            [0., 1., 0., 2.]
        } else {
            [0., 0., 0., 1.]
        };
        let end = [[-0.5, 0.], [0.5, 0.], [0., -0.5]][dir];
        let sweep = Sweep::new([0., 0.], end);
        let mut hits = 0;
        let mut digest = 0u64;
        for i in -24..=24 {
            for j in -24..=24 {
                car.saved.position = [i as f32 / 8., j as f32 / 8., 0.];
                let hit = car.blocks_sweep(&script, &sweep, garage);
                hits += usize::from(hit);
                digest = digest.wrapping_mul(31).wrapping_add(u64::from(hit));
            }
        }
        assert_eq!(
            (hits, digest),
            (count, hash),
            "diagonal={diagonal} garage={garage} dir={dir}"
        );
    }
}
