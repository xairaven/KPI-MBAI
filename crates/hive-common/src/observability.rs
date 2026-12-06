//! Logs, traces and metrics.
//!
//! Logs always go to stdout; the level comes from `RUST_LOG` (default `info`).
//! When `OTEL_EXPORTER_OTLP_ENDPOINT` is set (e.g. `http://localhost:4318`),
//! all three OpenTelemetry signals are also exported over OTLP/HTTP:
//!
//! - **traces**: `tracing` spans of our crates, via `tracing-opentelemetry`;
//! - **logs**: `tracing` events, via `opentelemetry-appender-tracing`, with the
//!   trace and span IDs of the span they were written in;
//! - **metrics**: instruments created with [`opentelemetry::global::meter`].
//!
//! The exporters read the standard `OTEL_*` variables themselves
//! (`OTEL_METRIC_EXPORT_INTERVAL`, `OTEL_EXPORTER_OTLP_HEADERS`, …).

use opentelemetry::{KeyValue, global, trace::TracerProvider as _};
use opentelemetry_appender_tracing::layer::OpenTelemetryTracingBridge;
use opentelemetry_otlp::{ExporterBuildError, LogExporter, MetricExporter, SpanExporter};
use opentelemetry_sdk::{
    Resource, logs::SdkLoggerProvider, metrics::SdkMeterProvider,
    propagation::TraceContextPropagator, trace::SdkTracerProvider,
};
use tracing::Metadata;
use tracing_subscriber::{
    EnvFilter, Layer, filter::filter_fn, fmt, layer::SubscriberExt,
    util::SubscriberInitExt,
};

/// Bucket bounds for latency histograms, s: 1 ms … 10 s. The SDK default goes
/// up to 10 000 and would put every call of ours into its first bucket.
pub const LATENCY_BUCKETS_S: [f64; 13] = [
    0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

/// Log level used when `RUST_LOG` is not set.
const DEFAULT_FILTER: &str = "info";
/// Enables OTLP export when set.
const ENDPOINT_ENV: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";

/// Who is reporting: becomes the OpenTelemetry resource of every signal.
#[derive(Debug, Clone)]
pub struct Service {
    /// `service.name`, e.g. `hivemind`.
    pub name: &'static str,
    /// `service.version`.
    pub version: &'static str,
    /// `service.instance.id`, e.g. the hive ID; tells hives apart in Grafana.
    pub instance: String,
}

/// Keeps the exporters alive; dropping it flushes what is left in the buffers.
#[must_use = "dropping the guard stops exporting telemetry"]
pub struct Observability {
    providers: Option<Providers>,
}

struct Providers {
    tracer: SdkTracerProvider,
    meter: SdkMeterProvider,
    logger: SdkLoggerProvider,
}

impl Drop for Observability {
    fn drop(&mut self) {
        let Some(providers) = self.providers.take() else {
            return;
        };
        // The subscriber may be gone at this point, so report to stderr.
        let results = [
            ("traces", providers.tracer.shutdown()),
            ("metrics", providers.meter.shutdown()),
            ("logs", providers.logger.shutdown()),
        ];
        for (signal, result) in results {
            if let Err(error) = result {
                eprintln!("Failed to flush {signal}: {error}");
            }
        }
    }
}

/// Initializes logging and, if `OTEL_EXPORTER_OTLP_ENDPOINT` is set, OTLP export.
///
/// If the exporters cannot be built, the service still runs with stdout logs
/// only: observability must not take the service down.
pub fn init(service: &Service) -> Observability {
    // Before any HTTP client: the OTLP exporters build their own.
    crate::crypto::install_provider();
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(DEFAULT_FILTER));
    let registry = tracing_subscriber::registry()
        .with(filter)
        .with(fmt::layer());

    if std::env::var_os(ENDPOINT_ENV).is_none() {
        registry.init();
        return Observability { providers: None };
    }

    let providers = match Providers::build(service) {
        Ok(providers) => providers,
        Err(error) => {
            registry.init();
            tracing::error!(%error, "OTLP export disabled: exporter failed to start");
            return Observability { providers: None };
        },
    };

    global::set_text_map_propagator(TraceContextPropagator::new());
    global::set_meter_provider(providers.meter.clone());

    let traces = tracing_opentelemetry::layer()
        .with_tracer(providers.tracer.tracer(service.name))
        .with_filter(filter_fn(is_own_code));
    let logs = OpenTelemetryTracingBridge::new(&providers.logger)
        .with_filter(filter_fn(|metadata| !is_export_machinery(metadata)));
    registry.with(traces).with(logs).init();

    tracing::info!(endpoint = ?std::env::var(ENDPOINT_ENV).ok(), "exporting telemetry over OTLP");
    Observability {
        providers: Some(providers),
    }
}

impl Providers {
    fn build(service: &Service) -> Result<Self, ExporterBuildError> {
        let resource = Resource::builder()
            .with_service_name(service.name)
            .with_attributes([
                KeyValue::new("service.version", service.version),
                KeyValue::new("service.instance.id", service.instance.clone()),
            ])
            .build();

        // Each signal is buffered in memory and sent by a background thread.
        let tracer = SdkTracerProvider::builder()
            .with_batch_exporter(SpanExporter::builder().with_http().build()?)
            .with_resource(resource.clone())
            .build();
        let meter = SdkMeterProvider::builder()
            .with_periodic_exporter(MetricExporter::builder().with_http().build()?)
            .with_resource(resource.clone())
            .build();
        let logger = SdkLoggerProvider::builder()
            .with_batch_exporter(LogExporter::builder().with_http().build()?)
            .with_resource(resource)
            .build();

        Ok(Self {
            tracer,
            meter,
            logger,
        })
    }
}

/// Spans of our own crates only; spans of libraries (hyper, h2, tonic) would
/// flood the traces and include the export requests themselves.
fn is_own_code(metadata: &Metadata<'_>) -> bool {
    let target = metadata.target();
    target.starts_with("hivemind")
        || target.starts_with("cc_gateway")
        || target.starts_with("hive_")
}

/// Logs of the crates that send the telemetry: exporting them would make each
/// export produce new logs to export.
fn is_export_machinery(metadata: &Metadata<'_>) -> bool {
    const PREFIXES: [&str; 5] = ["opentelemetry", "hyper", "reqwest", "h2", "tower"];
    PREFIXES
        .iter()
        .any(|prefix| metadata.target().starts_with(prefix))
}
