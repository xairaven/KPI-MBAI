//! Commands from Communication Control, whichever way they came (the gRPC
//! stream or `POST /api/v1/command`).

use hive_protocol::{
    cc::{Command, Telemetry},
    convert,
};
use tracing::info;

use crate::state::SharedHive;

/// Why a command was not executed.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CommandError {
    #[error("the hive has no position yet")]
    NoPosition,
}

/// Executes a command and answers with the hive's telemetry (HM-7; the PDF
/// protocol: "the hive answers a command with its telemetry").
///
/// What each command does to the hive (movement, stop, EW zones) is Lab 3;
/// for now every command is answered with the current state.
pub fn handle(command: &Command, hive: &SharedHive) -> Result<Telemetry, CommandError> {
    info!(
        command = convert::command_name(&command.kind),
        "command received"
    );
    hive.update(|hive| hive.telemetry())
        .ok_or(CommandError::NoPosition)
}
