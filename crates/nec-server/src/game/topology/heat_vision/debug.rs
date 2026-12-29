//! ServerLOSPacket prints cached visibility and a separate zero-window-range ray.
use super::{trace_sight, At, Game, Square, NORTH, WEST};
use nec_proto::Reader;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Line {
    Clear,
    ClearThroughWindow,
    ClearThroughOpenDoor,
    ClearThroughClosedDoor,
    Blocked,
}

fn diagnostic_line(
    source: At,
    player: At,
    mut square: impl FnMut(At) -> Option<Square>,
) -> (bool, Line) {
    let mut result = Line::Clear;
    let visible = trace_sight(source, player, &mut square, |from, to, step, lookup| {
        if from.2 != to.2 || result == Line::Blocked {
            return;
        }
        let Some(a) = lookup(from) else { return };
        for (dx, dy, edge) in [(to.0 - from.0, 0, WEST), (0, to.1 - from.1, NORTH)] {
            if dx == 0 && dy == 0 {
                continue;
            }
            let Some(b) = lookup((from.0 + dx, from.1 + dy, from.2)) else {
                continue;
            };
            let owner = if dx + dy < 0 { a } else { b };
            if owner.window[edge] {
                // LosUtil.lineClear(..., false, 0) allows the first step only.
                if step > 0 {
                    result = Line::Blocked;
                    return;
                }
                if matches!(result, Line::Clear | Line::ClearThroughOpenDoor) {
                    result = Line::ClearThroughWindow;
                }
            } else if owner.closed[edge]
                && matches!(result, Line::Clear | Line::ClearThroughOpenDoor)
            {
                result = Line::ClearThroughClosedDoor;
            } else if owner.open_door[edge] && result == Line::Clear {
                result = Line::ClearThroughOpenDoor;
            }
        }
    });
    let in_cache = (-48..48).contains(&(source.0 - player.0))
        && (-48..48).contains(&(source.1 - player.1))
        && (-8..8).contains(&(source.2 - player.2));
    (
        visible && in_cache,
        if visible { result } else { Line::Blocked },
    )
}

impl Game {
    pub(crate) fn server_los_report(&self, actor: i16, payload: &[u8]) -> Option<String> {
        if !self.has_capability(actor, "ConnectWithDebug") || self.slots.get(&actor) != Some(&0) {
            return None;
        }
        let mut r = Reader::new(payload);
        r.u8().ok()?; // stock accepts any subtype
        let at = (r.i32().ok()?, r.i32().ok()?, r.i32().ok()?);
        r.finish().ok()?;
        let &(px, py, pz) = self.positions.get(&actor)?;
        let player = (px.floor() as i32, py.floor() as i32, pz.floor() as i32);
        let (x, y, z) = at;
        // Do not load distant terrain on behalf of debugging requests.
        if !(-32..=31).contains(&z) || !self.server_cell_loaded(x, y) || self.site(at).is_none() {
            return None;
        }
        let (visible, line) = diagnostic_line(at, player, self.vision_square_cache());
        Some(format!(
            "LOS: isCouldSee({x},{y},{z}) = {visible} LosUtil = {line:?}"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn server_los_distinguishes_cached_visibility_from_the_debug_ray() {
        let ray = |x: i32, door: Square| {
            diagnostic_line((0, 0, 0), (x, 0, 0), |at| {
                Some(if at.0 == 1 { door } else { Square::default() })
            })
        };
        let mut tile = Square::default();
        assert_eq!(ray(2, tile), (true, Line::Clear));
        tile.window[WEST] = true;
        assert_eq!(ray(2, tile), (true, Line::ClearThroughWindow));
        assert_eq!(
            diagnostic_line((2, 0, 0), (0, 0, 0), |at| Some(if at.0 == 1 {
                tile
            } else {
                Square::default()
            })),
            (true, Line::Blocked)
        );
        tile.window[WEST] = false;
        tile.open_door[WEST] = true;
        assert_eq!(ray(1, tile), (true, Line::ClearThroughOpenDoor));
        tile.open_door[WEST] = false;
        tile.closed[WEST] = true;
        assert_eq!(ray(1, tile), (true, Line::ClearThroughClosedDoor));
        tile.sight_closed[WEST] = true;
        assert_eq!(ray(1, tile), (false, Line::Blocked));
        for (x, expected) in [(-49, false), (-48, true), (47, true), (48, false)] {
            assert_eq!(
                diagnostic_line((x, 0, 0), (0, 0, 0), |_| Some(Square::default())),
                (expected, Line::Clear)
            );
        }
    }
}
