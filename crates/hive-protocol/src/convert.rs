//! Between the CC JSON types ([`cc`]) and the HiveLink protobuf types
//! ([`hivelink`]), both ways: the gateway converts CC → protobuf, the hive
//! protobuf → CC types, which it uses as its domain types.

use jiff::Timestamp;
use uuid::Uuid;

use crate::{cc, hivelink};

/// A protobuf message lacks a field or carries an invalid value.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("invalid {message}: {problem}")]
pub struct ConvertError {
    message: &'static str,
    problem: String,
}

impl ConvertError {
    fn missing(message: &'static str, field: &str) -> Self {
        Self {
            message,
            problem: format!("no {field}"),
        }
    }
}

// ---------- Shared types ----------

pub const fn location(value: cc::Location) -> hivelink::Location {
    hivelink::Location {
        latitude: value.latitude,
        longitude: value.longitude,
    }
}

pub const fn location_from(value: hivelink::Location) -> cc::Location {
    cc::Location {
        latitude: value.latitude,
        longitude: value.longitude,
    }
}

pub fn timestamp(value: Timestamp) -> prost_types::Timestamp {
    prost_types::Timestamp {
        seconds: value.as_second(),
        nanos: value.subsec_nanosecond(),
    }
}

pub fn timestamp_from(value: prost_types::Timestamp) -> Option<Timestamp> {
    Timestamp::new(value.seconds, value.nanos).ok()
}

pub fn interference(zone: &cc::Interference) -> hivelink::Interference {
    hivelink::Interference {
        id: zone.id.to_string(),
        radius_km: zone.radius_km,
        location: Some(location(zone.location)),
        created_at: Some(timestamp(zone.created_at)),
    }
}

pub fn interference_from(
    zone: &hivelink::Interference,
) -> Result<cc::Interference, ConvertError> {
    const MESSAGE: &str = "Interference";
    let id = Uuid::parse_str(&zone.id).map_err(|error| ConvertError {
        message: MESSAGE,
        problem: error.to_string(),
    })?;
    let location = zone
        .location
        .ok_or_else(|| ConvertError::missing(MESSAGE, "location"))?;
    Ok(cc::Interference {
        id,
        radius_km: zone.radius_km,
        location: location_from(location),
        created_at: zone
            .created_at
            .and_then(timestamp_from)
            .unwrap_or_else(Timestamp::now),
    })
}

// ---------- Connection ----------

pub fn connect_ack(response: &cc::ConnectResponse) -> hivelink::ConnectAck {
    let area = response.operational_area;
    hivelink::ConnectAck {
        area: Some(hivelink::OperationalArea {
            center: Some(location(area.initial_location)),
            radius_km: area.radius_km,
            initial_height: area.initial_height,
            speed: area.speed,
            telemetry_interval_ms: area.telemetry_interval_ms,
            ping_interval_ms: area.ping_interval_ms,
        }),
        interferences: response.interferences.iter().map(interference).collect(),
    }
}

/// The initial state from a `ConnectAck` (HM-2).
pub fn connect_ack_from(
    ack: &hivelink::ConnectAck,
) -> Result<(cc::OperationalArea, Vec<cc::Interference>), ConvertError> {
    const MESSAGE: &str = "ConnectAck";
    let area = ack
        .area
        .ok_or_else(|| ConvertError::missing(MESSAGE, "area"))?;
    let center = area
        .center
        .ok_or_else(|| ConvertError::missing(MESSAGE, "area center"))?;
    let zones = ack
        .interferences
        .iter()
        .map(interference_from)
        .collect::<Result<_, _>>()?;
    Ok((
        cc::OperationalArea {
            radius_km: area.radius_km,
            initial_location: location_from(center),
            initial_height: area.initial_height,
            speed: area.speed,
            telemetry_interval_ms: area.telemetry_interval_ms,
            ping_interval_ms: area.ping_interval_ms,
        },
        zones,
    ))
}

// ---------- Telemetry ----------

pub fn telemetry(value: &cc::Telemetry, at: Timestamp) -> hivelink::Telemetry {
    let state = match value.state {
        cc::HiveState::Stop => hivelink::HiveState::Stop,
        cc::HiveState::Move => hivelink::HiveState::Move,
        cc::HiveState::Error => hivelink::HiveState::Error,
    };
    hivelink::Telemetry {
        hive_id: value.hive_id.clone(),
        location: Some(location(value.location)),
        speed: value.speed,
        height: value.height,
        state: state.into(),
        timestamp: Some(timestamp(at)),
    }
}

pub fn telemetry_from(value: hivelink::Telemetry) -> Result<cc::Telemetry, ConvertError> {
    const MESSAGE: &str = "Telemetry";
    let location = value
        .location
        .ok_or_else(|| ConvertError::missing(MESSAGE, "location"))?;
    let state = match value.state() {
        hivelink::HiveState::Stop => cc::HiveState::Stop,
        hivelink::HiveState::Move => cc::HiveState::Move,
        hivelink::HiveState::Error => cc::HiveState::Error,
        hivelink::HiveState::Unspecified => {
            return Err(ConvertError::missing(MESSAGE, "state"));
        },
    };
    Ok(cc::Telemetry {
        hive_id: value.hive_id,
        location: location_from(location),
        speed: value.speed,
        height: value.height,
        state,
    })
}

// ---------- Commands ----------

/// A command from CC, as pushed into the hive's stream.
pub fn command(value: cc::Command, correlation_id: String) -> hivelink::Command {
    use hivelink::command::Kind;

    let kind = match value.kind {
        cc::CommandKind::Move {
            destination,
            height,
        } => Kind::Move(hivelink::Move {
            destination: Some(location(destination)),
            height,
        }),
        cc::CommandKind::Stop { immediately } => {
            Kind::Stop(hivelink::Stop { immediately })
        },
        cc::CommandKind::GetTelemetry => Kind::GetTelemetry(hivelink::GetTelemetry {}),
        cc::CommandKind::SetInterference(zone) => {
            Kind::SetInterference(hivelink::SetInterference {
                interference: Some(interference(&zone)),
            })
        },
        cc::CommandKind::DeleteInterference { id } => {
            Kind::DeleteInterference(hivelink::DeleteInterference {
                interference_id: id.to_string(),
            })
        },
    };
    hivelink::Command {
        correlation_id,
        issued_at: value.issued_at.map(timestamp),
        kind: Some(kind),
    }
}

/// A command from the stream, back in the CC terms the hive works with.
pub fn command_from(value: hivelink::Command) -> Result<cc::Command, ConvertError> {
    use hivelink::command::Kind;
    const MESSAGE: &str = "Command";

    let kind = match value
        .kind
        .ok_or_else(|| ConvertError::missing(MESSAGE, "kind"))?
    {
        Kind::Move(movement) => cc::CommandKind::Move {
            destination: location_from(
                movement
                    .destination
                    .ok_or_else(|| ConvertError::missing(MESSAGE, "destination"))?,
            ),
            height: movement.height,
        },
        Kind::Stop(stop) => cc::CommandKind::Stop {
            immediately: stop.immediately,
        },
        Kind::GetTelemetry(_) => cc::CommandKind::GetTelemetry,
        Kind::SetInterference(set) => {
            cc::CommandKind::SetInterference(interference_from(
                &set.interference
                    .ok_or_else(|| ConvertError::missing(MESSAGE, "interference"))?,
            )?)
        },
        Kind::DeleteInterference(delete) => cc::CommandKind::DeleteInterference {
            id: Uuid::parse_str(&delete.interference_id).map_err(|error| {
                ConvertError {
                    message: MESSAGE,
                    problem: error.to_string(),
                }
            })?,
        },
    };
    Ok(cc::Command {
        issued_at: value.issued_at.and_then(timestamp_from),
        kind,
    })
}

/// Name of a command for logs and metrics.
pub const fn command_name(kind: &cc::CommandKind) -> &'static str {
    match kind {
        cc::CommandKind::Move { .. } => "Move",
        cc::CommandKind::Stop { .. } => "Stop",
        cc::CommandKind::GetTelemetry => "GetTelemetry",
        cc::CommandKind::SetInterference(_) => "SetInterference",
        cc::CommandKind::DeleteInterference { .. } => "DeleteInterference",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zone() -> cc::Interference {
        cc::Interference {
            id: Uuid::from_u128(7),
            radius_km: 1.5,
            location: cc::Location {
                latitude: 48.7,
                longitude: 38.07,
            },
            created_at: "2026-12-05T10:00:00.25Z".parse().unwrap(),
        }
    }

    #[test]
    fn commands_survive_the_round_trip() {
        let kinds = [
            cc::CommandKind::Move {
                destination: cc::Location {
                    latitude: 48.71,
                    longitude: 38.08,
                },
                height: Some(120.0),
            },
            cc::CommandKind::Stop { immediately: false },
            cc::CommandKind::GetTelemetry,
            cc::CommandKind::SetInterference(zone()),
            cc::CommandKind::DeleteInterference {
                id: Uuid::from_u128(7),
            },
        ];
        for kind in kinds {
            let original = cc::Command {
                issued_at: Some("2026-12-05T10:00:00Z".parse().unwrap()),
                kind,
            };

            let proto = command(original.clone(), "42".into());
            assert_eq!(proto.correlation_id, "42");

            assert_eq!(command_from(proto).unwrap(), original);
        }
    }

    #[test]
    fn connect_ack_survives_the_round_trip() {
        let response = cc::ConnectResponse {
            connect_result: true,
            operational_area: cc::OperationalArea {
                radius_km: 5.0,
                initial_location: cc::Location {
                    latitude: 48.69,
                    longitude: 38.06,
                },
                initial_height: 1.0,
                speed: 5.0,
                telemetry_interval_ms: 30_000,
                ping_interval_ms: 15_000,
            },
            interferences: vec![zone()],
        };

        let (area, zones) = connect_ack_from(&connect_ack(&response)).unwrap();

        assert_eq!(area, response.operational_area);
        assert_eq!(zones, response.interferences);
    }

    #[test]
    fn telemetry_survives_the_round_trip() {
        let original = cc::Telemetry {
            hive_id: "1".into(),
            location: cc::Location {
                latitude: 48.7,
                longitude: 38.0,
            },
            speed: 5.0,
            height: 1.0,
            state: cc::HiveState::Error,
        };

        assert_eq!(
            telemetry_from(telemetry(&original, Timestamp::now())).unwrap(),
            original
        );
    }

    #[test]
    fn missing_fields_are_reported() {
        let move_without_destination = hivelink::Command {
            correlation_id: "1".into(),
            issued_at: None,
            kind: Some(hivelink::command::Kind::Move(hivelink::Move {
                destination: None,
                height: None,
            })),
        };

        let error = command_from(move_without_destination).unwrap_err();

        assert_eq!(error.to_string(), "invalid Command: no destination");
    }
}
