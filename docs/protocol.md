# HiveMind protocol

How `hivemind` talks to the lecturer's Communication Control (CC), directly or
through `cc-gateway`, and every place where this differs from the course PDF or
from the real CC. The wire format of the real CC (connect, telemetry, commands,
client API, Redis events) is described in [hive-emulator-protocol.md](hive-emulator-protocol.md).

Diagrams: [component](diagrams/png/component.png),
[connect](diagrams/png/sequence-connect.png),
[command](diagrams/png/sequence-command.png),
[telemetry](diagrams/png/sequence-telemetry.png),
[ping](diagrams/png/sequence-ping.png),
[hive state](diagrams/png/hive-state.png).

## 1. Two transports

| Mode | Config | Path of a message | Why |
|---|---|---|---|
| `grpc` (default) | `hive.transport = "grpc"` | hivemind ⇄ gRPC + mTLS ⇄ cc-gateway ⇄ HTTP ⇄ CC | The task asks for an RPC/Socket protocol, but CC speaks only HTTP |
| `http` (direct) | `hive.transport = "http"` | hivemind ⇄ HTTP ⇄ CC | HM-4 and HM-8 literally: the hive itself exposes the command and ping endpoints |

Both modes share everything above the transport (state, movement, telemetry,
ping counting); only the `Link` component differs.

## 2. HiveLink (gRPC, hivemind ⇄ cc-gateway)

Contract: [`proto/hivelink/v1/hivelink.proto`](../proto/hivelink/v1/hivelink.proto).

| RPC | Kind | Purpose |
|---|---|---|
| `Session` | bidirectional stream | `Connect` → `ConnectAck`, then commands and gateway pings pushed to the hive |
| `SendTelemetry` | unary | Telemetry on schedule and on request |
| `Ping` | unary | Hive checks that CC is alive (HM-9) |

Why a stream for commands: CC can only *call* a hive, so somebody must hold a
connection to the hive. With the stream the hive opens an **outgoing**
connection and needs no inbound port — it can run behind NAT or in another
cloud than CC.

### Request-reply over the stream

1. CC sends `POST /api/v1/command` to the gateway (§3).
2. The gateway creates a `correlation_id`, stores a one-shot reply slot under it
   and pushes `Command { correlation_id, … }` into the hive's stream.
3. The hive executes the command and answers `CommandReply { correlation_id, telemetry }`.
4. The gateway completes the slot and answers CC `200` with the telemetry as
   JSON. No reply within the timeout (default 5 s) → `504`.

### Status codes

| Situation | gRPC status | Hive reaction |
|---|---|---|
| CC unreachable during `Connect` | `UNAVAILABLE` (stream ends) | backoff, retry (HM-1) |
| Certificate CN ≠ `hive_id` | `PERMISSION_DENIED` | log ERROR, backoff, retry |
| CC answers 404 to telemetry | `NOT_FOUND` | reconnect |
| CC unreachable during `Ping` | `UNAVAILABLE` | `failures += 1`, 10 in a row → Error (HM-9) |

### Security

- TLS 1.3 with **mutual authentication**. A private CA (generated with `rcgen`)
  signs the gateway's server certificate and one client certificate per hive.
- The hive checks the gateway's certificate; the gateway checks the hive's
  certificate and that its **CN equals the `hive_id`** in every message, so a
  hive cannot act as another hive.
- The gateway's port is open to the Internet (hives in Azure Container Apps
  have no fixed outbound IPs); only holders of a CA-signed certificate get in.

### Health check in both directions

- **Hive → CC (HM-9).** Every `PingIntervalMs` the hive calls `Ping`. The
  gateway probes CC with `GET /api/v1/client/area` and answers only if CC
  answered, so the counter really measures CC. 10 failures in a row → state
  Error → reconnect.
- **Gateway → hive (HM-8, CC-9).** Every `PingIntervalMs` the gateway sends a
  `PingRequest` into each stream. 10 unanswered pings → the session is closed.

## 3. cc-gateway ⇄ CC (HTTP)

### Routing CC commands: a port per hive

CC sends a command to `{HiveSchema}://{HiveIP}:{HivePort}/{path}/command`,
where `path` is one CC setting for all hives and the body **has no HiveID**
(see `CommunicationControlHttpClient.SendHiveControlCommandAsync` in the
lecturer's code). The gateway therefore cannot tell hives apart by path or body.

Solution: on `Connect` the gateway **allocates a port** for the hive from a
configured range (default `6000–6099`), starts an HTTP listener on it and
registers the hive at CC with `HiveIP = <gateway host>`, `HivePort = <that port>`.
A command arriving on port 6001 belongs to the hive that owns 6001. The port
is released when the session ends; a reconnecting hive gets a port again and
CC updates its address ("Reconnected").

Rejected alternative: one host name per hive (`hive-1`, `hive-2` → gateway, routed
by the `Host` header) — needs DNS aliases prepared in advance for every hive.

### Calls

| Gateway call | When |
|---|---|
| `POST /api/v1/hive/connect` | on `Connect` from a hive |
| `POST /api/v1/hive/telemetry` | on `SendTelemetry` |
| `GET /api/v1/client/area` | on `Ping` (liveness probe) |

| Gateway answer to `POST /api/v1/command` | Meaning |
|---|---|
| `200` + telemetry JSON | the hive executed the command |
| `400` | unknown or malformed command |
| `503` | the hive has no session |
| `504` | the hive did not answer in time |

CC publishes Move/Stop on its Redis bus only after a 2xx, so a failed command
never shows up as executed.

## 4. Direct HTTP mode (hivemind ⇄ CC)

The hive calls CC exactly like the lecturer's HiveMind (`POST /api/v1/hive/connect`,
`/telemetry`) and serves:

| Endpoint | Purpose |
|---|---|
| `POST /api/v1/command` | commands from CC; answers `200` with telemetry |
| `GET /api/v1/ping` | HM-8: `{"Status": "OK", "Timestamp": "…", "HiveID": "1"}` |

## 5. Local API (both modes)

| Endpoint | Purpose |
|---|---|
| `GET /api/v1/ping` | see above |
| `GET /api/v1/state` | full internal state: connection state, ping failures, position, route, EW zones |
| `POST /api/v1/telemetry` | send telemetry to CC now (HM-7 trigger), returns it |

## 6. Command formats accepted

The hive accepts the real CC format (discriminator `commandType`, PascalCase)
and the PDF variants:

| Command | Real CC | PDF | Accepted |
|---|---|---|---|
| Move | `{"commandType":"Move","Destination":{…}}` | `{"commandType":"Move","commandPayload":{"Lat","Lon","Height"}}` | both; `Height` optional |
| Stop | `{"commandType":"Stop","StopImmediately":true}` | `{"commandType":"Stop","commandPayload":null}` | both |
| GetTelemetry | — (never sent) | `{"commandType":"GetTelemetry"}` | yes |
| SetInterference | `{"commandType":"SetInterference","Interference":{…}}` | «update EW zone» | yes |
| DeleteInterference | `{"commandType":"DeleteInterference","InterferenceId":"…"}` | «update EW zone» | yes |

## 7. Units and semantics

| Value | Decision |
|---|---|
| `Speed` | **km/h**, as CC names it (`InitialSpeed_KM` in `GET /api/v1/client/area`). CC sends 5, so a 1 km leg takes 12 min; `overrides.speed` speeds up demos. Movement step = `speed × dt` along the great circle (HM-5). |
| `Height` | **km**, as CC names it (`InitialHeight_KM`); reported as given, changed only by Move with `Height` |
| Area | a **circle** (`InitialLocation` + `RadiusKM`), not a polygon; the hive never leaves it: a Move destination outside is moved to the border, in the same direction from the center |
| Stop | `StopImmediately: true` (what CC sends, and the PDF Stop without payload): stop now. `false`: finish the current leg of the route, then stop |
| Movement | every `movement.tick` (1 s) the hive flies `speed × dt` (real elapsed time) towards the next route point, never overshooting; Move answers with State 2, arrival switches to State 1 |
| EW zones | Move plans the shortest route around the zones (visibility graph + A*, 0.1 km margin) and re-plans when zones change; details in [avoidance.md](avoidance.md) |
| Telemetry | every `TelemetryIntervalMs` (or `overrides.telemetry_interval`), the first one right after connecting so the hive appears on the map at once; intervals below 100 ms are raised to 100 ms. On request: `GetTelemetry` answers with the telemetry **and** sends it to CC (HM-7 "the system sends its current state"); `POST /api/v1/telemetry` sends now and returns what CC accepted (503 while not connected) |
| CC forgot the hive | telemetry answered 404 → the session ends and the hive connects again (state Connecting, not Error: the link is fine). The lecturer's CC keeps hives in Redis, so a CC restart does **not** cause it; `DELETE /api/v1/client/hive/{id}` does |
| Start position | `hive.initial_location` from config; if absent, the area center |
| After reconnect | the hive keeps its current position, takes area, speed, intervals and EW zones from the new answer |
| In state Error | movement is paused (the hive holds position), `State = 3` |
| Intervals | `TelemetryIntervalMs`, `PingIntervalMs` from CC; can be overridden in config for demos |
| JSON | PascalCase, like the rest of the lecturer's system |

## 8. Deviations from the PDF and from the real CC

| # | PDF says | Real CC does | Our solution |
|---|---|---|---|
| 1 | `POST /api/v1/connect`, camelCase fields | `POST /api/v1/hive/connect`, PascalCase, + `HiveSchema` | follow the real CC |
| 2 | Area is a GPS polygon | circle: center + `RadiusKM` | circle |
| 3 | CC has `GET /ping` (CC-8) | no ping endpoint | `GET /api/v1/client/area` as liveness probe |
| 4 | CC pings hives, removes after 10 misses (CC-9) | never pings | cc-gateway pings hives over the stream |
| 5 | Command `GetTelemetry` | does not exist | supported; also local trigger `POST /api/v1/telemetry` |
| 6 | Command response = hive telemetry | reads the body, ignores it | answer telemetry (compatible with both) |
| 7 | Move payload `{Lat, Lon, Height}` | `Destination {Latitude, Longitude}` | both, `Height` optional |
| 8 | `state`: Stop, Move, Error (strings) | numbers 1, 2, 3 | numbers |
| 9 | HTTPS between parts | HTTP only | mTLS on gRPC; TLS proxy in front of CC in deployment |
| 10 | Hive version on connect (CC-1) | not in the request | sent in `Connect` to the gateway, logged |
| 11 | Protocol is HTTP | — | bonus RPC: gRPC through cc-gateway |
| 12 | Telemetry every `telemetryIntervalMs` | lecturer's hive: fixed 5 s | the interval from CC (or config override) |
| 13 | Move with the given speed | lecturer's hive: 10 % of the remaining distance per tick | `speed × dt` |
| 14 | Retry connect until success | lecturer's hive: exits | infinite retry, exponential backoff + jitter |
