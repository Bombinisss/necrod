//! Who simulates a zombie (`docs/M5-ZOMBIES.md` section 2).
//!
//! Every real zombie is simulated by exactly one client, and the server decides which.
//! This is the whole policy as **pure functions**: a zombie, the connections and their
//! players go in, the owner comes out. Nothing here knows about packets or time; the
//! caller passes `now`.
//!
//! The two range predicates are **not the same test** (6 of the spec):
//!
//! - *per player*: relevant when `|px - x| <= range * 8` **and** `|py - y| <= range * 8`
//!   (a Chebyshev box in squares), and the distance it returns is Euclidean, or
//!   infinity outside the box. "In range" is a square, "closer" is a circle.
//! - *per connection* (`RelevantTo`): true when any of the connection's players is within
//!   `radius` squares in both axes, with `radius` already in squares.
//!
//! `relevantRange` is a byte per connection (the client's grid width `/ 2 + 2`); the
//! per-player test uses `relevantRange - 2` as its `range`, and the final range check
//! uses `(relevantRange - 2) * 10` squares as its radius.

/// A connection's identity: the online id of its (first) player.
pub type ConnId = i16;

/// 2 seconds between ownership changes of one zombie (`lastChangeOwner`).
pub const THROTTLE_MS: u64 = 2_000;

/// A candidate replaces the owner only when the owner's distance is greater than the
/// candidate's times this.
pub const HYSTERESIS: f32 = 1.618_034;

/// The speed above which a passenger's zombies follow the vehicle's driver.
pub const VEHICLE_FOLLOW_SPEED: f32 = 2.0;

/// A player riding a vehicle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Riding {
    pub speed: f32,
    /// The connection of the vehicle's driver, if it has one.
    pub driver: Option<ConnId>,
    /// Whether this player *is* the driver.
    pub is_driver: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Player {
    pub x: f32,
    pub y: f32,
    pub dead: bool,
    /// For a **dead** player: the zombie its corpse is going to get up as.
    pub reanimated_corpse: Option<i16>,
    pub riding: Option<Riding>,
}

impl Player {
    pub fn alive_at(x: f32, y: f32) -> Self {
        Self {
            x,
            y,
            dead: false,
            reanimated_corpse: None,
            riding: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Connection {
    pub id: ConnId,
    /// The connection's `relevantRange` byte.
    pub relevant_range: u8,
    /// Fully connected and not in a delayed disconnect: the only kind that can own.
    pub fully_connected: bool,
    /// Up to four players.
    pub players: Vec<Player>,
}

impl Connection {
    /// A connected connection with one live player.
    pub fn at(id: ConnId, relevant_range: u8, x: f32, y: f32) -> Self {
        Self {
            id,
            relevant_range,
            fully_connected: true,
            players: vec![Player::alive_at(x, y)],
        }
    }

    /// `UdpConnection.RelevantTo(x, y, radius)`: any player within `radius` squares in
    /// both axes.
    pub fn relevant_to(&self, x: f32, y: f32, radius: f32) -> bool {
        self.players
            .iter()
            .any(|player| (player.x - x).abs() <= radius && (player.y - y).abs() <= radius)
    }

    /// The radius of the connection test, `(relevantRange - 2) * 10`.
    pub fn relevant_radius(&self) -> f32 {
        f32::from(self.relevant_range.saturating_sub(2)) * 10.0
    }

    /// Whether the connection is within the ownership and relay range of `(x, y)`.
    pub fn in_range_of(&self, x: f32, y: f32) -> bool {
        self.relevant_to(x, y, self.relevant_radius())
    }
}

/// `IsoPlayer.getRelevantAndDistance(x, y, range)`: Euclidean distance inside the
/// Chebyshev box `range * 8`, infinity outside it.
pub fn player_distance(player: &Player, x: f32, y: f32, range: u8) -> f32 {
    let reach = f32::from(range) * 8.0;
    let (dx, dy) = (player.x - x, player.y - y);
    if dx.abs() <= reach && dy.abs() <= reach {
        dx.hypot(dy)
    } else {
        f32::INFINITY
    }
}

/// The `range` the per-player test uses for a connection: `relevantRange - 2`.
fn player_range(connection: &Connection) -> u8 {
    connection.relevant_range.saturating_sub(2)
}

/// What the arbiter knows about one zombie.
#[derive(Debug, Clone, PartialEq)]
pub struct ZombieState {
    pub id: i16,
    pub x: f32,
    pub y: f32,
    pub owner: Option<ConnId>,
    /// When the owner last changed (`lastChangeOwner`, milliseconds).
    pub last_change_ms: u64,
    /// The `(connection, player index)` grappling it.
    pub grappled_by: Option<(ConnId, usize)>,
    /// The `(connection, player index)` it is targeting.
    pub target: Option<(ConnId, usize)>,
    /// A reanimated player: gets up from a dead player's corpse.
    pub reanimated_player: bool,
    /// Dedicated-server reaction state, independent of the client's realState.
    pub knocked_down: bool,
    pub use_physics_hit_reaction: bool,
    pub dead: bool,
    /// `realState == OnGround`.
    pub on_ground: bool,
}

impl ZombieState {
    pub fn new(id: i16, x: f32, y: f32) -> Self {
        Self {
            id,
            x,
            y,
            owner: None,
            last_change_ms: 0,
            grappled_by: None,
            target: None,
            reanimated_player: false,
            knocked_down: false,
            use_physics_hit_reaction: false,
            dead: false,
            on_ground: false,
        }
    }
}

fn find(connections: &[Connection], id: ConnId) -> Option<&Connection> {
    connections.iter().find(|connection| connection.id == id)
}

/// `NetworkZombieManager.updateAuth` for one zombie: the owner it should have.
///
/// Runs only when the zombie has no owner or `THROTTLE_MS` has passed since the last
/// change; otherwise the current owner stands. First match wins:
///
/// 1. a grappling player's connection (fully connected);
/// 2. the targeted player's connection, if the target is inside its per-player box
///    (no distance comparison);
/// 3. the nearest connection, with the owner as the baseline (excluded from the scan)
///    and a challenger replacing it only when the baseline is more than
///    [`HYSTERESIS`] times the challenger's distance;
/// 4. only when 3 left no connection, for a reanimated player, the connection with a
///    **dead** player whose corpse is this zombie;
/// 5. the chosen connection must pass the connection range test, or the owner is
///    cleared. **Only on the path through 3 and 4**: 1 and 2 return before it.
///
/// A chosen player riding a vehicle faster than [`VEHICLE_FOLLOW_SPEED`] as a
/// passenger hands the zombie to the driver's connection.
pub fn choose_owner(
    now_ms: u64,
    zombie: &ZombieState,
    connections: &[Connection],
) -> Option<ConnId> {
    if zombie.owner.is_some() && now_ms.saturating_sub(zombie.last_change_ms) < THROTTLE_MS {
        return zombie.owner;
    }
    let usable = |id: ConnId| find(connections, id).filter(|c| c.fully_connected);

    // 1. Grappled. **Returns at once**: the range check of rule 5 never applies to it,
    // so a grappler far away still gets the zombie.
    if let Some((id, _player)) = zombie.grappled_by {
        if usable(id).is_some() {
            return Some(id);
        }
    }
    // 2. Targeted. Also returns at once, with no distance comparison and no range check.
    if let Some((id, player)) = zombie.target {
        if let Some(connection) = usable(id) {
            let finite = connection.players.get(player).is_some_and(|p| {
                player_distance(p, zombie.x, zombie.y, player_range(connection)).is_finite()
            });
            if finite {
                return Some(id);
            }
        }
    }
    // The chosen connection and, when a player decided it, which player. From here on
    // is the path that falls through to step 3.
    // 3. Nearest, with hysteresis. The owner is the baseline and is not scanned.
    let chosen: Option<(ConnId, Option<usize>)> = {
        let owner = zombie.owner.and_then(usable);
        let mut distance = owner.map_or(f32::INFINITY, |connection| {
            connection
                .players
                .iter()
                .filter(|player| !player.dead)
                .map(|player| player_distance(player, zombie.x, zombie.y, player_range(connection)))
                .fold(f32::INFINITY, f32::min)
        });
        let mut candidate: Option<(ConnId, Option<usize>)> = owner.map(|c| (c.id, None));
        for connection in connections
            .iter()
            .filter(|c| c.fully_connected && Some(c.id) != zombie.owner)
        {
            for (index, player) in connection.players.iter().enumerate() {
                if player.dead {
                    continue;
                }
                let d = player_distance(player, zombie.x, zombie.y, player_range(connection));
                if d.is_finite() && distance > d * HYSTERESIS {
                    distance = d;
                    candidate = Some((connection.id, Some(index)));
                }
            }
        }
        let mut chosen = candidate;
        // 4. A reanimated player with nobody found: its own corpse's connection.
        if chosen.is_none() && zombie.reanimated_player {
            chosen = connections
                .iter()
                .filter(|c| c.fully_connected)
                .find(|c| {
                    c.players
                        .iter()
                        .any(|p| p.dead && p.reanimated_corpse == Some(zombie.id))
                })
                .map(|c| (c.id, None));
        }
        chosen
    };
    let (mut id, player) = chosen?;
    // A passenger's zombies follow the driver of a fast vehicle.
    if let Some(riding) = player
        .and_then(|index| find(connections, id).and_then(|c| c.players.get(index)))
        .and_then(|p| p.riding)
    {
        if !riding.is_driver && riding.speed > VEHICLE_FOLLOW_SPEED {
            if let Some(driver) = riding.driver.filter(|d| usable(*d).is_some()) {
                id = driver;
            }
        }
    }
    // 5. The range check, in raw squares: only for the fall-through branch.
    let connection = find(connections, id)?;
    connection.in_range_of(zombie.x, zombie.y).then_some(id)
}

/// What `moveZombie` does with a zombie once the arbiter has spoken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Move {
    /// The zombie's owner becomes this (and `None` clears it).
    Owner(Option<ConnId>),
    /// A dead zombie that never had an owner dies on the spot.
    Die,
}

/// Death is handled **before** ownership is applied (`moveZombie`): a dead zombie with no
/// owner dies at once; a dead one that has reached `OnGround` has its owner cleared;
/// any other dead zombie keeps its owner. Arbitration never resurrects one.
pub fn move_zombie(zombie: &ZombieState, decided: Option<ConnId>) -> Move {
    if zombie.dead {
        if zombie.owner.is_none() {
            return Move::Die;
        }
        if zombie.on_ground {
            return Move::Owner(None);
        }
        return Move::Owner(zombie.owner);
    }
    Move::Owner(decided)
}

/// `switchZombiesOwnershipEachUpdate` (only when there is more than one player): an
/// unowned zombie goes to the first connection, otherwise it moves to the next
/// connection in order. Round-robin debugging, and it skips everything above.
pub fn round_robin(zombie: &ZombieState, connections: &[Connection]) -> Option<ConnId> {
    let usable: Vec<&Connection> = connections.iter().filter(|c| c.fully_connected).collect();
    let first = usable.first()?;
    let Some(owner) = zombie.owner else {
        return Some(first.id);
    };
    let at = usable.iter().position(|c| c.id == owner);
    Some(match at {
        Some(index) => usable[(index + 1) % usable.len()].id,
        None => first.id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Grid width 20: `relevantRange = 20 / 2 + 2 = 12`, so the per-player box is
    /// `(12 - 2) * 8 = 80` squares and the connection radius is `(12 - 2) * 10 = 100`.
    const RANGE: u8 = 12;

    fn conn(id: ConnId, x: f32, y: f32) -> Connection {
        Connection::at(id, RANGE, x, y)
    }

    fn zombie_owned_by(owner: ConnId) -> ZombieState {
        let mut zombie = ZombieState::new(7, 0.0, 0.0);
        zombie.owner = Some(owner);
        zombie.last_change_ms = 0;
        zombie
    }

    const LATER: u64 = 10_000;

    #[test]
    fn the_per_player_test_is_a_box_with_a_euclidean_distance_and_the_connection_test_a_bigger_box()
    {
        let player = Player::alive_at(60.0, 60.0);
        // Inside the 80-square box on both axes: the distance is the hypotenuse.
        let d = player_distance(&player, 0.0, 0.0, 10);
        assert!((d - 60.0f32.hypot(60.0)).abs() < 1e-3);
        // Outside it on one axis only: infinite, whatever the other axis says.
        assert!(player_distance(&Player::alive_at(81.0, 0.0), 0.0, 0.0, 10).is_infinite());
        assert!(player_distance(&Player::alive_at(0.0, -81.0), 0.0, 0.0, 10).is_infinite());
        assert!(player_distance(&Player::alive_at(80.0, 80.0), 0.0, 0.0, 10).is_finite());
        // The corner of the box is farther than its edge: a square, then a circle.
        assert!(player_distance(&Player::alive_at(80.0, 80.0), 0.0, 0.0, 10) > 80.0);
        // The connection test: a 100-square box for the same connection.
        let connection = conn(1, 95.0, 95.0);
        assert!(connection.in_range_of(0.0, 0.0));
        assert!(!conn(1, 101.0, 0.0).in_range_of(0.0, 0.0));
        // A player who fails the player box can still pass the connection box.
        assert!(player_distance(&connection.players[0], 0.0, 0.0, 10).is_infinite());
    }

    #[test]
    fn an_unowned_zombie_goes_to_the_nearest_connection() {
        let zombie = ZombieState::new(7, 0.0, 0.0);
        let connections = [conn(1, 40.0, 0.0), conn(2, 20.0, 0.0), conn(3, 60.0, 0.0)];
        assert_eq!(choose_owner(0, &zombie, &connections), Some(2));
        // With nobody connected there is no owner.
        assert_eq!(choose_owner(0, &zombie, &[]), None);
    }

    #[test]
    fn a_challenger_must_be_closer_by_the_golden_ratio_not_marginally() {
        let zombie = zombie_owned_by(1);
        // The owner is 10 away. A challenger at 6.19 keeps 10 > 6.19 * 1.618034 false,
        // at 6.18 it is true: the floor is 10 / 1.618034 = 6.1803.
        let at = |d: f32| [conn(1, 10.0, 0.0), conn(2, 0.0, d)];
        assert_eq!(
            choose_owner(LATER, &zombie, &at(6.19)),
            Some(1),
            "marginal: stays"
        );
        assert_eq!(
            choose_owner(LATER, &zombie, &at(6.18)),
            Some(2),
            "past the ratio: moves"
        );
        // Much closer, and much farther.
        assert_eq!(choose_owner(LATER, &zombie, &at(1.0)), Some(2));
        assert_eq!(choose_owner(LATER, &zombie, &at(9.9)), Some(1));
        assert_eq!(HYSTERESIS, 1.618_034);
        // And the check is on the distance, not the box: 6.18 and 10 are both inside it.
    }

    #[test]
    fn without_hysteresis_two_players_would_flip_the_owner_every_pass() {
        // Two connections the zombie is equally between: whichever owns it keeps it.
        let mut zombie = zombie_owned_by(1);
        let connections = [conn(1, 10.0, 0.0), conn(2, -10.0, 0.0)];
        for step in 0..6 {
            let owner = choose_owner(LATER * (step + 1), &zombie, &connections);
            assert_eq!(owner, Some(1), "step {step}");
            zombie.owner = owner;
        }
        zombie.owner = Some(2);
        assert_eq!(choose_owner(LATER, &zombie, &connections), Some(2));
    }

    #[test]
    fn the_owner_is_the_baseline_and_is_not_scanned_so_its_nearest_player_counts() {
        // The owner has two players, 10 and 5 away. A challenger at 4 is 5 > 4 * 1.618
        // false, so the owner stays; had the baseline been its *first* player (10) it
        // would have moved.
        let zombie = zombie_owned_by(1);
        let mut owner = conn(1, 10.0, 0.0);
        owner.players.push(Player::alive_at(0.0, 5.0));
        let connections = [owner.clone(), conn(2, 0.0, -4.0)];
        assert_eq!(choose_owner(LATER, &zombie, &connections), Some(1));
        // Now a challenger at 3: 5 > 3 * 1.618 = 4.85, it moves.
        assert_eq!(
            choose_owner(LATER, &zombie, &[owner, conn(2, 0.0, -3.0)]),
            Some(2)
        );
    }

    #[test]
    fn a_dead_player_is_never_a_candidate() {
        let zombie = ZombieState::new(7, 0.0, 0.0);
        let mut dead = conn(1, 1.0, 0.0);
        dead.players[0].dead = true;
        assert_eq!(
            choose_owner(0, &zombie, &[dead, conn(2, 50.0, 0.0)]),
            Some(2)
        );
    }

    #[test]
    fn the_two_second_throttle_holds_an_owner_but_never_an_unowned_zombie() {
        let mut zombie = zombie_owned_by(1);
        zombie.last_change_ms = 5_000;
        let connections = [conn(1, 50.0, 0.0), conn(2, 1.0, 0.0)];
        // 1.999 s after the last change: the owner stands whatever the distances say.
        assert_eq!(choose_owner(6_999, &zombie, &connections), Some(1));
        // Exactly 2 s: the rule runs.
        assert_eq!(choose_owner(7_000, &zombie, &connections), Some(2));
        // No owner: it runs at once, throttle or not.
        zombie.owner = None;
        assert_eq!(choose_owner(5_001, &zombie, &connections), Some(2));
    }

    #[test]
    fn a_grappler_far_outside_the_range_check_still_owns_the_zombie() {
        // Rule 5 runs only on the path that fell through to step 3: a grappled zombie
        // returns before it, so a connection 500 squares away (the range check allows
        // 100) is granted it, as the reference does.
        let mut zombie = zombie_owned_by(1);
        zombie.grappled_by = Some((2, 0));
        let far = [conn(1, 1.0, 0.0), conn(2, 500.0, 0.0)];
        assert!(!far[1].in_range_of(zombie.x, zombie.y), "fails rule 5");
        assert_eq!(choose_owner(LATER, &zombie, &far), Some(2));
        // The same zombie with nobody grappling it falls through and is cleared
        // when its only candidate is that far away.
        zombie.grappled_by = None;
        assert_eq!(choose_owner(LATER, &zombie, &[conn(2, 500.0, 0.0)]), None);
    }

    #[test]
    fn a_target_inside_its_box_returns_before_the_range_check_and_outside_it_falls_through() {
        // The player box is 80 squares, the connection box 100, so a target that passes
        // the first passes the second anyway; what rule 5 would change is the grapple.
        let mut zombie = zombie_owned_by(1);
        zombie.target = Some((2, 0));
        assert_eq!(
            choose_owner(LATER, &zombie, &[conn(1, 1.0, 0.0), conn(2, 80.0, 0.0)]),
            Some(2)
        );
        // Outside the box the target is ignored and step 3 chooses (and range-checks).
        assert_eq!(
            choose_owner(LATER, &zombie, &[conn(1, 1.0, 0.0), conn(2, 90.0, 0.0)]),
            Some(1)
        );
    }

    #[test]
    fn a_grappling_player_owns_the_zombie_whatever_the_distance() {
        let mut zombie = zombie_owned_by(1);
        zombie.grappled_by = Some((2, 0));
        let connections = [conn(1, 1.0, 0.0), conn(2, 70.0, 0.0)];
        assert_eq!(choose_owner(LATER, &zombie, &connections), Some(2));
        // A connection that is not fully connected cannot grapple-own.
        let mut gone = conn(2, 70.0, 0.0);
        gone.fully_connected = false;
        assert_eq!(
            choose_owner(LATER, &zombie, &[conn(1, 1.0, 0.0), gone]),
            Some(1)
        );
    }

    #[test]
    fn a_target_wins_without_a_distance_comparison_but_only_inside_its_box() {
        let mut zombie = zombie_owned_by(1);
        zombie.target = Some((2, 0));
        // The target is 79 away (inside the 80 box) and the owner 1 away: target wins.
        assert_eq!(
            choose_owner(LATER, &zombie, &[conn(1, 1.0, 0.0), conn(2, 79.0, 0.0)]),
            Some(2)
        );
        // 81 away: outside the per-player box, so the rule falls through to the nearest.
        assert_eq!(
            choose_owner(LATER, &zombie, &[conn(1, 1.0, 0.0), conn(2, 81.0, 0.0)]),
            Some(1)
        );
    }

    #[test]
    fn a_reanimated_player_falls_back_to_the_connection_of_its_own_corpse() {
        let mut zombie = ZombieState::new(9, 0.0, 0.0);
        zombie.reanimated_player = true;
        // The dead player's connection is within the 100-square connection range but
        // outside the 80-square per-player box, so step 3 finds nobody.
        let mut dead = conn(3, 90.0, 0.0);
        dead.players[0].dead = true;
        dead.players[0].reanimated_corpse = Some(9);
        let other = conn(4, 90.0, 0.0);
        let mut other_dead = other.clone();
        other_dead.players[0].dead = true;
        other_dead.players[0].reanimated_corpse = Some(10);
        assert_eq!(
            choose_owner(0, &zombie, &[other_dead, dead.clone()]),
            Some(3)
        );
        // Not for an ordinary zombie, and not while someone else is found.
        zombie.reanimated_player = false;
        assert_eq!(choose_owner(0, &zombie, &[dead.clone()]), None);
        zombie.reanimated_player = true;
        assert_eq!(
            choose_owner(0, &zombie, &[dead, conn(5, 10.0, 0.0)]),
            Some(5)
        );
    }

    #[test]
    fn a_chosen_connection_that_fails_the_range_check_clears_the_owner() {
        // The owner is the baseline and nobody else is near; it has walked 150 squares
        // away, past the 100-square connection radius: the owner is cleared.
        let zombie = zombie_owned_by(1);
        assert_eq!(choose_owner(LATER, &zombie, &[conn(1, 150.0, 0.0)]), None);
        // 95 away: outside the 80 player box (infinite distance) but inside the 100
        // connection box, so the owner keeps it.
        assert_eq!(choose_owner(LATER, &zombie, &[conn(1, 95.0, 0.0)]), Some(1));
    }

    #[test]
    fn a_passengers_zombie_follows_the_driver_of_a_fast_vehicle() {
        let zombie = ZombieState::new(7, 0.0, 0.0);
        let ride = |speed: f32, is_driver: bool| {
            let mut passenger = conn(1, 10.0, 0.0);
            passenger.players[0].riding = Some(Riding {
                speed,
                driver: Some(2),
                is_driver,
            });
            [passenger, conn(2, 60.0, 0.0)]
        };
        assert_eq!(choose_owner(0, &zombie, &ride(5.0, false)), Some(2));
        assert_eq!(
            choose_owner(0, &zombie, &ride(2.0, false)),
            Some(1),
            "not faster than 2.0"
        );
        assert_eq!(
            choose_owner(0, &zombie, &ride(5.0, true)),
            Some(1),
            "the driver owns its own"
        );
    }

    #[test]
    fn death_is_decided_before_ownership_and_never_resurrected() {
        let mut zombie = zombie_owned_by(1);
        zombie.dead = true;
        // Dead and owned, still falling: the owner is left alone, whoever is closer.
        assert_eq!(move_zombie(&zombie, Some(2)), Move::Owner(Some(1)));
        // On the ground: the owner is cleared.
        zombie.on_ground = true;
        assert_eq!(move_zombie(&zombie, Some(2)), Move::Owner(None));
        // Dead with no owner: it dies at once.
        zombie.owner = None;
        assert_eq!(move_zombie(&zombie, Some(2)), Move::Die);
        // Alive: the arbiter's choice.
        let living = ZombieState::new(1, 0.0, 0.0);
        assert_eq!(move_zombie(&living, Some(3)), Move::Owner(Some(3)));
        assert_eq!(move_zombie(&living, None), Move::Owner(None));
    }

    #[test]
    fn round_robin_gives_an_unowned_zombie_to_the_first_and_then_moves_it_on() {
        let connections = [conn(1, 0.0, 0.0), conn(2, 0.0, 0.0), conn(3, 0.0, 0.0)];
        let mut zombie = ZombieState::new(7, 0.0, 0.0);
        let mut seen = Vec::new();
        for _ in 0..4 {
            let next = round_robin(&zombie, &connections);
            seen.push(next.unwrap());
            zombie.owner = next;
        }
        assert_eq!(seen, [1, 2, 3, 1]);
        assert_eq!(round_robin(&zombie, &[]), None);
    }
}
