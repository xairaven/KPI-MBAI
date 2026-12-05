//! Between the CC JSON types and the HiveLink protobuf types.

use hive_protocol::{cc, hivelink};
use tonic::Status;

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

pub fn interference(zone: &cc::Interference) -> hivelink::Interference {
    hivelink::Interference {
        id: zone.id.to_string(),
        radius_km: zone.radius_km,
        location: Some(location(zone.location)),
        created_at: Some(timestamp(zone.created_at)),
    }
}

pub const fn location(value: cc::Location) -> hivelink::Location {
    hivelink::Location {
        latitude: value.latitude,
        longitude: value.longitude,
    }
}

pub fn timestamp(value: jiff::Timestamp) -> prost_types::Timestamp {
    prost_types::Timestamp {
        seconds: value.as_second(),
        nanos: value.subsec_nanosecond(),
    }
}

/// Telemetry from a hive, checked before it goes to CC.
pub fn telemetry(value: hivelink::Telemetry) -> Result<cc::Telemetry, Status> {
    let location = value
        .location
        .ok_or_else(|| Status::invalid_argument("telemetry without location"))?;
    let state = match value.state() {
        hivelink::HiveState::Stop => cc::HiveState::Stop,
        hivelink::HiveState::Move => cc::HiveState::Move,
        hivelink::HiveState::Error => cc::HiveState::Error,
        hivelink::HiveState::Unspecified => {
            return Err(Status::invalid_argument("telemetry without state"));
        },
    };
    Ok(cc::Telemetry {
        hive_id: value.hive_id,
        location: cc::Location {
            latitude: location.latitude,
            longitude: location.longitude,
        },
        speed: value.speed,
        height: value.height,
        state,
    })
}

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
