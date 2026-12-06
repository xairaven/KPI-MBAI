//! Telemetry to Communication Control: on schedule (HM-3) and on request
//! (HM-7: the `GetTelemetry` command and `POST /api/v1/telemetry`).
//!
//! The sending task lives inside a session (it needs the session's link to
//! CC). Requests reach it through a channel that outlives sessions.

use std::time::Duration;

use hive_protocol::cc::Telemetry;
use tokio::{
    sync::{mpsc, oneshot},
    time::MissedTickBehavior,
};
use tracing::{debug, warn};

use crate::{
    link::{Caller, SendError},
    state::SharedHive,
};

/// Where the result of a requested send goes (`None`: nobody waits for it).
type Reply = Option<oneshot::Sender<Result<Telemetry, String>>>;

/// Asks the telemetry task to send now. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Trigger(mpsc::Sender<Reply>);

/// The task's end of the channel.
#[derive(Debug)]
pub struct Requests(mpsc::Receiver<Reply>);

/// A request has been buffered at most this many times before senders wait.
const BUFFER: usize = 8;

pub fn channel() -> (Trigger, Requests) {
    let (sender, receiver) = mpsc::channel(BUFFER);
    (Trigger(sender), Requests(receiver))
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum TriggerError {
    #[error("telemetry was not sent: {0}")]
    Failed(String),
    #[error("no answer in time")]
    Timeout,
}

impl Trigger {
    /// Send soon; nobody waits for the result (`GetTelemetry`).
    pub fn fire(&self) {
        // A full buffer means sends are already queued: one more adds nothing.
        let _ = self.0.try_send(None);
    }

    /// Send now and wait for the result (`POST /api/v1/telemetry`).
    pub async fn request(&self, timeout: Duration) -> Result<Telemetry, TriggerError> {
        let (reply, result) = oneshot::channel();
        let wait = async {
            self.0
                .send(Some(reply))
                .await
                .map_err(|_| TriggerError::Failed("telemetry task stopped".into()))?;
            result
                .await
                .map_err(|_| TriggerError::Failed("session ended".into()))?
                .map_err(TriggerError::Failed)
        };
        tokio::time::timeout(timeout, wait)
            .await
            .map_err(|_| TriggerError::Timeout)?
    }
}

/// CC forgot the hive (404): the session must start over.
#[derive(Debug)]
pub struct Forgotten;

/// Sends the telemetry every `interval` and whenever asked, until CC forgets
/// the hive. The first send is immediate, so the hive shows up on the map
/// right after connecting.
pub async fn run(
    mut caller: Caller, interval: Duration, hive: &SharedHive, requests: &mut Requests,
) -> Forgotten {
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        let reply = tokio::select! {
            _ = ticker.tick() => None,
            Some(reply) = requests.0.recv() => reply,
        };
        let Some(telemetry) = hive.update(|hive| hive.telemetry()) else {
            continue;
        };
        let result = caller.send_telemetry(&telemetry).await;
        let forgotten = matches!(result, Err(SendError::Forgotten));
        let answer = match result {
            Ok(()) => {
                debug!(state = ?telemetry.state, "telemetry sent");
                Ok(telemetry)
            },
            Err(error) => {
                warn!(%error, "telemetry not delivered");
                Err(error.to_string())
            },
        };
        if let Some(reply) = reply {
            let _ = reply.send(answer);
        }
        if forgotten {
            return Forgotten;
        }
    }
}
