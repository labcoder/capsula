//! An in-memory credential store for tests: it can refuse, or "crash" after, any mutation.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::platform::credential::{
    CredentialStore, CredentialStoreError, Owner, SecretBytes, Stamped,
};

#[derive(Debug, Clone, Copy)]
pub(crate) enum Fault {
    Refuse,
    #[cfg_attr(not(test), expect(dead_code, reason = "only unit tests arm crashes"))]
    CrashAfter,
}

#[derive(Debug, Clone)]
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "only unit tests read mutation traces")
)]
pub(crate) enum Mutation {
    Set(String),
    Delete(String),
}

/// Its Debug output prints counts only: names and comments carry service and profile paths.
#[derive(Default)]
pub(crate) struct FakeState {
    #[cfg(test)]
    observations: usize,
    pub(crate) values: BTreeMap<String, SecretBytes>,
    pub(crate) mutations: Vec<Mutation>,
    pub(crate) fault: Option<(usize, Fault)>,
    /// Refuse every mutation while set, as a Credential Manager that keeps failing.
    pub(crate) refusing: bool,
    pub(crate) refuse_deletes: bool,
    /// Refuse every listing while set.
    pub(crate) refuse_listing: bool,
    pub(crate) denied_read: Option<String>,
    /// Reads of present names that answer "not found", as Rez's store did under concurrency.
    pub(crate) missed_reads: usize,
    /// Deletes of present names that succeed but leave the name, as a parallel delete did.
    pub(crate) sticky_deletes: usize,
    /// The next write moves this clock forward by these seconds, as a slow save does.
    pub(crate) slow_write: Option<(Arc<AtomicU64>, u64)>,
    /// Fail the test on any second write of a name, even after a delete (OSC-233 write-once).
    pub(crate) write_once: bool,
    /// While set, each mutation first notes the marker the authority file there holds, so a
    /// trace shows which control state every store mutation ran under.
    pub(crate) note_markers: Option<(PathBuf, Vec<String>)>,
    /// Each written name's comment, as Credential Manager keeps it beside the bytes.
    pub(crate) comments: BTreeMap<String, String>,
    /// Runs once, before the next mutation, as another process acting mid-operation does.
    pub(crate) before_mutation: Option<Box<dyn FnOnce() + Send>>,
    written: BTreeSet<String>,
}

impl fmt::Debug for FakeState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeState")
            .field("values", &self.values.len())
            .field("mutations", &self.mutations.len())
            .field("comments", &self.comments.len())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct FakeStore(pub(crate) Arc<Mutex<FakeState>>);

#[cfg(test)]
impl FakeStore {
    /// How many reads/listings and write/delete attempts the store has seen.
    pub(crate) fn activity(&self) -> (usize, usize) {
        let state = self.0.lock().expect("fake lock");
        (state.observations, state.mutations.len())
    }

    /// A copy of the values and the write-once history, with no faults armed.
    pub(crate) fn fork(&self) -> Self {
        let state = self.0.lock().expect("fake lock");
        Self(Arc::new(Mutex::new(FakeState {
            values: state.values.clone(),
            write_once: state.write_once,
            written: state.written.clone(),
            ..FakeState::default()
        })))
    }

    pub(crate) fn names(&self) -> Vec<String> {
        self.0
            .lock()
            .expect("fake lock")
            .values
            .keys()
            .cloned()
            .collect()
    }

    /// Every name's value now, for a later [`Self::rollback`].
    pub(crate) fn snapshot(&self) -> BTreeMap<String, SecretBytes> {
        self.0.lock().expect("fake lock").values.clone()
    }

    /// Puts these names back as `snapshot` had them, as a store that serves a stale copy does:
    /// a confirmed delete comes back, or a fresh write reads as absent. It isn't a mutation.
    pub(crate) fn rollback(&self, snapshot: &BTreeMap<String, SecretBytes>, names: &[String]) {
        let mut state = self.0.lock().expect("fake lock");
        for name in names {
            match snapshot.get(name) {
                Some(value) => state.values.insert(name.clone(), value.clone()),
                None => state.values.remove(name),
            };
        }
    }

    pub(crate) fn arm(&self, index: usize, fault: Fault) {
        let mut state = self.0.lock().expect("fake lock");
        state.mutations.clear();
        state.fault = Some((index, fault));
    }
}

impl FakeStore {
    #[expect(
        clippy::panic_in_result_fn,
        reason = "fault injection deliberately models process death after a durable mutation"
    )]
    fn mutate(
        &self,
        target: &str,
        value: Option<&SecretBytes>,
    ) -> Result<(), CredentialStoreError> {
        let hook = self.0.lock().expect("fake lock").before_mutation.take();
        if let Some(hook) = hook {
            hook();
        }
        let fault = {
            let mut state = self.0.lock().expect("fake lock");
            if value.is_some() && state.write_once {
                let fresh = state.written.insert(target.to_owned());
                assert!(fresh, "a write-once credential name was written twice");
            }
            if let Some((path, notes)) = state.note_markers.as_mut() {
                let marker = rusqlite::Connection::open(&*path)
                    .and_then(|conn| {
                        conn.query_row("SELECT marker FROM control WHERE id = 1", [], |row| {
                            row.get(0)
                        })
                    })
                    .expect("the authority's marker");
                notes.push(marker);
            }
            let index = state.mutations.len();
            state.mutations.push(value.map_or_else(
                || Mutation::Delete(target.to_owned()),
                |_| Mutation::Set(target.to_owned()),
            ));
            let fault = if state.refusing || (state.refuse_deletes && value.is_none()) {
                Some(Fault::Refuse)
            } else if state.fault.is_some_and(|(at, _)| at == index) {
                state.fault.take().map(|(_, fault)| fault)
            } else {
                None
            };
            if !matches!(fault, Some(Fault::Refuse)) {
                if let Some(value) = value {
                    if let Some((clock, seconds)) = state.slow_write.take() {
                        clock.fetch_add(seconds, Ordering::SeqCst);
                    }
                    state.values.insert(target.to_owned(), value.clone());
                } else if state.sticky_deletes > 0 && state.values.contains_key(target) {
                    state.sticky_deletes -= 1;
                } else {
                    state.values.remove(target);
                }
            }
            fault
        };
        match fault {
            Some(Fault::Refuse) => Err(if value.is_some() {
                CredentialStoreError::Write(5)
            } else {
                CredentialStoreError::Delete(5)
            }),
            Some(Fault::CrashAfter) => panic!("simulated process crash"),
            None => Ok(()),
        }
    }
}

impl CredentialStore for FakeStore {
    fn get(&self, target: &str) -> Result<Option<SecretBytes>, CredentialStoreError> {
        let mut state = self.0.lock().expect("fake lock");
        #[cfg(test)]
        {
            state.observations += 1;
        }
        if state.denied_read.as_deref() == Some(target) {
            return Err(CredentialStoreError::Read(5));
        }
        let value = state.values.get(target).cloned();
        if value.is_some() && state.missed_reads > 0 {
            state.missed_reads -= 1;
            return Ok(None);
        }
        Ok(value)
    }

    fn set(&self, target: &str, secret: &SecretBytes) -> Result<(), CredentialStoreError> {
        self.set_owned(target, secret, None)
    }

    fn set_owned(
        &self,
        target: &str,
        secret: &SecretBytes,
        owner: Option<&Owner>,
    ) -> Result<(), CredentialStoreError> {
        self.mutate(target, Some(secret))?;
        let mut state = self.0.lock().expect("fake lock");
        match owner {
            Some(owner) => state
                .comments
                .insert(target.to_owned(), owner.stamp().to_owned()),
            None => state.comments.remove(target),
        };
        Ok(())
    }

    fn owned(&self, prefix: &str) -> Result<Vec<Stamped>, CredentialStoreError> {
        let state = self.0.lock().expect("fake lock");
        #[cfg(test)]
        let state = {
            let mut state = state;
            state.observations += 1;
            state
        };
        if state.refuse_listing {
            return Err(CredentialStoreError::Read(5));
        }
        Ok(state
            .values
            .keys()
            .filter(|name| name.starts_with(prefix))
            .map(|name| Stamped {
                target: name.clone(),
                owner: state
                    .comments
                    .get(name)
                    .and_then(|stamp| Owner::parse(stamp)),
            })
            .collect())
    }

    fn delete(&self, target: &str) -> Result<(), CredentialStoreError> {
        self.mutate(target, None)
    }
}
