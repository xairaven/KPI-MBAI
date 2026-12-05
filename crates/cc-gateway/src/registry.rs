//! Connected hives: hive ID ↔ callback port ↔ the link to the hive.

use std::{
    collections::{BTreeSet, HashMap},
    ops::RangeInclusive,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
};

use hive_protocol::hivelink::{CommandReply, GatewayMessage};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use tonic::Status;

/// Messages pushed down a hive's `Session` stream.
pub type Outbound = mpsc::Sender<Result<GatewayMessage, Status>>;

/// Everything the tasks of one session share.
#[derive(Debug)]
pub struct Link {
    /// To the hive.
    pub outbound: Outbound,
    /// Commands waiting for the hive's reply.
    pub pending: Pending,
    /// Pings sent since the last reply.
    pub missed_pings: AtomicU32,
    /// Cancelled when the session ends: stops its HTTP listener and pinger.
    /// A child of the server's shutdown token, so a shutting-down gateway
    /// ends every session (a stream would otherwise keep the server alive).
    pub closed: CancellationToken,
}

impl Link {
    pub fn new(outbound: Outbound, closed: CancellationToken) -> Self {
        Self {
            outbound,
            pending: Pending::default(),
            missed_pings: AtomicU32::new(0),
            closed,
        }
    }
}

/// Request-reply over the stream: a command gets a correlation ID and a
/// one-shot slot; the hive's `CommandReply` with the same ID fills the slot.
#[derive(Debug, Default)]
pub struct Pending {
    next: AtomicU64,
    waiting: Mutex<HashMap<String, oneshot::Sender<CommandReply>>>,
}

impl Pending {
    /// A new correlation ID and the receiver its reply will arrive at.
    pub fn register(&self) -> (String, oneshot::Receiver<CommandReply>) {
        let id = (self.next.fetch_add(1, Ordering::Relaxed) + 1).to_string();
        let (sender, receiver) = oneshot::channel();
        lock(&self.waiting).insert(id.clone(), sender);
        (id, receiver)
    }

    /// Hands the reply to whoever waits for it. `false` if nobody does any
    /// more (the wait timed out).
    pub fn complete(&self, reply: CommandReply) -> bool {
        let sender = lock(&self.waiting).remove(&reply.correlation_id);
        sender.is_some_and(|sender| sender.send(reply).is_ok())
    }

    /// Drops the slot of a command that timed out.
    pub fn forget(&self, id: &str) {
        lock(&self.waiting).remove(id);
    }
}

/// A live session of one hive.
#[derive(Debug, Clone)]
pub struct Session {
    /// Tells a session from a newer one of the same hive.
    pub id: u64,
    pub port: u16,
    pub link: Arc<Link>,
}

#[derive(Debug)]
pub struct Registry {
    ports: RangeInclusive<u16>,
    inner: Mutex<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    sessions: HashMap<String, Session>,
    /// Ports given out, including those of sessions still connecting.
    taken: BTreeSet<u16>,
    next_id: u64,
}

impl Registry {
    pub fn new(ports: RangeInclusive<u16>) -> Self {
        Self {
            ports,
            inner: Mutex::default(),
        }
    }

    /// Reserves the lowest free callback port, or `None` if all are taken.
    pub fn reserve_port(&self) -> Option<u16> {
        let mut inner = lock(&self.inner);
        let port = self
            .ports
            .clone()
            .find(|port| !inner.taken.contains(port))?;
        inner.taken.insert(port);
        drop(inner);
        Some(port)
    }

    /// Gives back a port whose session never started (e.g. CC was down).
    pub fn release_port(&self, port: u16) {
        lock(&self.inner).taken.remove(&port);
    }

    /// Makes `hive_id` reachable on `port`. A previous session of the same
    /// hive is closed and its port freed. Returns the new session's ID.
    pub fn register(&self, hive_id: &str, port: u16, link: Arc<Link>) -> u64 {
        let mut inner = lock(&self.inner);
        inner.next_id += 1;
        let id = inner.next_id;
        let old = inner
            .sessions
            .insert(hive_id.to_owned(), Session { id, port, link });
        if let Some(old) = &old
            && old.port != port
        {
            inner.taken.remove(&old.port);
        }
        drop(inner);
        if let Some(old) = old {
            old.link.closed.cancel();
        }
        id
    }

    /// Removes the session `id` of `hive_id`, unless it was already replaced
    /// by a newer one.
    pub fn remove(&self, hive_id: &str, id: u64) -> bool {
        let mut inner = lock(&self.inner);
        if inner
            .sessions
            .get(hive_id)
            .is_none_or(|session| session.id != id)
        {
            return false;
        }
        if let Some(session) = inner.sessions.remove(hive_id) {
            inner.taken.remove(&session.port);
        }
        true
    }

    pub fn len(&self) -> usize {
        lock(&self.inner).sessions.len()
    }
}

/// A panic while holding a lock cannot leave these maps half-updated (every
/// change is a single insert or remove), so a poisoned lock is safe to use.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link() -> Arc<Link> {
        Arc::new(Link::new(mpsc::channel(1).0, CancellationToken::new()))
    }

    #[test]
    fn ports_are_unique_and_reused_after_release() {
        let registry = Registry::new(6000..=6001);

        let first = registry.reserve_port().unwrap();
        let second = registry.reserve_port().unwrap();
        assert_eq!((first, second), (6000, 6001));
        assert_eq!(registry.reserve_port(), None);

        registry.release_port(first);
        assert_eq!(registry.reserve_port(), Some(6000));
    }

    #[test]
    fn reconnect_closes_and_replaces_the_old_session() {
        let registry = Registry::new(6000..=6009);
        let old_link = link();
        let old_port = registry.reserve_port().unwrap();
        let old = registry.register("1", old_port, Arc::clone(&old_link));
        let new_port = registry.reserve_port().unwrap();
        let new = registry.register("1", new_port, link());

        assert!(old_link.closed.is_cancelled());
        // The old session ending late must not remove the new one.
        assert!(!registry.remove("1", old));
        // Its port is free again.
        assert_eq!(registry.reserve_port(), Some(old_port));

        assert!(registry.remove("1", new));
        assert_eq!(registry.len(), 0);
    }

    #[test]
    fn reply_reaches_its_waiter_once() {
        let pending = Pending::default();
        let (first, mut first_reply) = pending.register();
        let (second, _) = pending.register();
        assert_ne!(first, second);

        let reply = CommandReply {
            correlation_id: first,
            result: None,
        };
        assert!(pending.complete(reply.clone()));
        assert_eq!(first_reply.try_recv().unwrap(), reply);
        // A duplicate or late reply finds nobody.
        assert!(!pending.complete(reply));
    }

    #[test]
    fn forgotten_command_ignores_its_reply() {
        let pending = Pending::default();
        let (id, _) = pending.register();

        pending.forget(&id);

        assert!(!pending.complete(CommandReply {
            correlation_id: id,
            result: None
        }));
    }
}
