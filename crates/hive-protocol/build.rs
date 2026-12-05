//! Generates Rust code for the HiveLink gRPC protocol from `proto/`.
//!
//! Needs `protoc` (package `protobuf-compiler`) and the well-known types
//! (`google/protobuf/timestamp.proto`, package `protobuf-devel`).

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tonic_prost_build::configure()
        .build_server(true)
        .build_client(true)
        .compile_protos(
            &["../../proto/hivelink/v1/hivelink.proto"],
            &["../../proto"],
        )?;
    Ok(())
}
