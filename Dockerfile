# One Dockerfile for both services. The builder compiles them together, each
# final stage takes one binary:
#
#   docker build --target hivemind   -t hivemind-emulator .
#   docker build --target cc-gateway -t cc-gateway .
#
# BuildKit builds the shared builder stage once and reuses it for both targets.

# ---------- build ----------
FROM rust:1.100-slim-trixie AS builder

# protoc and the well-known types (google/protobuf/timestamp.proto) for the
# gRPC code generation in crates/hive-protocol/build.rs.
RUN apt-get update \
 && apt-get install -y --no-install-recommends protobuf-compiler libprotobuf-dev \
 && rm -rf /var/lib/apt/lists/*

WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY proto ./proto
COPY crates ./crates

# Cache mounts keep downloaded crates and compiled dependencies between builds,
# so changing one line of our code does not recompile tonic and OpenTelemetry.
# The target directory is a cache, not part of the image, so the binaries are
# copied out of it in the same step.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p hivemind -p cc-gateway \
 && mkdir /out \
 && cp target/release/hivemind target/release/cc-gateway /out/

# ---------- runtime ----------
# Distroless: glibc and CA certificates, but no shell or package manager.
# Less software in the image means fewer vulnerabilities; "nonroot" runs as UID 65532.
FROM gcr.io/distroless/cc-debian13:nonroot AS runtime
ENV RUST_LOG=info
# Containers have no terminal: plain logs without colour codes.
ENV NO_COLOR=1

FROM runtime AS cc-gateway
COPY --from=builder /out/cc-gateway /usr/local/bin/
# HiveLink (gRPC); the callback ports 6000-6099 are reached by CC only.
EXPOSE 50051
ENTRYPOINT ["cc-gateway"]

# Last stage = the default target of a plain "docker build".
FROM runtime AS hivemind
COPY --from=builder /out/hivemind /usr/local/bin/
EXPOSE 5149
ENTRYPOINT ["hivemind"]
