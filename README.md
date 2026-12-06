# HiveMind Emulator

Labs of the course «Інтеграція застосувань на основі мікросервісного підходу» (Microservice-Based Application Integration), KPI.

**Author:** Kovalov Oleksandr, group ІМ-51мн

An emulator of a drone swarm (hive) in Rust for the lecturer's
[Hive Emulator](https://gitlab.com/kzotkin/hiveemulator). A hive connects to Communication
Control (CC), executes its commands, flies around electronic warfare (EW) zones and reports
its telemetry. Hives talk to CC either over **gRPC with mutual TLS** through a protocol
gateway or **directly over HTTP(S)**, like the lecturer's hive.

![Component diagram](docs/diagrams/png/component.png)

## Features

- **Two transports.** The gRPC transport is a `HiveLink` bidirectional stream to `cc-gateway`,
  which translates it to CC's HTTP API. The direct transport talks HTTP(S) to CC and exposes
  the command endpoint itself. Everything except the link is shared.
- **Protocol gateway.** `cc-gateway` registers each hive in CC with its own callback port
  (CC sends no hive ID in commands). It forwards commands with request-reply over the stream,
  using correlation IDs, and pings the hives.
- **mTLS.** Hives and the gateway use certificates from a private CA (`hive-certs`).
  The gateway checks that the client certificate's CN equals the hive ID.
- **Requirements HM-1 … HM-9:**
  - connecting with exponential backoff and jitter, retried without limit;
  - the initial state from CC;
  - telemetry on schedule and on request;
  - Move, Stop, GetTelemetry and EW zone commands;
  - ping both ways, and 10 failed pings → `Error` → reconnect;
  - when CC forgets a hive (404), the hive reconnects without interrupting the flight.
- **Movement.** Each tick the hive flies `speed × dt` along the great circle.
- **EW zone avoidance.** A* over a visibility graph around the inflated zones. The route is
  replanned when the zones change. See the comparison with other algorithms in
  [docs/avoidance.md](docs/avoidance.md).
- **Observability.** Traces, metrics and logs go over OpenTelemetry (OTLP) to Grafana LGTM.
  A dashboard is provisioned with APM metrics: latency percentiles, failures, hive state.
- **Configuration.** Layered: a TOML file, overridden by environment variables.
- **Deployment.** Distroless container images are built by GitHub Actions and published
  to GHCR. The whole system runs in Docker Compose, and the cloud (AWS + Azure) is set up
  with OpenTofu.

## Architecture

| Component | Role |
|---|---|
| `hivemind` | The hive: link to CC (gRPC or HTTP), state, movement, route with EW avoidance, telemetry, local HTTP API |
| `cc-gateway` | `HiveLink` gRPC server with mTLS on one side, CC's HTTP protocol on the other; one callback port per hive |
| `hive-protocol` | Wire types: CC JSON (both the real CC format and the course PDF one) and the gRPC contract |
| `hive-common` | Logging and OpenTelemetry setup, graceful shutdown |
| `hive-certs` | Library and CLI: development CA, gateway and hive certificates |

More documentation:

- [Protocol](docs/protocol.md): both transports, `HiveLink`, how commands, telemetry and pings flow.
- [Hive Emulator protocol](docs/hive-emulator-protocol.md): what the lecturer's CC actually sends and accepts.
- [EW zone avoidance](docs/avoidance.md): algorithms compared, measurements.
- [Observability](docs/observability.md): metrics and the dashboard.
- [Diagrams](docs/diagrams): PlantUML sources and PNGs (component, sequence, hive state, WBS, deployment).
- gRPC contract: [`proto/hivelink/v1/hivelink.proto`](proto/hivelink/v1/hivelink.proto).

## Repository layout

```
crates/            Rust workspace: hivemind, cc-gateway, hive-protocol, hive-common, hive-certs
proto/             HiveLink gRPC contract
config/            example configurations of the hive and the gateway
Dockerfile         one multi-stage Dockerfile for both services (--target hivemind | cc-gateway)
infra/compose.yml  the whole system in Docker Compose
infra/hiveemulator lecturer's system: Redis, Communication Control, map (git submodule + compose)
infra/observability Grafana LGTM and the provisioned dashboard
infra/cloud        OpenTofu: AWS (CC, map, gateway) + Azure Container Apps (hives)
docs/              protocol, avoidance, observability, diagrams
```

## Running locally

Requirements:
- Docker with Compose;
- [`just`](https://github.com/casey/just);
- `protoc` (for example `protobuf-compiler` + `protobuf-devel` / `libprotobuf-dev`);
- Rust 1.100 (`rust-toolchain.toml` installs it).

```bash
git clone --recurse-submodules https://github.com/xairaven/KPI-MBAI
cd KPI-MBAI
just certs   # once: CA, gateway and hive certificates in certs/
just up      # CC, Redis, map, cc-gateway, three hives, Grafana LGTM
```

Hives 1 and 2 connect through the gateway (gRPC + mTLS), hive 3 connects directly over HTTP.

| What | Address |
|---|---|
| Lecturer's map | http://localhost:8081 |
| Communication Control (Swagger UI) | http://localhost:8080/swagger |
| Grafana (dashboard *HiveMind Emulator*) | http://localhost:3000 (`admin` / `admin`) |
| cc-gateway (HiveLink) | `https://localhost:50051` |

Commands go through CC's client API, for example:

```bash
curl -X PATCH http://localhost:8080/api/v1/client/hive -H 'Content-Type: application/json' \
  -d '{"Hives":["1"],"Destination":{"Latitude":48.70,"Longitude":38.06}}'
curl -X POST http://localhost:8080/api/v1/client/hive/stop -H 'Content-Type: application/json' \
  -d '{"Hives":["1"]}'
```

`just logs` follows the logs, and `just down` stops everything.

A hive can also run with cargo against the containers, for example while debugging:

```bash
just emulator-up        # only the lecturer's system
just observability-up   # only Grafana LGTM
cp config/hivemind.example.toml config/hivemind.toml
just hive               # HIVEMIND_CONFIG=config/hivemind.toml cargo run -p hivemind
```

### Configuration

Both services read a TOML file and then environment variables. The file is
`$HIVEMIND_CONFIG` / `$GATEWAY_CONFIG`, by default `config/hivemind.toml` /
`config/gateway.toml`. Variables use the prefix `HIVEMIND_` / `GATEWAY_` and `__` between
levels, for example `HIVEMIND_HIVE__ID=2` or `HIVEMIND_LINK__GATEWAY__URL=https://…`.
Every option is described in [`config/hivemind.example.toml`](config/hivemind.example.toml)
and [`config/gateway.example.toml`](config/gateway.example.toml).

Some settings worth knowing:

| Setting | Meaning |
|---|---|
| `link.transport` | `grpc` (through the gateway) or `http` (directly to CC) |
| `link.gateway.tls.{ca,cert,key}` | Path to a PEM file, or the PEM itself (e.g. from a secret) |
| `link.gateway.tls.domain` | Name to check the gateway's certificate against when the URL holds an IP |
| `link.cc.callback_{scheme,host,port}` | How CC calls a direct hive back (e.g. `https`, the public host, `443` behind an ingress) |
| `overrides.{telemetry_interval,ping_interval,speed}` | Replace the values sent by CC (handy for demonstrations) |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | Where to send traces, metrics and logs; unset means none are exported |
| `RUST_LOG` | Log levels, default `info` |

## Development

```bash
just ci         # fmt check, clippy, tests (nextest), cargo-deny, proto check: the same as CI
just test       # tests only
just diagrams   # render PlantUML to docs/diagrams/png
```

GitHub Actions runs `CI` on every push. On pushes to `main` that change the code, `Images`
publishes `ghcr.io/xairaven/hivemind-emulator` and `ghcr.io/xairaven/cc-gateway`, tagged
`latest` and `sha-<commit>`.

## Cloud deployment

![Deployment diagram](docs/diagrams/png/deployment.png)

- **AWS (eu-north-1).** One EC2 server, set up by cloud-init, runs CC, Redis, the map and
  `cc-gateway` in Docker Compose behind Caddy, with HTTPS from Let's Encrypt on
  `<ip>.sslip.io`. Open to the internet are 80/443 (Caddy) and 50051 (gateway, mTLS);
  SSH is allowed from the admin's IP only.
- **Azure Container Apps (germanywestcentral).** `hive-1` and `hive-2` connect over gRPC
  through the gateway. `hive-3` connects directly over HTTPS, and CC calls it back through
  the app's HTTPS ingress. Logs go to Log Analytics.

Requirements:
- OpenTofu;
- AWS CLI and Azure CLI, both logged in;
- certificates in `certs/` (`just certs`; the gateway certificate already includes the name `cc-gateway`).

```bash
cd infra/cloud
cat > terraform.tfvars <<EOF
azure_subscription_id = "<subscription id>"
EOF
tofu init
tofu apply -var hive_image_tag=sha-<commit>   # a pinned image makes Container Apps pull it
tofu output                                   # map, CC API, gateway, hive 3 URLs, SSH
tofu destroy                                  # remove everything
```

## Labs

| Lab | Topic | Where |
|---|---|---|
| 1 | Design and WBS | [docs/diagrams](docs/diagrams), [docs/protocol.md](docs/protocol.md) |
| 2 | Skeleton: configuration, connecting to CC, ping (HM-1, HM-2, HM-8, HM-9) | `crates/hivemind/src/{config,session}.rs`, `crates/cc-gateway` |
| 3 | Commands: Move, Stop, EW zones, avoidance (HM-4 … HM-6) | `crates/hivemind/src/{commands,movement,avoidance}.rs` |
| 4 | Telemetry on schedule and on request, APM (HM-3, HM-7) | `crates/hivemind/src/{telemetry,metrics}.rs`, `infra/observability` |
| 5 | Deployment to third-party servers | `Dockerfile`, `.github/workflows`, `infra/compose.yml`, `infra/cloud` |

## License

MIT
