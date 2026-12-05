//! Commands sent by Communication Control to a hive (`POST /api/v1/command`).
//!
//! Two formats are accepted:
//! - the real CC: discriminator `commandType`, PascalCase fields, e.g.
//!   `{"commandType": "Move", "Destination": {...}, "CommandType": 2, "Timestamp": "..."}`;
//! - the course PDF: `{"commandType": "Move", "commandPayload": {"Lat", "Lon", "Height"},
//!   "timestamp": "..."}`, plus `GetTelemetry`, which the real CC never sends.
//!
//! JSON is first parsed into a raw form holding the fields of both formats,
//! then validated into one [`Command`].

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, de::Error as _};
use uuid::Uuid;

use super::{Interference, Location, time};

/// A validated command.
#[derive(Debug, Clone, PartialEq)]
pub struct Command {
    /// When CC issued the command; `None` if it was not sent.
    pub issued_at: Option<DateTime<Utc>>,
    pub kind: CommandKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CommandKind {
    /// HM-5. `height` exists only in the PDF format.
    Move {
        destination: Location,
        height: Option<f64>,
    },
    /// HM-6.
    Stop { immediately: bool },
    /// HM-7.
    GetTelemetry,
    /// Add or replace an EW zone.
    SetInterference(Interference),
    /// Remove an EW zone.
    DeleteInterference { id: Uuid },
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CommandError {
    #[error("Move has neither Destination nor commandPayload")]
    MissingDestination,
    #[error("invalid timestamp {0:?}")]
    InvalidTimestamp(String),
}

impl<'de> Deserialize<'de> for Command {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawCommand::deserialize(deserializer)?;
        Self::try_from_raw(raw).map_err(D::Error::custom)
    }
}

impl Command {
    fn try_from_raw(raw: RawCommand) -> Result<Self, CommandError> {
        let (timestamp, kind) = match raw {
            RawCommand::Move(raw) => {
                let (destination, height) = match (raw.destination, raw.payload) {
                    (Some(destination), payload) => {
                        (destination, payload.and_then(|payload| payload.height))
                    },
                    (None, Some(payload)) => (
                        Location {
                            latitude: payload.lat,
                            longitude: payload.lon,
                        },
                        payload.height,
                    ),
                    (None, None) => return Err(CommandError::MissingDestination),
                };
                (
                    raw.timestamp,
                    CommandKind::Move {
                        destination,
                        height,
                    },
                )
            },
            RawCommand::Stop(raw) => (
                raw.timestamp,
                // The PDF Stop has no payload: stop right away.
                CommandKind::Stop {
                    immediately: raw.stop_immediately.unwrap_or(true),
                },
            ),
            RawCommand::GetTelemetry(raw) => (raw.timestamp, CommandKind::GetTelemetry),
            RawCommand::SetInterference(raw) => (
                raw.timestamp,
                CommandKind::SetInterference(raw.interference),
            ),
            RawCommand::DeleteInterference(raw) => (
                raw.timestamp,
                CommandKind::DeleteInterference {
                    id: raw.interference_id,
                },
            ),
        };

        let issued_at = timestamp
            .map(|text| {
                time::lenient::parse(&text).ok_or(CommandError::InvalidTimestamp(text))
            })
            .transpose()?;

        Ok(Self { issued_at, kind })
    }
}

/// Fields of both formats. Unknown fields (e.g. the numeric `CommandType`)
/// are ignored.
#[derive(Deserialize)]
#[serde(tag = "commandType")]
enum RawCommand {
    Move(RawMove),
    Stop(RawStop),
    GetTelemetry(RawEmpty),
    SetInterference(RawSetInterference),
    DeleteInterference(RawDeleteInterference),
}

#[derive(Deserialize)]
struct RawMove {
    #[serde(rename = "Destination")]
    destination: Option<Location>,
    #[serde(rename = "commandPayload")]
    payload: Option<PdfMovePayload>,
    #[serde(rename = "Timestamp", alias = "timestamp")]
    timestamp: Option<String>,
}

#[derive(Deserialize)]
struct PdfMovePayload {
    #[serde(rename = "Lat", alias = "lat")]
    lat: f64,
    #[serde(rename = "Lon", alias = "lon", alias = "Long")]
    lon: f64,
    #[serde(rename = "Height", alias = "height")]
    height: Option<f64>,
}

#[derive(Deserialize)]
struct RawStop {
    #[serde(rename = "StopImmediately")]
    stop_immediately: Option<bool>,
    #[serde(rename = "Timestamp", alias = "timestamp")]
    timestamp: Option<String>,
}

#[derive(Deserialize)]
struct RawEmpty {
    #[serde(rename = "Timestamp", alias = "timestamp")]
    timestamp: Option<String>,
}

#[derive(Deserialize)]
struct RawSetInterference {
    #[serde(rename = "Interference")]
    interference: Interference,
    #[serde(rename = "Timestamp", alias = "timestamp")]
    timestamp: Option<String>,
}

#[derive(Deserialize)]
struct RawDeleteInterference {
    #[serde(rename = "InterferenceId")]
    interference_id: Uuid,
    #[serde(rename = "Timestamp", alias = "timestamp")]
    timestamp: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(json: &str) -> Command {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn move_from_real_cc() {
        let command = parse(
            r#"{"commandType": "Move", "Destination": {"Latitude": 48.7, "Longitude": 38.07},
                "CommandType": 2, "Timestamp": "2026-12-05T12:00:00.5+02:00"}"#,
        );

        assert_eq!(
            command.kind,
            CommandKind::Move {
                destination: Location {
                    latitude: 48.7,
                    longitude: 38.07
                },
                height: None,
            }
        );
        assert_eq!(
            command.issued_at.unwrap().to_rfc3339(),
            "2026-12-05T10:00:00.500+00:00"
        );
    }

    #[test]
    fn move_from_pdf() {
        let command = parse(
            r#"{"commandType": "Move", "commandPayload": {"Lat": 48.7, "Lon": 38.07, "Height": 120},
                "timestamp": "2026-12-05T10:00:00Z"}"#,
        );

        assert_eq!(
            command.kind,
            CommandKind::Move {
                destination: Location {
                    latitude: 48.7,
                    longitude: 38.07
                },
                height: Some(120.0),
            }
        );
    }

    #[test]
    fn move_without_destination_is_rejected() {
        let result = serde_json::from_str::<Command>(r#"{"commandType": "Move"}"#);

        assert!(result.unwrap_err().to_string().contains("Destination"));
    }

    #[test]
    fn stop_from_real_cc_and_pdf() {
        let real = parse(
            r#"{"commandType": "Stop", "StopImmediately": false, "CommandType": 1}"#,
        );
        let pdf = parse(r#"{"commandType": "Stop", "commandPayload": null}"#);

        assert_eq!(real.kind, CommandKind::Stop { immediately: false });
        assert_eq!(pdf.kind, CommandKind::Stop { immediately: true });
        assert_eq!(pdf.issued_at, None);
    }

    #[test]
    fn get_telemetry_from_pdf() {
        let command = parse(r#"{"commandType": "GetTelemetry", "commandPayload": null}"#);

        assert_eq!(command.kind, CommandKind::GetTelemetry);
    }

    #[test]
    fn set_and_delete_interference_from_real_cc() {
        let set = parse(
            r#"{"commandType": "SetInterference", "CommandType": 4,
                "Interference": {"Id": "5f0c2a52-9d3e-4c0e-9a51-0c1f3b8f6a11", "RadiusKM": 1,
                                 "Location": {"Latitude": 48.7, "Longitude": 38.07},
                                 "CreatedAt": "2026-12-05T10:00:00Z"}}"#,
        );
        let delete = parse(
            r#"{"commandType": "DeleteInterference", "CommandType": 5,
                "InterferenceId": "5f0c2a52-9d3e-4c0e-9a51-0c1f3b8f6a11"}"#,
        );

        let CommandKind::SetInterference(zone) = set.kind else {
            panic!("expected SetInterference, got {:?}", set.kind);
        };
        assert_eq!(
            zone.id,
            Uuid::from_u128(0x5f0c_2a52_9d3e_4c0e_9a51_0c1f_3b8f_6a11)
        );
        assert_eq!(delete.kind, CommandKind::DeleteInterference { id: zone.id });
    }

    #[test]
    fn unknown_command_type_is_rejected() {
        assert!(serde_json::from_str::<Command>(r#"{"commandType": "None"}"#).is_err());
        assert!(serde_json::from_str::<Command>(r#"{"commandType": "Fly"}"#).is_err());
    }

    #[test]
    fn invalid_timestamp_is_rejected() {
        let result = serde_json::from_str::<Command>(
            r#"{"commandType": "Stop", "Timestamp": "soon"}"#,
        );

        assert!(result.unwrap_err().to_string().contains("timestamp"));
    }
}
