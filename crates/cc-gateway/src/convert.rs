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
