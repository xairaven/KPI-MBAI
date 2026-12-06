//! Commands from Communication Control, whichever way they came (the gRPC
//! stream or `POST /api/v1/command`).

use std::collections::VecDeque;

use hive_protocol::{
    cc::{Command, CommandKind, Telemetry},
    convert,
};
use tracing::{info, warn};

use crate::{
    geo::{self, Geo as _},
    state::{Hive, Motion, SharedHive},
};

/// Why a command was not executed.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CommandError {
    #[error("the hive has no position yet")]
    NoPosition,
    #[error("the hive has no operational area yet (never connected)")]
    NoArea,
}

/// Executes a command and answers with the hive's telemetry after it (HM-7;
/// the PDF protocol: "the hive answers a command with its telemetry").
pub fn handle(command: &Command, hive: &SharedHive) -> Result<Telemetry, CommandError> {
    let name = convert::command_name(&command.kind);
    let result = hive.update(|hive| {
        apply(hive, &command.kind)?;
        hive.telemetry().ok_or(CommandError::NoPosition)
    });
    match &result {
        Ok(telemetry) => {
            info!(command = name, state = ?telemetry.state, "command executed");
        },
        Err(error) => warn!(command = name, %error, "command refused"),
    }
    result
}

/// What each command does to the hive.
fn apply(hive: &mut Hive, kind: &CommandKind) -> Result<(), CommandError> {
    match kind {
        // HM-5: fly to the destination with the given speed; state Move.
        CommandKind::Move {
            destination,
            height,
        } => {
            let area = hive.area.ok_or(CommandError::NoArea)?;
            let position = hive.position.ok_or(CommandError::NoPosition)?;
            // The hive never leaves its area: a destination outside is moved
            // to the border, in the same direction from the center.
            let target =
                geo::clamp_to_circle(*destination, area.initial_location, area.radius_km);
            if target != *destination {
                warn!(
                    requested = ?destination,
                    ?target,
                    "destination outside the operational area, clamped to its border"
                );
            }
            if let Some(height) = height {
                hive.height = *height;
            }
            hive.route = VecDeque::from([target]);
            hive.motion = if position.distance_km(target) > 0.0 {
                Motion::Move
            } else {
                Motion::Stop
            };
        },
        // HM-6: stop; state Stop. "Not immediately" finishes the current leg.
        CommandKind::Stop { immediately } => {
            if *immediately || hive.route.is_empty() {
                hive.route.clear();
                hive.motion = Motion::Stop;
            } else {
                hive.route.truncate(1);
            }
        },
        // HM-7: nothing changes, the telemetry is the answer.
        CommandKind::GetTelemetry => {},
        CommandKind::SetInterference(zone) => {
            hive.zones.insert(zone.id, zone.clone());
        },
        CommandKind::DeleteInterference { id } => {
            hive.zones.remove(id);
        },
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use hive_protocol::cc::{HiveState, Interference, Location, OperationalArea};
    use uuid::Uuid;

    use super::*;
    use crate::state::Progress;

    const CENTER: Location = Location {
        latitude: 48.69719,
        longitude: 38.066_246,
    };

    fn connected_hive() -> Hive {
        let mut hive = Hive::new("1".into(), Some(CENTER));
        let area = OperationalArea {
            radius_km: 5.0,
            initial_location: CENTER,
            initial_height: 1.0,
            speed: 5.0,
            telemetry_interval_ms: 30_000,
            ping_interval_ms: 15_000,
        };
        hive.connected(area, Vec::new(), None);
        hive
    }

    fn command(kind: CommandKind) -> Command {
        Command {
            issued_at: None,
            kind,
        }
    }

    fn handled(hive: Hive, kind: CommandKind) -> (Hive, Result<Telemetry, CommandError>) {
        let shared = SharedHive::new(hive);
        let result = handle(&command(kind), &shared);
        (shared.snapshot(), result)
    }

    #[test]
    fn move_starts_the_flight_and_is_answered_with_state_move() {
        let destination = CENTER.offset(90.0, 1.0);

        let (hive, telemetry) = handled(
            connected_hive(),
            CommandKind::Move {
                destination,
                height: Some(0.3),
            },
        );

        let telemetry = telemetry.unwrap();
        assert_eq!(telemetry.state, HiveState::Move);
        assert!((telemetry.speed - 5.0).abs() < f64::EPSILON);
        assert!((telemetry.height - 0.3).abs() < f64::EPSILON);
        assert_eq!(hive.route, [destination]);
    }

    #[test]
    fn destination_outside_the_area_is_clamped_to_the_border() {
        let far = CENTER.offset(0.0, 20.0);

        let (hive, _) = handled(
            connected_hive(),
            CommandKind::Move {
                destination: far,
                height: None,
            },
        );

        let target = hive.route[0];
        assert!((target.distance_km(CENTER) - 5.0).abs() < 1e-6);
    }

    #[test]
    fn move_before_the_first_connection_is_refused() {
        let hive = Hive::new("1".into(), Some(CENTER));

        let (_, result) = handled(
            hive,
            CommandKind::Move {
                destination: CENTER,
                height: None,
            },
        );

        assert_eq!(result.unwrap_err(), CommandError::NoArea);
    }

    #[test]
    fn stop_immediately_ends_the_flight() {
        let mut hive = connected_hive();
        hive.route = VecDeque::from([CENTER.offset(0.0, 1.0), CENTER.offset(0.0, 2.0)]);
        hive.motion = Motion::Move;

        let (hive, telemetry) = handled(hive, CommandKind::Stop { immediately: true });

        assert_eq!(telemetry.unwrap().state, HiveState::Stop);
        assert!(hive.route.is_empty());
    }

    #[test]
    fn stop_not_immediately_finishes_the_current_leg() {
        let first = CENTER.offset(0.0, 1.0);
        let mut hive = connected_hive();
        hive.route = VecDeque::from([first, CENTER.offset(0.0, 2.0)]);
        hive.motion = Motion::Move;

        let (hive, _) = handled(hive, CommandKind::Stop { immediately: false });

        assert_eq!(hive.route, [first]);
        assert_eq!(hive.motion, Motion::Move);
    }

    #[test]
    fn ew_zones_are_added_and_removed() {
        let zone = Interference {
            id: Uuid::from_u128(1),
            radius_km: 1.0,
            location: CENTER,
            created_at: jiff::Timestamp::UNIX_EPOCH,
        };

        let (hive, _) =
            handled(connected_hive(), CommandKind::SetInterference(zone.clone()));
        assert_eq!(hive.zones.get(&zone.id), Some(&zone));

        let (hive, _) = handled(hive, CommandKind::DeleteInterference { id: zone.id });
        assert!(hive.zones.is_empty());
    }

    #[test]
    fn flight_ends_on_the_destination_with_state_stop() {
        let destination = CENTER.offset(45.0, 0.1); // 100 m at 5 km/h: 72 s
        let (mut hive, _) = handled(
            connected_hive(),
            CommandKind::Move {
                destination,
                height: None,
            },
        );

        let mut seconds = 0;
        let progress = loop {
            seconds += 1;
            if let Some(progress) = hive.advance(Duration::from_secs(1)) {
                break progress;
            }
            assert!(seconds < 100, "never arrived");
        };

        // 100 m at 5 km/h take 72 s.
        assert_eq!(progress, Progress::Arrived(destination));
        assert_eq!(seconds, 72);
        assert_eq!(
            (hive.position, hive.motion),
            (Some(destination), Motion::Stop)
        );
    }

    #[test]
    fn hive_in_error_holds_its_position() {
        let destination = CENTER.offset(0.0, 1.0);
        let (mut hive, _) = handled(
            connected_hive(),
            CommandKind::Move {
                destination,
                height: None,
            },
        );
        hive.connection = crate::state::Connection::Error;

        hive.advance(Duration::from_secs(60));

        assert_eq!(hive.position, Some(CENTER));
    }
}
