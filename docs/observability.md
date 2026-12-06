# Observability

Both services log to stdout (level from `RUST_LOG`, default `info`). With
`OTEL_EXPORTER_OTLP_ENDPOINT` set, they also export all three OpenTelemetry
signals over OTLP/HTTP (`crates/hive-common/src/observability.rs`):

| Signal | What | Backend in Grafana LGTM |
|---|---|---|
| Traces | spans of our crates (`hive{hive_id}`, `session{hive_id}`, …) | Tempo |
| Logs | every log line, with the `trace_id` of its span | Loki |
| Metrics | the instruments below | Prometheus |

Every signal carries `service.name` (`hivemind`, `cc-gateway`),
`service.version` and `service.instance.id` (the hive ID); in Prometheus they
become the labels `job` and `instance`.

## Local stack

```bash
just observability-up            # Grafana on http://localhost:3000 (admin / admin)
OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4318 OTEL_METRIC_EXPORT_INTERVAL=5000 \
  HIVEMIND_CONFIG=config/hivemind.example.toml cargo run -p hivemind
```

The dashboard **HiveMind Emulator** (`infra/observability/dashboards/hivemind.json`)
is provisioned automatically: Dashboards → HiveMind Emulator.

## Metrics (APM)

Latency histograms use buckets from 1 ms to 10 s
(`hive_common::observability::LATENCY_BUCKETS_S`), the same in both services.

### hivemind

| Metric (Prometheus name) | Kind | Labels | Meaning |
|---|---|---|---|
| `hive.cc.request.duration` (`hive_cc_request_duration_seconds`) | histogram | `operation`: connect, ping, telemetry; `outcome`: ok, error, forgotten | every call to CC, through the gateway or directly |
| `hive.commands` (`hive_commands_total`) | counter | `command`, `outcome`: ok, refused | commands from CC |
| `hive.state` | gauge | | 0 Connecting, 1 Stop, 2 Move, 3 Error |
| `hive.failed_pings` | gauge | | pings to CC failed in a row (10 → Error, HM-9) |
| `hive.route.remaining` (`hive_route_remaining_km`) | gauge | | distance left along the route around the EW zones |
| `hive.speed` (`hive_speed_km_per_hour`) | gauge | | current speed (0 when standing) |
| `hive.zones` | gauge | | EW zones the hive knows |

### cc-gateway

| Metric (Prometheus name) | Kind | Labels | Meaning |
|---|---|---|---|
| `gateway.command.duration` (`gateway_command_duration_seconds`) | histogram | `command`, `status` (HTTP code to CC) | CC → gateway → hive → CC, request-reply (CC-11) |
| `gateway.cc.request.duration` (`gateway_cc_request_duration_seconds`) | histogram | `operation`: connect, telemetry, probe; `outcome`: ok, not_found, error | the gateway's own calls to CC |
| `gateway.sessions` | gauge | | hives with an open HiveLink session |

## Dashboard

| Row | Panels |
|---|---|
| Hives | sessions; state timeline (Connecting / Stop / Move / Error); distance to the destination; failed pings with the threshold 10; speed; EW zones |
| APM | command latency p50/p95 by command; commands per second by HTTP status; hive → CC latency p95 by operation; hive → CC failures per second; gateway → CC latency p95; commands executed by hives; telemetry sent per second |
| Logs | warnings and errors of both services (Loki) |

The variable `$hive` filters the hive panels by hive ID.
