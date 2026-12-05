# Task runner: `just` lists recipes, `just <recipe>` runs one.

set shell := ["bash", "-euo", "pipefail", "-c"]

# List recipes
default:
    @just --list

# Format the code
fmt:
    cargo fmt

# Formatting and lints, warnings are errors
lint:
    cargo fmt --check
    cargo clippy --workspace --all-targets -- -D warnings

# Run tests with nextest
test *args:
    cargo nextest run --workspace {{ args }}

# Licenses, advisories, duplicate and unknown sources of dependencies
deny:
    cargo deny check

# Everything CI runs
ci: lint test deny proto

# Validate the gRPC contract
proto:
    protoc -I proto --descriptor_set_out=/dev/null proto/hivelink/v1/hivelink.proto

# Render PlantUML diagrams to docs/diagrams/png
diagrams:
    plantuml -tpng -o ../png docs/diagrams/plantuml/*.puml

# Run a hive with a config file, e.g. `just hive config/hivemind.example.toml`
hive config="config/hivemind.toml":
    HIVEMIND_CONFIG={{ config }} cargo run -p hivemind

# Start the lecturer's system (Redis, Communication Control, map client)
emulator-up:
    docker compose -f infra/hiveemulator/docker-compose.yml up -d

# Stop the lecturer's system
emulator-down:
    docker compose -f infra/hiveemulator/docker-compose.yml down

# Start Grafana LGTM (http://localhost:3000, OTLP on :4317 / :4318)
observability-up:
    docker compose -f infra/observability/docker-compose.yml up -d

# Stop Grafana LGTM (data stays in the volume)
observability-down:
    docker compose -f infra/observability/docker-compose.yml down
