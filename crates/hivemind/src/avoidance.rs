//! EW zone avoidance: the shortest route around circular zones.
//!
//! **Visibility graph + A\*** (see `docs/avoidance.md` for the comparison with
//! potential fields and grid A*):
//!
//! 1. Every zone is inflated by a safety margin and replaced by a regular
//!    polygon *circumscribed* around it, so the polygon's sides never touch
//!    the zone.
//! 2. Nodes: the start, the goal and the polygons' vertices that lie outside
//!    every zone and inside the operational area.
//! 3. Two nodes are connected when the segment between them does not enter any
//!    zone ("they see each other").
//! 4. A* (heuristic: straight-line distance) finds the shortest path.
//!
//! The shortest path around circles hugs them along tangents; the polygon
//! vertices are exactly such hugging points, so the result is the shortest
//! route up to the polygon's precision (16 sides: within 2 % of the arc).
//!
//! Distances of a few kilometers allow a flat local projection around the
//! area center (error far below the safety margin); the result is projected
//! back to latitude and longitude.

use std::{cmp::Ordering, collections::BinaryHeap, f64::consts::PI};

use hive_protocol::cc::{Interference, Location, OperationalArea};
use serde::Serialize;

use crate::geo::EARTH_RADIUS_KM;

/// Tuning of the planner.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Settings {
    /// Extra distance kept from every zone, km.
    pub margin_km: f64,
    /// Sides of the polygon replacing a zone's circle.
    pub sides: u32,
}

impl Settings {
    /// 100 m from every zone, zones as 16-gons.
    pub const DEFAULT: Self = Self {
        margin_km: 0.1,
        sides: 16,
    };
}

impl Default for Settings {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// A planned route.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    /// Points to fly through, the last one being the (possibly moved) goal.
    pub waypoints: Vec<Location>,
    /// The goal lay inside a zone and was moved to the nearest point outside.
    pub goal_moved: bool,
}

#[derive(Debug, Clone, Copy, thiserror::Error, PartialEq, Eq)]
pub enum PlanError {
    /// The zones close every way to the goal (or the goal is cut off from the
    /// area by them).
    #[error("no route around the EW zones")]
    NoRoute,
}

/// The shortest route from `start` to `goal` that keeps out of all `zones`
/// and inside the `area`.
///
/// A hive that is already inside a zone first leaves it by the nearest way;
/// a goal inside a zone is replaced by the nearest point outside it.
pub fn plan<'a>(
    start: Location, goal: Location, zones: impl IntoIterator<Item = &'a Interference>,
    area: &OperationalArea, settings: Settings,
) -> Result<Plan, PlanError> {
    let frame = Frame::new(area.initial_location);
    let area_circle = Circle {
        center: frame.point(area.initial_location),
        radius: area.radius_km,
    };
    let obstacles: Vec<Circle> = zones
        .into_iter()
        .map(|zone| Circle {
            center: frame.point(zone.location),
            radius: zone.radius_km + settings.margin_km,
        })
        .collect();

    let mut waypoints = Vec::new();
    let mut from = frame.point(start);
    if let Some(exit) = escape(from, &obstacles) {
        waypoints.push(exit);
        from = exit;
    }
    let mut to = frame.point(goal);
    let goal_moved = escape(to, &obstacles).is_some_and(|outside| {
        to = outside;
        true
    });
    if !area_circle.covers(to) {
        return Err(PlanError::NoRoute);
    }

    waypoints.extend(shortest_path(
        from,
        to,
        &obstacles,
        &area_circle,
        settings.sides,
    )?);
    Ok(Plan {
        waypoints: waypoints
            .into_iter()
            .map(|point| frame.location(point))
            .collect(),
        goal_moved,
    })
}

/// Shortest path over the visibility graph; the start itself is not included.
#[expect(
    clippy::indexing_slicing,
    reason = "all indices come from enumerating `nodes`"
)]
fn shortest_path(
    start: Point, goal: Point, obstacles: &[Circle], area: &Circle, sides: u32,
) -> Result<Vec<Point>, PlanError> {
    let visible =
        |a: Point, b: Point| obstacles.iter().all(|obstacle| !obstacle.blocks(a, b));
    if visible(start, goal) {
        return Ok(vec![goal]);
    }

    // Node 0 is the start, node 1 the goal, the rest the polygons' vertices.
    let mut nodes = vec![start, goal];
    for obstacle in obstacles {
        for vertex in obstacle.circumscribed(sides) {
            if area.covers(vertex)
                && obstacles.iter().all(|other| !other.contains(vertex))
            {
                nodes.push(vertex);
            }
        }
    }

    // A*: `cost[i]` — the shortest known way to node i, `previous` — where it
    // came from; the heap is ordered by cost + straight distance to the goal.
    let mut cost = vec![f64::INFINITY; nodes.len()];
    let mut previous = vec![None; nodes.len()];
    let mut queue = BinaryHeap::new();
    cost[0] = 0.0;
    queue.push(Entry {
        estimate: start.distance(goal),
        node: 0,
    });
    while let Some(Entry { node, .. }) = queue.pop() {
        if node == 1 {
            break;
        }
        for next in 0..nodes.len() {
            if next == node || !visible(nodes[node], nodes[next]) {
                continue;
            }
            let through = cost[node] + nodes[node].distance(nodes[next]);
            if through < cost[next] {
                cost[next] = through;
                previous[next] = Some(node);
                queue.push(Entry {
                    estimate: through + nodes[next].distance(goal),
                    node: next,
                });
            }
        }
    }

    let mut path = Vec::new();
    let mut node = 1;
    while node != 0 {
        path.push(nodes[node]);
        node = previous[node].ok_or(PlanError::NoRoute)?;
    }
    path.reverse();
    Ok(path)
}

/// If `point` is inside an obstacle, the nearest point just outside it.
fn escape(point: Point, obstacles: &[Circle]) -> Option<Point> {
    let obstacle = obstacles.iter().find(|obstacle| obstacle.contains(point))?;
    let away = point.minus(obstacle.center);
    let length = away.length();
    // From the very center every way out is as short; take north.
    let direction = if length > 0.0 {
        away.scaled(1.0 / length)
    } else {
        Point { x: 0.0, y: 1.0 }
    };
    Some(
        obstacle
            .center
            .plus(direction.scaled(obstacle.radius * (1.0 + 1e-6))),
    )
}

// ---------- Planar geometry, km ----------

/// A point in the local plane: km east (`x`) and north (`y`) of the origin.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Point {
    x: f64,
    y: f64,
}

impl Point {
    const fn plus(self, other: Self) -> Self {
        Self {
            x: self.x + other.x,
            y: self.y + other.y,
        }
    }

    const fn minus(self, other: Self) -> Self {
        Self {
            x: self.x - other.x,
            y: self.y - other.y,
        }
    }

    const fn scaled(self, factor: f64) -> Self {
        Self {
            x: self.x * factor,
            y: self.y * factor,
        }
    }

    fn dot(self, other: Self) -> f64 {
        self.x.mul_add(other.x, self.y * other.y)
    }

    fn length(self) -> f64 {
        self.x.hypot(self.y)
    }

    fn distance(self, other: Self) -> f64 {
        self.minus(other).length()
    }

    /// Distance from this point to the segment `a`–`b`.
    fn distance_to_segment(self, a: Self, b: Self) -> f64 {
        let ab = b.minus(a);
        let length_squared = ab.dot(ab);
        if length_squared == 0.0 {
            return self.distance(a);
        }
        let t = (self.minus(a).dot(ab) / length_squared).clamp(0.0, 1.0);
        self.distance(a.plus(ab.scaled(t)))
    }
}

#[derive(Debug, Clone, Copy)]
struct Circle {
    center: Point,
    radius: f64,
}

/// Tolerance for "on the border", km (1 mm).
const EPSILON_KM: f64 = 1e-6;

impl Circle {
    /// Strictly inside (the border does not count).
    fn contains(&self, point: Point) -> bool {
        self.center.distance(point) < self.radius - EPSILON_KM
    }

    /// Inside or on the border.
    fn covers(&self, point: Point) -> bool {
        self.center.distance(point) <= self.radius + EPSILON_KM
    }

    /// The segment `a`–`b` enters the circle.
    fn blocks(&self, a: Point, b: Point) -> bool {
        self.center.distance_to_segment(a, b) < self.radius - EPSILON_KM
    }

    /// Vertices of the regular polygon with `sides` circumscribed around the
    /// circle: its sides touch the circle from outside, never cross it.
    fn circumscribed(&self, sides: u32) -> impl Iterator<Item = Point> + '_ {
        let step = 2.0 * PI / f64::from(sides);
        let reach = self.radius / (step / 2.0).cos() + EPSILON_KM;
        (0..sides).map(move |k| {
            let angle = step * f64::from(k);
            self.center.plus(
                Point {
                    x: angle.cos(),
                    y: angle.sin(),
                }
                .scaled(reach),
            )
        })
    }
}

/// Equirectangular projection around `origin`: accurate to a few meters
/// within the 5 km operational area.
struct Frame {
    origin: Location,
    km_per_degree_latitude: f64,
    km_per_degree_longitude: f64,
}

impl Frame {
    fn new(origin: Location) -> Self {
        let km_per_degree = EARTH_RADIUS_KM.to_radians();
        Self {
            origin,
            km_per_degree_latitude: km_per_degree,
            km_per_degree_longitude: km_per_degree * origin.latitude.to_radians().cos(),
        }
    }

    fn point(&self, location: Location) -> Point {
        Point {
            x: (location.longitude - self.origin.longitude)
                * self.km_per_degree_longitude,
            y: (location.latitude - self.origin.latitude) * self.km_per_degree_latitude,
        }
    }

    fn location(&self, point: Point) -> Location {
        Location {
            latitude: self.origin.latitude + point.y / self.km_per_degree_latitude,
            longitude: self.origin.longitude + point.x / self.km_per_degree_longitude,
        }
    }
}

/// A* queue entry; `BinaryHeap` is a max-heap, so the order is reversed.
#[derive(Debug, Clone, Copy)]
struct Entry {
    estimate: f64,
    node: usize,
}

impl Ord for Entry {
    fn cmp(&self, other: &Self) -> Ordering {
        other.estimate.total_cmp(&self.estimate)
    }
}

impl PartialOrd for Entry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Entry {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Entry {}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use uuid::Uuid;

    use super::*;
    use crate::geo::Geo as _;

    const CENTER: Location = Location {
        latitude: 48.69719,
        longitude: 38.066_246,
    };

    fn area() -> OperationalArea {
        OperationalArea {
            radius_km: 5.0,
            initial_location: CENTER,
            initial_height: 1.0,
            speed: 5.0,
            telemetry_interval_ms: 30_000,
            ping_interval_ms: 15_000,
        }
    }

    /// A zone `distance_km` from the area center in direction `bearing`.
    fn zone(id: u128, bearing: f64, distance_km: f64, radius_km: f64) -> Interference {
        Interference {
            id: Uuid::from_u128(id),
            radius_km,
            location: CENTER.offset(bearing, distance_km),
            created_at: jiff::Timestamp::UNIX_EPOCH,
        }
    }

    fn route(
        start: Location, goal: Location, zones: &[Interference],
    ) -> Result<Plan, PlanError> {
        plan(start, goal, zones, &area(), Settings::default())
    }

    /// Length of the flight from `start` through all waypoints, km.
    fn length(start: Location, plan: &Plan) -> f64 {
        let mut total = 0.0;
        let mut from = start;
        for &to in &plan.waypoints {
            total += from.distance_km(to);
            from = to;
        }
        total
    }

    /// Checks the route on the real sphere: points every ~10 m along each
    /// leg keep out of every zone and inside the area.
    fn assert_safe(start: Location, plan: &Plan, zones: &[Interference]) {
        let mut from = start;
        for &to in &plan.waypoints {
            for i in 0..=500 {
                let t = f64::from(i) / 500.0;
                let point = Location {
                    latitude: (to.latitude - from.latitude).mul_add(t, from.latitude),
                    longitude: (to.longitude - from.longitude).mul_add(t, from.longitude),
                };
                assert!(
                    point.distance_km(CENTER) <= 5.0 + 1e-3,
                    "left the area at {point:?}"
                );
                for zone in zones {
                    assert!(
                        point.distance_km(zone.location) >= zone.radius_km,
                        "entered zone {} at {point:?}",
                        zone.id
                    );
                }
            }
            from = to;
        }
    }

    #[test]
    fn without_zones_the_route_is_straight() {
        let (start, goal) = (CENTER.offset(270.0, 3.0), CENTER.offset(90.0, 3.0));

        let plan = route(start, goal, &[]).unwrap();

        assert_eq!(plan.waypoints.len(), 1);
        assert!(plan.waypoints[0].distance_km(goal) < 1e-9);
    }

    #[test]
    fn zone_on_the_way_is_flown_around_closely() {
        let (start, goal) = (CENTER.offset(270.0, 3.0), CENTER.offset(90.0, 3.0));
        let zones = [zone(1, 0.0, 0.0, 1.0)]; // 1 km around the center

        let plan = route(start, goal, &zones).unwrap();

        assert!(plan.waypoints.len() > 1);
        assert_safe(start, &plan, &zones);
        // The detour around 1.1 km (zone + margin) is short: 6 km straight,
        // ~6.3 km around a tight tangent-arc-tangent path.
        let flown = length(start, &plan);
        assert!((6.0..6.6).contains(&flown), "flew {flown} km");
    }

    #[test]
    fn overlapping_zones_are_flown_around_together() {
        let (start, goal) = (CENTER.offset(270.0, 4.0), CENTER.offset(90.0, 4.0));
        let zones = [zone(1, 270.0, 0.8, 1.0), zone(2, 90.0, 0.8, 1.0)];

        let plan = route(start, goal, &zones).unwrap();

        assert_safe(start, &plan, &zones);
    }

    #[test]
    fn goal_inside_a_zone_is_moved_to_its_border() {
        let start = CENTER.offset(270.0, 3.0);
        let zones = [zone(1, 90.0, 2.0, 1.0)];

        let plan = route(start, zones[0].location, &zones).unwrap();

        assert!(plan.goal_moved);
        let end = *plan.waypoints.last().unwrap();
        assert!((end.distance_km(zones[0].location) - 1.1).abs() < 0.01);
        assert_safe(start, &plan, &zones);
    }

    #[test]
    fn hive_inside_a_zone_leaves_it_by_the_nearest_way() {
        let zones = [zone(1, 0.0, 0.0, 1.0)];
        let start = CENTER.offset(0.0, 0.5); // inside, 0.5 km north of its center

        let plan = route(start, CENTER.offset(180.0, 3.0), &zones).unwrap();

        let exit = plan.waypoints[0];
        assert!((exit.distance_km(CENTER) - 1.1).abs() < 0.01);
        assert!(CENTER.bearing_to(exit).abs() < 1.0, "should exit north");
        // From the exit on, the route is safe.
        assert_safe(
            exit,
            &Plan {
                waypoints: plan.waypoints[1..].to_vec(),
                goal_moved: false,
            },
            &zones,
        );
    }

    #[test]
    fn zones_closing_the_way_leave_no_route() {
        // A ring of zones around the goal.
        let goal = CENTER;
        let zones: Vec<_> = (0..8)
            .map(|i| zone(i, f64::from(u8::try_from(i).unwrap()) * 45.0, 1.5, 0.8))
            .collect();

        assert_eq!(
            route(CENTER.offset(0.0, 4.0), goal, &zones),
            Err(PlanError::NoRoute)
        );
    }

    #[test]
    fn route_never_leaves_the_area() {
        // A big zone in the middle forces the detour towards the border.
        let (start, goal) = (CENTER.offset(270.0, 4.5), CENTER.offset(90.0, 4.5));
        let zones = [zone(1, 0.0, 0.0, 3.0)];

        let plan = route(start, goal, &zones).unwrap();

        assert_safe(start, &plan, &zones);
    }

    /// Readable snapshots of typical routes (rounded to ~1 m).
    #[derive(Serialize)]
    struct Snapshot {
        length_km: f64,
        goal_moved: bool,
        waypoints: Vec<(f64, f64)>,
    }

    fn snapshot(start: Location, plan: &Plan) -> Snapshot {
        let round = |value: f64, digits: i32| {
            (value * 10_f64.powi(digits)).round() / 10_f64.powi(digits)
        };
        Snapshot {
            length_km: round(length(start, plan), 3),
            goal_moved: plan.goal_moved,
            waypoints: plan
                .waypoints
                .iter()
                .map(|point| (round(point.latitude, 5), round(point.longitude, 5)))
                .collect(),
        }
    }

    #[test]
    fn snapshots_of_typical_routes() {
        let west = CENTER.offset(270.0, 3.0);
        let east = CENTER.offset(90.0, 3.0);
        let one = [zone(1, 0.0, 0.0, 1.0)];
        let two = [zone(1, 270.0, 0.8, 1.0), zone(2, 90.0, 0.8, 1.0)];
        let shifted = [zone(1, 0.0, 0.4, 1.0)]; // slightly north: pass south

        insta::assert_yaml_snapshot!(
            "one_zone",
            snapshot(west, &route(west, east, &one).unwrap())
        );
        insta::assert_yaml_snapshot!(
            "two_zones",
            snapshot(west, &route(west, east, &two).unwrap())
        );
        insta::assert_yaml_snapshot!(
            "zone_north_of_the_line",
            snapshot(west, &route(west, east, &shifted).unwrap())
        );
    }

    /// Planning time for `docs/avoidance.md`:
    /// `cargo test -p hivemind --release planning_time -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement, not a check"]
    fn planning_time() {
        let (start, goal) = (CENTER.offset(270.0, 4.5), CENTER.offset(90.0, 4.5));
        for count in [1_u32, 5, 10, 20] {
            // Zones spread across the line between start and goal.
            let zones: Vec<_> = (0..count)
                .map(|i| {
                    let along = -3.5 + 7.0 * f64::from(i) / f64::from(count.max(2) - 1);
                    let bearing = if along < 0.0 { 270.0 } else { 90.0 };
                    let side = if i % 2 == 0 { 0.0 } else { 0.6 };
                    zone(u128::from(i), bearing, along.abs(), 0.4)
                        .location
                        .offset(0.0, side)
                })
                .zip(0_u128..)
                .map(|(location, id)| Interference {
                    location,
                    ..zone(id, 0.0, 0.0, 0.4)
                })
                .collect();
            let runs = 100_u32;
            let started = std::time::Instant::now();
            let mut plan = None;
            for _ in 0..runs {
                plan = route(start, goal, &zones).ok();
            }
            let each = started.elapsed() / runs;
            let waypoints = plan.map_or(0, |plan| plan.waypoints.len());
            println!("{count:>2} zones: {each:>10?} per plan, {waypoints} waypoints");
        }
    }

    fn inside_area() -> impl Strategy<Value = Location> {
        (0.0..360.0_f64, 0.0..4.9_f64)
            .prop_map(|(bearing, distance)| CENTER.offset(bearing, distance))
    }

    fn zones() -> impl Strategy<Value = Vec<Interference>> {
        prop::collection::vec((0.0..360.0_f64, 0.0..4.5_f64, 0.2..1.2_f64), 0..5)
            .prop_map(|zones| {
                zones
                    .into_iter()
                    .zip(0_u128..)
                    .map(|((bearing, distance, radius), id)| {
                        zone(id, bearing, distance, radius)
                    })
                    .collect()
            })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        /// Whatever the zones: a found route never enters a zone and never
        /// leaves the area, and it is never shorter than the straight line.
        #[test]
        fn found_routes_are_safe(start in inside_area(), goal in inside_area(), zones in zones()) {
            prop_assume!(zones.iter().all(|zone| start.distance_km(zone.location) > zone.radius_km + 0.1));
            if let Ok(plan) = route(start, goal, &zones) {
                assert_safe(start, &plan, &zones);
                let end = *plan.waypoints.last().unwrap();
                prop_assert!(length(start, &plan) >= start.distance_km(end) - 1e-6);
            }
        }
    }
}
