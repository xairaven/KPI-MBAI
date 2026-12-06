//! APM metrics of the hive, exported over OTLP with the traces and logs
//! (see `hive_common::observability`); without an OTLP endpoint they are
//! no-ops.
//!
//! - `hive.cc.request.duration{operation, outcome}`: every call to CC
//!   (connect, ping, telemetry), directly or through the gateway;
//! - `hive.commands{command, outcome}`: commands executed or refused;
//! - gauges read from the state at every export: `hive.state` (0 Connecting,
//!   1 Stop, 2 Move, 3 Error — the CC numbers), `hive.failed_pings`,
//!   `hive.route.remaining` (km), `hive.speed` (km/h), `hive.zones`.

use std::{sync::LazyLock, time::Duration};

use hive_common::observability::LATENCY_BUCKETS_S;
use opentelemetry::{
    KeyValue, global,
    metrics::{Counter, Histogram, ObservableGauge},
};

use crate::state::{Connection, SharedHive};

struct Instruments {
    cc_duration: Histogram<f64>,
    commands: Counter<u64>,
}

/// Created on first use, after `observability::init` set the meter provider.
static INSTRUMENTS: LazyLock<Instruments> = LazyLock::new(|| {
    let meter = global::meter("hivemind");
    Instruments {
        cc_duration: meter
            .f64_histogram("hive.cc.request.duration")
            .with_unit("s")
            .with_description("Calls to Communication Control")
            .with_boundaries(LATENCY_BUCKETS_S.to_vec())
            .build(),
        commands: meter
            .u64_counter("hive.commands")
            .with_description("Commands from Communication Control")
            .build(),
    }
});

/// A call to CC took `elapsed` and ended with `outcome`.
pub fn cc_request(operation: &'static str, outcome: &'static str, elapsed: Duration) {
    INSTRUMENTS.cc_duration.record(
        elapsed.as_secs_f64(),
        &[
            KeyValue::new("operation", operation),
            KeyValue::new("outcome", outcome),
        ],
    );
}

pub fn command(command: &'static str, outcome: &'static str) {
    INSTRUMENTS.commands.add(
        1,
        &[
            KeyValue::new("command", command),
            KeyValue::new("outcome", outcome),
        ],
    );
}

/// Gauges that read `hive` whenever metrics are exported. Keep the returned
/// handles alive as long as the hive runs.
pub fn observe(hive: &SharedHive) -> Vec<Gauge> {
    let meter = global::meter("hivemind");
    let state = hive.clone();
    let pings = hive.clone();
    let remaining = hive.clone();
    let speed = hive.clone();
    let zones = hive.clone();
    vec![
        Gauge::Integer(
            meter
                .u64_observable_gauge("hive.state")
                .with_description("0 Connecting, 1 Stop, 2 Move, 3 Error")
                .with_callback(move |gauge| {
                    let value = state.update(|hive| match hive.connection {
                        Connection::Connecting => 0,
                        _ => u64::from(u8::from(hive.reported_state())),
                    });
                    gauge.observe(value, &[]);
                })
                .build(),
        ),
        Gauge::Integer(
            meter
                .u64_observable_gauge("hive.failed_pings")
                .with_description("Pings to CC failed in a row (10 → Error)")
                .with_callback(move |gauge| {
                    gauge.observe(u64::from(pings.update(|hive| hive.failed_pings)), &[]);
                })
                .build(),
        ),
        Gauge::Float(
            meter
                .f64_observable_gauge("hive.route.remaining")
                .with_unit("km")
                .with_description("Distance left along the route")
                .with_callback(move |gauge| {
                    gauge.observe(remaining.update(|hive| hive.remaining_km()), &[]);
                })
                .build(),
        ),
        Gauge::Float(
            meter
                .f64_observable_gauge("hive.speed")
                .with_unit("km/h")
                .with_callback(move |gauge| {
                    let value =
                        speed.update(|hive| hive.telemetry().map_or(0.0, |t| t.speed));
                    gauge.observe(value, &[]);
                })
                .build(),
        ),
        Gauge::Integer(
            meter
                .u64_observable_gauge("hive.zones")
                .with_description("EW zones the hive knows")
                .with_callback(move |gauge| {
                    let count = zones.update(|hive| hive.zones.len());
                    gauge.observe(u64::try_from(count).unwrap_or(u64::MAX), &[]);
                })
                .build(),
        ),
    ]
}

/// A registered gauge; dropping it stops nothing, but keeping it documents
/// that the callback lives as long as the hive.
#[derive(Debug)]
pub enum Gauge {
    Integer(ObservableGauge<u64>),
    Float(ObservableGauge<f64>),
}
