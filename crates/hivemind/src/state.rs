//! The hive's state: one owner, shared by its tasks.
//!
//! Independent of the transport: it works with the CC types (area, EW zones,
//! telemetry), which both the gRPC and the HTTP link produce.

use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use hive_protocol::cc::{HiveState, Interference, Location, OperationalArea, Telemetry};
use serde::Serialize;
use uuid::Uuid;

use crate::{
    avoidance::{self, PlanError},
    geo::Geo as _,
    movement,
};

/// Connection to Communication Control (see `docs/diagrams/png/hive-state.png`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Connection {
    /// First connection, or reconnecting after CC forgot the hive.
    Connecting,
    Connected,
    /// The link failed (10 pings without an answer, or the stream broke);
    /// stays until the hive is connected again (HM-9).
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Motion {
    Stop,
    Move,
}

/// Everything the hive knows; `GET /api/v1/state` returns it as is.
#[derive(Debug, Clone, Serialize)]
pub struct Hive {
    pub id: String,
    pub connection: Connection,
    pub motion: Motion,
    /// `None` until the first connection when the config has no start point.
    pub position: Option<Location>,
    /// Where the hive flies to (after a Move), `None` when it has nowhere to go.
    pub destination: Option<Location>,
    /// Points still to fly through, around the EW zones; the last one is the
    /// destination.
    pub route: VecDeque<Location>,
    /// Tuning of the EW zone avoidance.
    pub avoidance: avoidance::Settings,
    pub height: f64,
    /// Kilometers per hour, as CC sends it (`InitialSpeed_KM`).
    pub speed: f64,
    /// Initial state from CC (HM-2), `None` before the first connection.
    pub area: Option<OperationalArea>,
    /// EW zones by ID.
    pub zones: BTreeMap<Uuid, Interference>,
    /// Pings to CC that failed in a row (HM-9).
    pub failed_pings: u32,
    /// How many times the hive connected (1 = never reconnected).
    pub connections: u32,
}

impl Hive {
    pub const fn new(id: String, start: Option<Location>) -> Self {
        Self {
            id,
            connection: Connection::Connecting,
            motion: Motion::Stop,
            position: start,
            destination: None,
            route: VecDeque::new(),
            avoidance: avoidance::Settings::DEFAULT,
            height: 0.0,
            speed: 0.0,
            area: None,
            zones: BTreeMap::new(),
            failed_pings: 0,
            connections: 0,
        }
    }

    /// Stores the initial state from CC (HM-2). On the first connection the
    /// hive takes its start point (config, else the area center) and height;
    /// after a reconnect it stays where it is.
    pub fn connected(
        &mut self, area: OperationalArea, zones: Vec<Interference>,
        speed_override: Option<f64>,
    ) -> Result<(), PlanError> {
        if self.connections == 0 {
            self.position.get_or_insert(area.initial_location);
            self.height = area.initial_height;
        }
        self.speed = speed_override.unwrap_or(area.speed);
        self.zones = zones.into_iter().map(|zone| (zone.id, zone)).collect();
        self.area = Some(area);
        self.connection = Connection::Connected;
        self.failed_pings = 0;
        self.connections += 1;
        // The zones may have changed while the hive was away.
        self.zones_changed()
    }

    /// Plans the route to the destination around the EW zones (HM-5).
    /// Returns whether the destination was moved out of a zone.
    pub fn replan(&mut self) -> Result<bool, PlanError> {
        let (Some(position), Some(area), Some(destination)) =
            (self.position, self.area, self.destination)
        else {
            return Ok(false);
        };
        let plan = avoidance::plan(
            position,
            destination,
            self.zones.values(),
            &area,
            self.avoidance,
        )?;
        self.route = plan.waypoints.into();
        self.motion = if self.route.back() == Some(&position) || self.route.is_empty() {
            Motion::Stop
        } else {
            Motion::Move
        };
        Ok(plan.goal_moved)
    }

    /// The EW zones changed: fly on around the new ones, or stop where the
    /// hive is if no way is left.
    pub fn zones_changed(&mut self) -> Result<(), PlanError> {
        if self.destination.is_none() {
            return Ok(());
        }
        self.replan().map(drop).inspect_err(|_| self.stop())
    }

    /// HM-6: stop where the hive is.
    pub fn stop(&mut self) {
        self.route.clear();
        self.destination = None;
        self.motion = Motion::Stop;
    }

    /// The state CC sees (HM-3): Error wins over the motion.
    pub const fn reported_state(&self) -> HiveState {
        match (self.connection, self.motion) {
            (Connection::Error, _) => HiveState::Error,
            (_, Motion::Stop) => HiveState::Stop,
            (_, Motion::Move) => HiveState::Move,
        }
    }

    /// Moves the hive for `dt` along its route (HM-5). Stands still when
    /// stopped or in Error (the hive holds its position without a link).
    pub fn advance(&mut self, dt: Duration) -> Option<Progress> {
        if self.motion == Motion::Stop || self.connection == Connection::Error {
            return None;
        }
        let (Some(position), Some(&target)) = (self.position, self.route.front()) else {
            self.motion = Motion::Stop;
            return None;
        };
        let step = movement::step(position, target, self.speed, dt);
        self.position = Some(step.position);
        if !step.reached {
            return None;
        }
        self.route.pop_front();
        if self.route.is_empty() {
            self.motion = Motion::Stop;
            self.destination = None;
            Some(Progress::Arrived(target))
        } else {
            Some(Progress::WaypointPassed(target))
        }
    }

    /// Distance left along the route, km (0 when standing).
    pub fn remaining_km(&self) -> f64 {
        let Some(mut from) = self.position else {
            return 0.0;
        };
        let mut total = 0.0;
        for &to in &self.route {
            total += from.distance_km(to);
            from = to;
        }
        total
    }

    /// Current telemetry; `None` while the hive has no position yet.
    pub fn telemetry(&self) -> Option<Telemetry> {
        Some(Telemetry {
            hive_id: self.id.clone(),
            location: self.position?,
            speed: match self.motion {
                Motion::Move => self.speed,
                Motion::Stop => 0.0,
            },
            height: self.height,
            state: self.reported_state(),
        })
    }
}

/// What a movement step achieved, for logging.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Progress {
    /// An intermediate point of the route.
    WaypointPassed(Location),
    /// The last point: the hive stopped (state Stop).
    Arrived(Location),
}

/// The state shared by the hive's tasks. A `std` mutex: nobody holds it
/// across an `.await`.
#[derive(Debug, Clone)]
pub struct SharedHive(Arc<Mutex<Hive>>);

impl SharedHive {
    pub fn new(hive: Hive) -> Self {
        Self(Arc::new(Mutex::new(hive)))
    }

    /// Runs `change` with the state locked.
    pub fn update<T>(&self, change: impl FnOnce(&mut Hive) -> T) -> T {
        change(&mut self.lock())
    }

    /// A copy of the current state.
    pub fn snapshot(&self) -> Hive {
        self.lock().clone()
    }

    /// Every change is a few field writes that cannot panic halfway, so a
    /// poisoned lock still holds a consistent state.
    fn lock(&self) -> MutexGuard<'_, Hive> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area() -> OperationalArea {
        OperationalArea {
            radius_km: 5.0,
            initial_location: Location {
                latitude: 48.69,
                longitude: 38.06,
            },
            initial_height: 1.0,
            speed: 5.0,
            telemetry_interval_ms: 30_000,
            ping_interval_ms: 15_000,
        }
    }

    #[test]
    fn without_a_start_point_the_hive_starts_at_the_area_center() {
        let mut hive = Hive::new("1".into(), None);
        assert_eq!(hive.telemetry(), None);

        hive.connected(area(), Vec::new(), None).unwrap();

        let telemetry = hive.telemetry().unwrap();
        assert_eq!(telemetry.location, area().initial_location);
        assert_eq!(telemetry.state, HiveState::Stop);
    }

    #[test]
    fn reconnect_keeps_the_position() {
        let start = Location {
            latitude: 48.72,
            longitude: 38.09,
        };
        let mut hive = Hive::new("1".into(), Some(start));
        hive.connected(area(), Vec::new(), None).unwrap();
        let moved = Location {
            latitude: 48.7,
            longitude: 38.1,
        };
        hive.position = Some(moved);
        hive.connection = Connection::Error;

        hive.connected(area(), Vec::new(), Some(20.0)).unwrap();

        assert_eq!(hive.position, Some(moved));
        assert!((hive.speed - 20.0).abs() < f64::EPSILON);
        assert_eq!(hive.connections, 2);
    }

    #[test]
    fn error_is_reported_even_while_moving() {
        let mut hive = Hive::new("1".into(), None);
        hive.connected(area(), Vec::new(), None).unwrap();
        hive.motion = Motion::Move;
        assert_eq!(hive.reported_state(), HiveState::Move);

        hive.connection = Connection::Error;

        assert_eq!(hive.reported_state(), HiveState::Error);
    }
}
