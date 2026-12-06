# EW zone avoidance

The hive flies to a Move destination around the EW (electronic warfare)
zones Communication Control reports: circles `Location` + `RadiusKM`. It must
also stay inside its operational area (a circle as well) and re-plan whenever
a zone appears or disappears during the flight.

Code: `crates/hivemind/src/avoidance.rs` (planner), `state.rs` (`replan`,
`zones_changed`), `commands.rs` (when it is called), `movement.rs` (flying the
route point by point).

## 1. Algorithms compared

| | Potential fields | A* on a grid | **Visibility graph + A\*** |
|---|---|---|---|
| Idea | The goal attracts, every zone repels; each tick the hive follows the sum of the forces | The area is cut into cells; A* searches the free cells | Nodes are points that hug the zones; an edge joins two nodes that "see" each other; A* searches the graph |
| Route | Local, curved, depends on the tuning of the forces | Near-shortest, but along the grid: "staircase", needs smoothing | **Shortest polyline** (tangents around the circles) |
| Finds a route if one exists? | **No**: stuck in local minima (between two zones the forces cancel), may oscillate | Yes, up to the cell size (a gap narrower than a cell is lost) | Yes, up to the polygon precision |
| Overlapping zones | Forces add up, the minima get worse | Fine | Fine (vertices inside another zone are dropped) |
| Cost | Tiny per tick | Grows with precision: 10 km area / 10 m cells = 10⁶ cells | Tiny: 16 nodes per zone, < 0.5 ms for 20 zones (§4) |
| Detects "no way" | No (wanders) | Yes | Yes |
| Re-plan on a new zone | Implicit | Full search again | Full search again (cheap) |

The PDF of the «облет зон РЕБ» variant also mentions spline and regression
methods: they **smooth** a route, they do not find one. With a polyline that
already touches the zones only tangentially, smoothing would cut corners into
the zones, so it is not used.

**Chosen: visibility graph + A\*.** Zones are circles, the number of zones is
small, and the result must be provably safe and shortest: exactly the case the
visibility graph is made for. Potential fields give no guarantee (a hive
stuck between two zones is a real risk); a grid trades precision for memory
and time with no gain here.

## 2. The planner

1. **Local plane.** Within a 5 km area an equirectangular projection around
   the area center is accurate to meters, far below the safety margin; all
   geometry is planar (km east/north), the route is projected back.
2. **Inflation.** Every zone radius grows by `avoidance.margin_km` (0.1 km).
3. **Polygons.** Every inflated circle is replaced by a regular 16-gon
   *circumscribed* around it: its sides touch the circle from outside, so a
   path along them never enters the zone. The longest detour this adds
   compared with the exact arc is under 2 %.
4. **Nodes.** Start, goal, and all polygon vertices that lie outside every
   zone and inside the operational area.
5. **Edges.** Two nodes are connected if the segment between them keeps out
   of every inflated circle (distance from the circle's center to the segment
   ≥ radius). The area is convex, so a segment between two points inside it
   stays inside.
6. **A\*** with the straight-line distance to the goal as the heuristic
   (admissible, so the result is the shortest path in the graph).
7. If the goal is visible from the start, the route is the straight line.

## 3. Special cases

| Case | Behaviour |
|---|---|
| Destination outside the area | Moved to the area border, same direction from the center (before planning) |
| Destination inside a zone | Replaced by the nearest point outside the zone; logged as a warning |
| Hive inside a zone (a zone appeared on top of it) | First leaves it by the nearest way (radially), then follows the plan |
| No route (zones close the way) | Move: refused (422 to CC, the hive stays). Zone change in flight: the hive stops where it is (state Stop) |
| Zone added or removed in flight | Re-plan from the current position to the same destination |
| Reconnect (CC sends the current zones) | The same re-planning |
| Stop not immediately | The rest of the current leg is flown, then the hive stops |

## 4. Measurements

Release build, zones 0.4 km in radius spread along a 9 km line
(`cargo test -p hivemind --release planning_time -- --ignored --nocapture`):

| Zones | Time per plan | Waypoints |
|---|---|---|
| 1 | 4.8 µs | 3 |
| 5 | 157 µs | 5 |
| 10 | 272 µs | 5 |
| 20 | 496 µs | 5 |

The movement ticks once a second, so re-planning on every zone change costs
nothing noticeable.

Precision: one zone of 1 km (1.1 km with the margin) between points 3 km
west and east of it. The exact shortest path (tangent, arc, tangent) is
`2·√(3² − 1.1²) + 1.1·(π − 2·arccos(1.1/3)) = 6.408 km`; the planner gives
**6.419 km** (+0.17 %).

## 5. Tests

- **Examples:** straight line without zones; detour around one zone shorter
  than 6.6 km; two overlapping zones; destination inside a zone; hive inside a
  zone; a ring of zones with no way in; a big zone forcing the route along the
  area border.
- **Safety check on the real sphere:** every route in the tests is sampled
  every ~10 m and each point is checked with the haversine distance against
  every zone (not inflated) and the area.
- **Property test** (`proptest`): random start, goal and up to 5 random zones;
  every route found is safe and not shorter than the straight line.
- **Snapshots** (`insta`, `src/snapshots/`): the routes of three typical
  scenarios, rounded to ~1 m, pinned after review; any change of the planner's
  output shows up as a diff.
- **Commands:** Move plans around a zone; a zone appearing in flight re-routes
  the hive and its removal straightens the route again; a ring of zones stops
  the hive.
