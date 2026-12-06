//! Movement emulation (HM-5): every tick the hive flies `speed × dt` along the
//! great circle towards the next point of its route.

use std::time::Duration;

use hive_common::shutdown::CancellationToken;
use hive_protocol::cc::Location;
use tokio::time::{Instant, MissedTickBehavior};
use tracing::{debug, info};

use crate::{
    geo::Geo as _,
    state::{Progress, SharedHive},
};

/// One step of the movement.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Step {
    pub position: Location,
    /// The target is reached (the hive is exactly on it).
    pub reached: bool,
}

/// Flies from `from` towards `to` for `dt` at `speed_kmh`; never overshoots.
pub fn step(from: Location, to: Location, speed_kmh: f64, dt: Duration) -> Step {
    let travel_km = speed_kmh * dt.as_secs_f64() / 3600.0;
    let remaining_km = from.distance_km(to);
    if remaining_km <= travel_km {
        Step {
            position: to,
            reached: true,
        }
    } else {
        // The bearing is recomputed every step, so the path follows the great
        // circle even though each step is a straight offset.
        Step {
            position: from.offset(from.bearing_to(to), travel_km),
            reached: false,
        }
    }
}

/// Moves the hive every `tick` until `shutdown`.
pub async fn run(hive: SharedHive, tick: Duration, shutdown: CancellationToken) {
    let mut ticker = tokio::time::interval(tick);
    // After a stall, continue at the normal pace instead of catching up.
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut last = Instant::now();
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return,
            _ = ticker.tick() => {},
        }
        // The real time since the last step, not the nominal tick.
        let now = Instant::now();
        let dt = now - last;
        last = now;

        match hive.update(|hive| hive.advance(dt)) {
            Some(Progress::Arrived(at)) => info!(?at, "destination reached"),
            Some(Progress::WaypointPassed(at)) => debug!(?at, "waypoint passed"),
            None => {},
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const START: Location = Location {
        latitude: 48.7195,
        longitude: 38.0927,
    };

    #[test]
    fn hive_at_5_kmh_flies_5_km_in_an_hour() {
        let target = START.offset(90.0, 10.0);

        let after_hour = step(START, target, 5.0, Duration::from_secs(3600));

        assert!((START.distance_km(after_hour.position) - 5.0).abs() < 1e-6);
        assert!(!after_hour.reached);
    }

    #[test]
    fn last_step_lands_exactly_on_the_target() {
        let target = START.offset(45.0, 0.001); // 1 m away

        let last = step(START, target, 5.0, Duration::from_secs(1)); // 1.39 m per second

        assert_eq!(
            last,
            Step {
                position: target,
                reached: true
            }
        );
    }

    #[test]
    fn standing_still_at_zero_speed() {
        let target = START.offset(0.0, 1.0);

        assert_eq!(
            step(START, target, 0.0, Duration::from_secs(60)).position,
            START
        );
    }

    fn nearby() -> impl Strategy<Value = Location> {
        (48.0..49.5_f64, 37.0..39.0_f64).prop_map(|(latitude, longitude)| Location {
            latitude,
            longitude,
        })
    }

    proptest! {
        /// HM-5: the distance covered is exactly `speed × dt`, or the rest of
        /// the way, whichever is shorter.
        #[test]
        fn step_covers_speed_times_dt_and_never_overshoots(
            from in nearby(), to in nearby(),
            speed in 0.0..200.0_f64, millis in 1..10_000_u64,
        ) {
            let dt = Duration::from_millis(millis);
            let next = step(from, to, speed, dt);

            let expected = (speed * dt.as_secs_f64() / 3600.0).min(from.distance_km(to));
            prop_assert!((from.distance_km(next.position) - expected).abs() < 1e-6);
            prop_assert!(next.position.distance_km(to) <= from.distance_km(to) + 1e-9);
        }

        /// Flying step by step ends exactly on the target.
        #[test]
        fn repeated_steps_reach_the_target(
            to in nearby(), speed in 1.0..100.0_f64, distance in 0.01..3.0_f64,
            bearing in 0.0..360.0_f64,
        ) {
            let from = to.offset(bearing, distance);
            let mut position = from;
            let mut steps = 0;
            loop {
                let next = step(position, to, speed, Duration::from_secs(10));
                position = next.position;
                steps += 1;
                if next.reached {
                    break;
                }
                prop_assert!(steps < 10_000, "never arrived");
            }
            prop_assert_eq!(position, to);
        }
    }
}
