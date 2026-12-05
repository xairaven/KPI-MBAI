//! Connected hives: hive ID ↔ callback port ↔ the stream to the hive.

use std::{
    collections::{BTreeSet, HashMap},
    ops::RangeInclusive,
    sync::{Mutex, MutexGuard, PoisonError},
};

use hive_protocol::hivelink::GatewayMessage;
use tokio::sync::mpsc;
use tonic::Status;

/// Messages pushed down a hive's `Session` stream.
pub type Outbound = mpsc::Sender<Result<GatewayMessage, Status>>;

/// A live session of one hive.
#[derive(Debug, Clone)]
pub struct Session {
    /// Tells a session from a newer one of the same hive.
    pub id: u64,
    pub port: u16,
    #[expect(dead_code, reason = "read by the command router (next step)")]
    pub outbound: Outbound,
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
        let mut inner = self.lock();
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
        self.lock().taken.remove(&port);
    }

    /// Makes `hive_id` reachable on `port`. A previous session of the same
    /// hive is replaced: its port is freed and dropping its sender ends its
    /// stream. Returns the new session's ID.
    pub fn register(&self, hive_id: &str, port: u16, outbound: Outbound) -> u64 {
        let mut inner = self.lock();
        inner.next_id += 1;
        let id = inner.next_id;
        let session = Session { id, port, outbound };
        if let Some(old) = inner.sessions.insert(hive_id.to_owned(), session)
            && old.port != port
        {
            inner.taken.remove(&old.port);
        }
        id
    }

    /// Removes the session `id` of `hive_id`, unless it was already replaced
    /// by a newer one.
    pub fn remove(&self, hive_id: &str, id: u64) -> bool {
        let mut inner = self.lock();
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

    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "used by the command router (next step)")
    )]
    pub fn get(&self, hive_id: &str) -> Option<Session> {
        self.lock().sessions.get(hive_id).cloned()
    }

    pub fn len(&self) -> usize {
        self.lock().sessions.len()
    }

    /// A panic while holding the lock cannot leave the maps half-updated
    /// (every change is a single insert or remove), so a poisoned lock is safe
    /// to use.
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outbound() -> Outbound {
        mpsc::channel(1).0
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
    fn reconnect_replaces_the_old_session() {
        let registry = Registry::new(6000..=6009);
        let old_port = registry.reserve_port().unwrap();
        let old = registry.register("1", old_port, outbound());
        let new_port = registry.reserve_port().unwrap();
        let new = registry.register("1", new_port, outbound());

        // The old session ending late must not remove the new one.
        assert!(!registry.remove("1", old));
        assert_eq!(registry.get("1").unwrap().port, new_port);
        // Its port is free again.
        assert_eq!(registry.reserve_port(), Some(old_port));

        assert!(registry.remove("1", new));
        assert_eq!(registry.len(), 0);
    }
}
