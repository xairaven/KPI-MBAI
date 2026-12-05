//! JSON of the lecturer's Communication Control (CC).
//!
//! Source of truth: `DevOpsProject.Shared/Models` in the lecturer's repository
//! (`infra/hiveemulator/upstream`). System.Text.Json with naming policy `null`,
//! so every field is PascalCase; enums are numbers.

mod command;
mod time;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub use command::{Command, CommandError, CommandKind};

/// A point on the map, degrees.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Location {
    pub latitude: f64,
    pub longitude: f64,
}

/// `HiveMindState` of CC. Only the states a hive reports about itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "u8", try_from = "u8")]
pub enum HiveState {
    Stop = 1,
    Move = 2,
    Error = 3,
}

impl From<HiveState> for u8 {
    fn from(state: HiveState) -> Self {
        state as Self
    }
}

#[derive(Debug, thiserror::Error)]
#[error("unknown hive state {0}")]
pub struct UnknownHiveState(u8);

impl TryFrom<u8> for HiveState {
    type Error = UnknownHiveState;

    #[expect(
        clippy::use_self,
        reason = "`Self::Error` would clash with the associated error type"
    )]
    fn try_from(value: u8) -> Result<Self, UnknownHiveState> {
        match value {
            1 => Ok(Self::Stop),
            2 => Ok(Self::Move),
            3 => Ok(HiveState::Error),
            other => Err(UnknownHiveState(other)),
        }
    }
}

/// `POST /api/v1/hive/connect` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ConnectRequest {
    /// Scheme CC uses to call the hive back: `http` or `https`.
    pub hive_schema: String,
    /// Host CC calls back; must be reachable from CC.
    #[serde(rename = "HiveIP")]
    pub hive_ip: String,
    pub hive_port: u16,
    #[serde(rename = "HiveID")]
    pub hive_id: String,
}

/// `POST /api/v1/hive/connect` response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ConnectResponse {
    pub connect_result: bool,
    pub operational_area: OperationalArea,
    #[serde(default)]
    pub interferences: Vec<Interference>,
}

/// Initial state of the hive (HM-2). The area is a circle around
/// `initial_location`, not a polygon.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct OperationalArea {
    #[serde(rename = "RadiusKM")]
    pub radius_km: f64,
    pub initial_location: Location,
    pub initial_height: f64,
    pub speed: f64,
    pub telemetry_interval_ms: u32,
    pub ping_interval_ms: u32,
}

/// An EW (electronic warfare) zone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Interference {
    pub id: Uuid,
    #[serde(rename = "RadiusKM")]
    pub radius_km: f64,
    pub location: Location,
    #[serde(with = "time::lenient")]
    pub created_at: DateTime<Utc>,
}

/// `POST /api/v1/hive/telemetry` request. Also the body of the hive's answer
/// to a command (PDF protocol: "the hive answers with its telemetry").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Telemetry {
    #[serde(rename = "HiveID")]
    pub hive_id: String,
    pub location: Location,
    pub speed: f64,
    pub height: f64,
    pub state: HiveState,
}

/// `POST /api/v1/hive/telemetry` response (200). CC answers 404 when it does
/// not know the hive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct TelemetryResponse {
    #[serde(with = "time::lenient")]
    pub timestamp: DateTime<Utc>,
}

/// Answer of the hive's `GET /api/v1/ping` (HM-8): the PDF fields in the
/// PascalCase style of the rest of the system.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct PingResponse {
    pub status: String,
    pub timestamp: DateTime<Utc>,
    #[serde(rename = "HiveID")]
    pub hive_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn connect_request_uses_cc_field_names() {
        let request = ConnectRequest {
            hive_schema: "http".into(),
            hive_ip: "cc-gateway".into(),
            hive_port: 6001,
            hive_id: "1".into(),
        };

        let value = serde_json::to_value(&request).unwrap();

        assert_eq!(
            value,
            json!({"HiveSchema": "http", "HiveIP": "cc-gateway", "HivePort": 6001, "HiveID": "1"})
        );
    }

    #[test]
    fn connect_response_from_cc() {
        let body = r#"{
            "ConnectResult": true,
            "OperationalArea": {
                "RadiusKM": 5,
                "InitialLocation": {"Latitude": 48.69719, "Longitude": 38.066246},
                "InitialHeight": 1, "Speed": 5,
                "TelemetryIntervalMs": 30000, "PingIntervalMs": 15000
            },
            "Interferences": [{
                "Id": "5f0c2a52-9d3e-4c0e-9a51-0c1f3b8f6a11",
                "RadiusKM": 1.5,
                "Location": {"Latitude": 48.7, "Longitude": 38.07},
                "CreatedAt": "2026-12-05T10:15:30.1234567Z"
            }]
        }"#;

        let response: ConnectResponse = serde_json::from_str(body).unwrap();

        assert!(response.connect_result);
        assert!((response.operational_area.radius_km - 5.0).abs() < f64::EPSILON);
        assert_eq!(response.operational_area.telemetry_interval_ms, 30_000);
        assert_eq!(response.interferences.len(), 1);
        assert!((response.interferences[0].radius_km - 1.5).abs() < f64::EPSILON);
    }

    #[test]
    fn telemetry_state_is_a_number() {
        let telemetry = Telemetry {
            hive_id: "1".into(),
            location: Location {
                latitude: 48.7,
                longitude: 38.0,
            },
            speed: 5.0,
            height: 1.0,
            state: HiveState::Move,
        };

        let value = serde_json::to_value(&telemetry).unwrap();

        assert_eq!(value["State"], json!(2));
        assert_eq!(value["HiveID"], json!("1"));
        assert_eq!(
            value["Location"],
            json!({"Latitude": 48.7, "Longitude": 38.0})
        );
    }

    #[test]
    fn unknown_state_is_rejected() {
        let body = r#"{"HiveID": "1", "Location": {"Latitude": 0, "Longitude": 0},
                       "Speed": 0, "Height": 0, "State": 4}"#;

        assert!(serde_json::from_str::<Telemetry>(body).is_err());
    }

    #[test]
    fn telemetry_response_with_local_offset() {
        // CC fills it with DateTime.Now, which carries the local offset.
        let body = r#"{"Timestamp": "2026-12-05T12:15:30.1234567+02:00"}"#;

        let response: TelemetryResponse = serde_json::from_str(body).unwrap();

        assert_eq!(
            response.timestamp.to_rfc3339(),
            "2026-12-05T10:15:30.123456700+00:00"
        );
    }
}
