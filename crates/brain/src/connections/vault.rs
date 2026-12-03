//! Locked, synchronous account records. The credential authority decides which write-once
//! generation of each record is current; Credential Manager only holds the bytes (OSC-233).

use std::collections::HashMap;
use std::fmt;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;

use kumochi_protocol::Secret;
use kumochi_protocol::constants::{
    CREDENTIAL_GENERATION_SEGMENT, CREDENTIAL_SERVICE, account_targets, anthropic_staging_target,
};
use kumochi_protocol::message::SavedSignInFailure;
use serde::Serialize;
use serde::de::DeserializeOwned;
use zeroize::Zeroizing;

use super::authority::{self, Authority, Kind, io as generation};
use super::error::VaultError;
use super::marker::{Disposition, MarkerUpdate, Phase, SignOutMarker};
use super::records::{Account, MAX_RECORD_BYTES, Record, RevocationList};
use crate::platform::SessionLock;
#[cfg(debug_assertions)]
use crate::platform::credential::native_session_lock_path;
use crate::platform::credential::{
    CredentialStore, CredentialStoreError, Owner, SecretBytes, authority_gone,
};

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the maintenance start that erases lands in the next change"
    )
)]
pub(crate) mod erase;
mod github;
pub(crate) mod staging;

/// What a sign-in's history may be read as: the whole of it, or none of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Proof {
    Ordinary,
    Unproved,
}

/// Removed generations one sweep pass visits [guess]; the rest wait for the next pass.
const SWEEP: usize = 16;
/// Orphaned names one open deletes, and refusals it tries, at most [guess]; the rest wait for the
/// next open.
const ORPHAN_LIMIT: usize = 64;

/// The observed `ChatGPT` head and its local read result.
#[derive(Debug)]
pub struct SavedSignIn {
    pub(super) revision: u64,
    pub(super) notice: bool,
    pub(super) account: Result<Option<Secret<Account>>, SavedSignInFailure>,
    /// The current host, read without creating or replacing it.
    pub(super) host: Option<Secret<Zeroizing<String>>>,
}

/// A save's durable outcome.
#[derive(Debug)]
#[must_use]
pub enum SaveResult {
    /// The new record is the current generation.
    Committed,
    /// Nothing changed; the caller still owns the unsaved value.
    NotCommitted(VaultError),
}

/// Whether a record's removal committed.
#[derive(Debug)]
#[must_use]
pub enum DeleteResult {
    /// The record is removed for good; its names are swept in the background.
    Gone,
    /// Nothing was removed; retry must not claim success yet.
    Refused(VaultError),
}

/// Owns the session lock while its store is accessible, including during blocking work.
///
/// Move the vault into blocking work, rather than dropping its guard when an async waiter ends.
#[must_use = "the vault must retain its session lock until all blocking work ends"]
pub struct Vault<S: CredentialStore> {
    authority: Authority,
    store: S,
    /// Where the shell stages a pasted key, when that isn't `store` itself.
    staging: Option<S>,
    service: String,
    paste: Option<authority::WritePlan>,
    /// The stamp on every generation this vault writes, when the authority's path fits one.
    owner: Option<Owner>,
    _session: Arc<SessionLock>,
}

impl<S: CredentialStore> fmt::Debug for Vault<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Vault(***)")
    }
}

impl<S: CredentialStore> Vault<S> {
    pub(crate) fn anthropic(&mut self, op: super::anthropic::KeyOp) -> super::anthropic::KeyResult {
        use super::anthropic::KeyOp;
        let result = match op {
            KeyOp::Load => return self.load_anthropic(),
            KeyOp::Remove(revision) => self.remove_anthropic(revision).map(|()| None),
        };
        (None, result)
    }

    fn remove_anthropic(&mut self, revision: u64) -> Result<(), super::anthropic::KeyError> {
        use super::anthropic::KeyError;
        let result = self.authority.remove(
            &[Kind::AnthropicKey],
            None,
            Some((Kind::AnthropicKey, revision)),
        );
        if matches!(result, Err(authority::AuthorityError::Conflict)) {
            return Err(KeyError::Changed);
        }
        if let Some(plan) = self.paste.take_if(|plan| plan.base() == revision) {
            generation::delete_pending(
                self.store_for(plan.store()),
                &self.service,
                Kind::AnthropicKey,
                plan.generation(),
                plan.layout(),
            );
        }
        result.map_err(VaultError::from)?;
        self.sweep();
        Ok(())
    }

    fn load_anthropic(&self) -> super::anthropic::KeyResult {
        use super::anthropic::{KeyError, key::AnthropicKey};
        let current = match self.authority.current(Kind::AnthropicKey) {
            Ok(current) => current,
            Err(error) => return (None, Err(KeyError::from(VaultError::from(error)))),
        };
        let result = current
            .active
            .map(|active| {
                let bytes = generation::read(&self.store, &self.service, &active)
                    .map_err(VaultError::from)?;
                AnthropicKey::parse(bytes).map_err(KeyError::Rejected)
            })
            .transpose();
        (Some(current.revision), result)
    }

    /// What the current sign-in may read: everything only at the ordinary schema, which no
    /// repair ever reached, and nothing otherwise.
    pub(crate) fn proof(&self) -> Proof {
        match self.authority.ordinary_account() {
            Ok(true) => Proof::Ordinary,
            Ok(false) | Err(_) => Proof::Unproved,
        }
    }

    #[cfg(test)]
    fn anthropic_revision(&self) -> u64 {
        self.authority
            .current(Kind::AnthropicKey)
            .expect("head")
            .revision
    }

    /// Takes account-session ownership without reading any credential yet.
    ///
    /// # Errors
    /// Returns an unsupported-store error, typed Busy for contention, or a path/lock failure.
    #[cfg(debug_assertions)]
    pub(in crate::connections) fn open(store: S) -> Result<Self, VaultError> {
        let path = native_session_lock_path().map_err(|error| match error {
            CredentialStoreError::NoDataDir => VaultError::NoDataDir,
            error => error.into(),
        })?;
        let session = SessionLock::try_acquire(&path)?;
        Self::with_lock(
            store,
            None,
            CREDENTIAL_SERVICE,
            Arc::new(session),
            authority::Missing::Refuse,
        )
    }

    /// Opens the production vault under the profile lock the brain already holds for its run,
    /// rather than taking its own. Its authority is the one beside that lock; nothing looks the
    /// folder up again.
    ///
    /// # Errors
    /// Returns an authority failure.
    pub(in crate::connections) fn open_held(
        store: S,
        session: Arc<SessionLock>,
    ) -> Result<Self, VaultError> {
        Self::with_lock(
            store,
            None,
            CREDENTIAL_SERVICE,
            session,
            authority::Missing::Refuse,
        )
    }

    /// Takes the lock at `path`, then opens the authority beside it and sweeps once, legacy
    /// names included.
    #[cfg(test)]
    pub(crate) fn with_service(store: S, service: &str, path: &Path) -> Result<Self, VaultError> {
        Self::with_stores(store, None, service, path)
    }

    /// `Self::with_service` with pasted keys staged in `staging`, when given.
    #[cfg(test)]
    pub(crate) fn with_stores(
        store: S,
        staging: Option<S>,
        service: &str,
        path: &Path,
    ) -> Result<Self, VaultError> {
        let session = SessionLock::try_acquire(path)?;
        Self::with_lock(
            store,
            staging,
            service,
            Arc::new(session),
            authority::Missing::Create,
        )
    }

    /// Opens the authority beside `session`'s lock and sweeps once, legacy names and orphans
    /// included.
    /// `missing` says whether a missing authority is created. Pasted keys are staged in
    /// `staging`, or in `store` itself when that is the store the shell writes, as on Windows.
    pub(crate) fn with_lock(
        store: S,
        staging: Option<S>,
        service: &str,
        session: Arc<SessionLock>,
        missing: authority::Missing,
    ) -> Result<Self, VaultError> {
        let authority = Authority::open(&session, missing)?;
        let own = session.authority_path().to_path_buf();
        let mut vault = Self {
            authority,
            store,
            staging,
            service: service.to_owned(),
            paste: None,
            owner: Owner::new(&own),
            _session: session,
        };
        vault.sweep_legacy();
        vault.sweep();
        vault.sweep_orphans(&own, authority_gone);
        Ok(vault)
    }

    /// Reads or creates the machine-local random `UUIDv4` host identifier. It's an identifier,
    /// not a credential: a current host whose chunks are missing or whose bytes aren't a host is
    /// replaced, once no sign-out is pending and no registration could still be bound to it.
    ///
    /// # Errors
    /// Reports a refused read, an unusable host it may not replace, unavailable randomness or any
    /// refused credential operation.
    pub fn host_id(&mut self) -> Result<Secret<Zeroizing<String>>, VaultError> {
        let head = self.authority.current(Kind::Host)?;
        if let Some(active) = &head.active {
            let unusable = match generation::read_active(&self.store, &self.service, active) {
                Ok(bytes) => match decode::<Zeroizing<String>>(&bytes, 128) {
                    Ok(host) if valid_host(&host) => return Ok(Secret::new(host)),
                    _ => VaultError::Unreadable,
                },
                Err(
                    authority::AuthorityError::MissingChunk
                    | authority::AuthorityError::WrongChunkLength,
                ) => VaultError::Store(CredentialStoreError::Unsettled),
                Err(authority::AuthorityError::Store(CredentialStoreError::InvalidBlob)) => {
                    VaultError::Unreadable
                }
                Err(error) => return Err(error.into()),
            };
            if !self.release_host()? {
                return Err(unusable);
            }
        }
        let mut bytes = Zeroizing::new([0u8; 16]);
        getrandom::fill(&mut *bytes)?;
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        let mut host = Zeroizing::new(String::with_capacity(45));
        host.push_str("urn:uuid:");
        for (index, byte) in bytes.iter().enumerate() {
            use std::fmt::Write as _;
            if [4, 6, 8, 10].contains(&index) {
                host.push('-');
            }
            write!(&mut *host, "{byte:02x}").expect("writing into a String cannot fail");
        }
        self.write_expected(Kind::Host, head.revision, &encode(&host, 128)?, None)?;
        Ok(Secret::new(host))
    }

    /// Whether an unusable host may be replaced: no sign-out pending, and no `chatgpt` record or
    /// only a registration never bound to an identity, which is retired first so a client issued
    /// under the old host is never reused with a new one.
    // A registration that holds a subject keeps its broken host, since retiring it unasked would
    // drop the identity check; it reads as missing instead, for Forget to give up.
    fn release_host(&mut self) -> Result<bool, VaultError> {
        if self.marker()?.sign_out.is_some() {
            return Ok(false);
        }
        let head = self.authority.current(Kind::Account)?;
        if head.active.is_none() {
            return Ok(true);
        }
        let Ok(Some(account)) = self.read::<Account>(Kind::Account) else {
            return Ok(false);
        };
        let account = account.expose();
        if account.tokens.is_some() || account.subject.is_some() {
            return Ok(false);
        }
        self.authority
            .remove(&[Kind::Account], None, Some((Kind::Account, head.revision)))?;
        self.sweep();
        Ok(true)
    }

    /// Rereads exactly `expected` as Check does and, only while it is still current and missing a
    /// chunk, its own or a bound registration's host's, with every other chunk of that record
    /// readable at its length, durably promotes a `Discard` sign-out of it and returns `None`.
    /// Otherwise nothing is written, and it returns Check's answer, or `Malformed` or `Unavailable`
    /// for a wrong-length or refused chunk behind a missing one.
    pub(super) fn forget_saved_sign_in(
        &mut self,
        expected: u64,
    ) -> Option<Result<SavedSignIn, SavedSignInFailure>> {
        let checked = self.saved_sign_in(Some(expected));
        if !matches!(&checked, Ok(saved) if matches!(saved.account, Err(SavedSignInFailure::Missing)))
        {
            return Some(checked);
        }
        // Only a bound registration lets its host stand as the evidence; any other account that
        // reads whole now gets Check's answer.
        let lost = match self.read::<Account>(Kind::Account) {
            Ok(Some(account)) if bound(account.expose()) => Kind::Host,
            Ok(_) => return Some(self.saved_sign_in(Some(expected))),
            Err(_) => Kind::Account,
        };
        match self.lost(lost) {
            Ok(true) => {}
            // The record read whole this time, so it gets Check's answer and is never promoted.
            Ok(false) => return Some(self.saved_sign_in(Some(expected))),
            Err(failure) => return Some(Err(failure)),
        }
        self.update_marker(MarkerUpdate::Promote(Disposition::Discard))
            .err()
            .map(|_| Err(SavedSignInFailure::Unavailable))
    }

    /// Reads the marker first, so a pending or unreadable sign-out never exposes usable tokens.
    ///
    /// # Errors
    /// Reports refused reads and malformed or oversized account data.
    pub fn load_account(&self) -> Result<Option<Secret<Account>>, VaultError> {
        if self.marker()?.sign_out.is_some() {
            return Ok(None);
        }
        self.read(Kind::Account)
    }

    pub(super) fn saved_sign_in(
        &self,
        expected: Option<u64>,
    ) -> Result<SavedSignIn, SavedSignInFailure> {
        use SavedSignInFailure::{Changed, Malformed, Missing, Unavailable};

        let marker = self.marker().map_err(|_| Unavailable)?;
        if marker.sign_out.is_some() {
            return Err(Unavailable);
        }
        let (revision, active) = self.authority.observe(Kind::Account).map_err(|error| {
            if matches!(error, authority::AuthorityError::Corrupt) {
                Malformed
            } else {
                Unavailable
            }
        })?;
        if expected.is_some_and(|expected| expected != revision) {
            return Err(Changed);
        }
        let account =
            active.map_err(|_| Malformed).and_then(|active| {
                active
                    .map(|active| {
                        let bytes = generation::read_active(&self.store, &self.service, &active)
                            .map_err(|error| match error {
                                authority::AuthorityError::MissingChunk => Missing,
                                authority::AuthorityError::WrongChunkLength
                                | authority::AuthorityError::Store(
                                    CredentialStoreError::InvalidBlob,
                                ) => Malformed,
                                _ => Unavailable,
                            })?;
                        let account: Account =
                            decode(&bytes, MAX_RECORD_BYTES).map_err(|_| Malformed)?;
                        account.validate().map_err(|_| Malformed)?;
                        Ok(Secret::new(account))
                    })
                    .transpose()
            });
        // A registration bound to an identity keeps its lost host from being replaced, so it can
        // never sign in again: it reads as missing, which Forget can give up.
        let account = match account {
            Ok(Some(registration))
                if bound(registration.expose()) && self.lost(Kind::Host) == Ok(true) =>
            {
                Err(Missing)
            }
            account => account,
        };
        Ok(SavedSignIn {
            revision,
            notice: marker.notice,
            account,
            host: self.read_host(),
        })
    }

    /// The current host if it reads as one; never created or replaced.
    fn read_host(&self) -> Option<Secret<Zeroizing<String>>> {
        let active = self.authority.current(Kind::Host).ok()?.active?;
        let bytes = generation::read_active(&self.store, &self.service, &active).ok()?;
        decode::<Zeroizing<String>>(&bytes, 128)
            .ok()
            .filter(|host| valid_host(host))
            .map(Secret::new)
    }

    /// Whether `kind`'s current generation lacks a chunk. Every chunk is read, so a wrong-length or
    /// refused one is never hidden behind a missing one.
    fn lost(&self, kind: Kind) -> Result<bool, SavedSignInFailure> {
        let active = match self.authority.observe(kind) {
            Ok((_, Ok(Some(active)))) => active,
            Ok((_, Ok(None))) => return Ok(false),
            Ok((_, Err(_))) | Err(authority::AuthorityError::Corrupt) => {
                return Err(SavedSignInFailure::Malformed);
            }
            Err(_) => return Err(SavedSignInFailure::Unavailable),
        };
        generation::has_missing_chunk(&self.store, &self.service, &active).map_err(|error| {
            match error {
                authority::AuthorityError::WrongChunkLength
                | authority::AuthorityError::Store(CredentialStoreError::InvalidBlob) => {
                    SavedSignInFailure::Malformed
                }
                _ => SavedSignInFailure::Unavailable,
            }
        })
    }

    /// Reads the fenced account only for sign-out preparation and registration-only deletion.
    ///
    /// This never authorizes inference or refresh; ordinary use must call [`Self::load_account`].
    ///
    /// # Errors
    /// Refuses without a pending sign-out, or reports refused reads and malformed account data.
    pub fn load_for_sign_out(&self) -> Result<Option<Secret<Account>>, VaultError> {
        if self.marker()?.sign_out.is_none() {
            return Err(VaultError::Fenced);
        }
        self.read(Kind::Account)
    }

    /// Replaces the account with a fresh generation.
    pub fn save_account(&mut self, account: &Secret<Account>) -> SaveResult {
        let result = (|| {
            account.expose().validate()?;
            let bytes = encode(account.expose(), MAX_RECORD_BYTES)?;
            if let Some(sign_out) = self.marker()?.sign_out {
                let account = account.expose();
                if sign_out.phase != Phase::Deleting
                    || sign_out.disposition != Disposition::Keep
                    || account.tokens.is_some()
                    || account.email.is_some()
                    || account.plan_enabled
                {
                    return Err(VaultError::Fenced);
                }
            }
            self.write(Kind::Account, &bytes, None)
        })();
        saved(result)
    }

    /// Reads revocation-only tokens without making them usable as account tokens.
    ///
    /// # Errors
    /// Reports refused reads and malformed, incomplete or oversized revocation records.
    pub fn load_revocations(&self) -> Result<Option<Secret<RevocationList>>, VaultError> {
        self.read(Kind::Revocations)
    }

    /// Commits the revocation record and the sweep flag together.
    pub fn save_revocations(&mut self, list: &Secret<RevocationList>) -> SaveResult {
        let result = (|| {
            list.expose().validate()?;
            let bytes = encode(list.expose(), MAX_RECORD_BYTES)?;
            let marker = self.marker()?;
            if marker
                .sign_out
                .is_some_and(|sign_out| sign_out.phase == Phase::Deleting)
            {
                return Err(VaultError::Fenced);
            }
            let next = marker.merge(MarkerUpdate::BeginSweep)?;
            self.write(Kind::Revocations, &bytes, (next != marker).then_some(next))
        })();
        saved(result)
    }

    /// Reads token-free control state; malformed or unknown layouts fail closed.
    ///
    /// # Errors
    /// Reports an unavailable or damaged authority; a missing marker is never the default.
    pub fn marker(&self) -> Result<SignOutMarker, VaultError> {
        Ok(self.authority.marker()?)
    }

    /// Merges a change into the current persisted marker under the held session lock.
    ///
    /// `Checkpoint` takes evidence from the caller's saved revocation results, before any delete.
    /// Its decision is immutable once the persisted phase is Deleting.
    ///
    /// # Errors
    /// Reports incompatible phases, a refused commit, or a record that's still current.
    pub fn update_marker(&mut self, update: MarkerUpdate) -> Result<SignOutMarker, VaultError> {
        let current = self.marker()?;
        match update {
            MarkerUpdate::SignInCommitted => {
                if current.sign_out.is_some()
                    || self
                        .read::<Account>(Kind::Account)?
                        .is_none_or(|account| account.expose().tokens.is_none())
                {
                    return Err(VaultError::Fenced);
                }
            }
            MarkerUpdate::Checkpoint {
                list_empty_on_disk: true,
            } if current
                .sign_out
                .is_some_and(|sign_out| sign_out.phase == Phase::Revoking) =>
            {
                match self.load_revocations()? {
                    Some(list) if !list.expose().entries.is_empty() => {
                        return Err(VaultError::Fenced);
                    }
                    None => {
                        if self
                            .read::<Account>(Kind::Account)?
                            .is_some_and(|account| account.expose().tokens.is_some())
                        {
                            return Err(VaultError::Fenced);
                        }
                    }
                    Some(_) => {}
                }
            }
            MarkerUpdate::FinishSweep if current.sign_out.is_none() => {
                self.assert_removed(Kind::Revocations)?;
            }
            MarkerUpdate::FinishSignOut => self.assert_sign_out_clean(current)?,
            _ => {}
        }
        let next = current.merge(update)?;
        if next != current {
            self.authority.set_marker(next)?;
        }
        Ok(next)
    }

    /// Removes the account only after a persisted deletion checkpoint.
    pub fn delete_account(&mut self) -> DeleteResult {
        let result = (|| {
            let marker = self.marker()?;
            if marker
                .sign_out
                .is_none_or(|sign_out| sign_out.phase != Phase::Deleting)
            {
                return Err(VaultError::Fenced);
            }
            self.remove(&[Kind::Account], None)
        })();
        deleted(result)
    }

    /// Removes the revocation record while retaining the independent sweep/sign-out marker.
    /// Outside sign-out, the saved list must be empty, or malformed with persisted uncertainty.
    pub fn delete_revocations(&mut self) -> DeleteResult {
        let result = (|| {
            let marker = self.marker()?;
            if !marker.sweep
                || marker
                    .sign_out
                    .is_some_and(|sign_out| sign_out.phase != Phase::Deleting)
            {
                return Err(VaultError::Fenced);
            }
            if marker.sign_out.is_none() {
                match self.load_revocations() {
                    Ok(Some(list)) if !list.expose().entries.is_empty() => {
                        return Err(VaultError::Fenced);
                    }
                    Ok(_) => {}
                    Err(error) if error.is_damage() && marker.outcome_unknown => {}
                    Err(error) => return Err(error),
                }
            }
            self.remove(&[Kind::Revocations], None)
        })();
        deleted(result)
    }

    /// Removes both records after the checkpoint, driven by the marker alone. Keep retains a
    /// readable registration, rewritten without tokens; with none, the account is removed too.
    pub fn delete_for_sign_out(&mut self) -> DeleteResult {
        let result = (|| {
            let sign_out = self
                .marker()?
                .sign_out
                .filter(|sign_out| sign_out.phase == Phase::Deleting)
                .ok_or(VaultError::Fenced)?;
            if sign_out.disposition == Disposition::Keep && self.keep_registration()? {
                self.remove(&[Kind::Revocations], None)
            } else {
                self.remove(&[Kind::Account, Kind::Revocations], None)
            }
        })();
        deleted(result)
    }

    /// Rewrites the account to its registration. False when there's no registration or its data
    /// is damaged, so the caller removes it instead.
    fn keep_registration(&mut self) -> Result<bool, VaultError> {
        // A refused read is retried, never taken as a reason to erase the registration.
        let Some(account) = self.read::<Account>(Kind::Account).or_else(|error| {
            if error.is_damage() {
                Ok(None)
            } else {
                Err(error)
            }
        })?
        else {
            return Ok(false);
        };
        let account = account.expose();
        let registration = Account {
            client_id: account.client_id.clone(),
            subject: account.subject.clone(),
            email: None,
            plan_enabled: false,
            tokens: None,
        };
        if *account != registration {
            self.write(
                Kind::Account,
                &encode(&registration, MAX_RECORD_BYTES)?,
                None,
            )?;
        }
        Ok(true)
    }

    /// Seeds a current key through the same authority path as an adopted paste.
    #[cfg(test)]
    pub(crate) fn save_anthropic_key(&mut self, key: &[u8]) -> Result<(), VaultError> {
        self.write(
            Kind::AnthropicKey,
            &Secret::new(Zeroizing::new(key.to_vec())),
            None,
        )
    }

    fn read_bytes(&self, kind: Kind) -> Result<Option<SecretBytes>, VaultError> {
        let Some(active) = self.authority.current(kind)?.active else {
            return Ok(None);
        };
        Ok(Some(generation::read(&self.store, &self.service, &active)?))
    }

    fn read<T: Record + DeserializeOwned>(
        &self,
        kind: Kind,
    ) -> Result<Option<Secret<T>>, VaultError> {
        let Some(bytes) = self.read_bytes(kind)? else {
            return Ok(None);
        };
        let value: T = decode(&bytes, MAX_RECORD_BYTES)?;
        value.validate()?;
        Ok(Some(Secret::new(value)))
    }

    /// Writes a fresh generation and makes it current, with `marker` in the same commit.
    fn write(
        &mut self,
        kind: Kind,
        bytes: &SecretBytes,
        marker: Option<SignOutMarker>,
    ) -> Result<(), VaultError> {
        let revision = self.authority.current(kind)?.revision;
        self.write_expected(kind, revision, bytes, marker).map(drop)
    }

    fn write_expected(
        &mut self,
        kind: Kind,
        revision: u64,
        bytes: &SecretBytes,
        marker: Option<SignOutMarker>,
    ) -> Result<u64, VaultError> {
        let plan = self.authority.begin(kind, revision, bytes.expose().len())?;
        let candidate = (plan.generation(), plan.layout());
        let result =
            generation::write(&self.store, &self.service, plan, bytes, self.owner.as_ref())
                .and_then(|verified| self.authority.activate(verified, marker));
        let (_, revision) = result.inspect_err(|_| {
            generation::delete_pending(&self.store, &self.service, kind, candidate.0, candidate.1);
        })?;
        self.sweep();
        Ok(revision)
    }

    fn remove(&mut self, kinds: &[Kind], marker: Option<SignOutMarker>) -> Result<(), VaultError> {
        self.authority.remove(kinds, marker, None)?;
        self.sweep();
        Ok(())
    }

    fn assert_removed(&self, kind: Kind) -> Result<(), VaultError> {
        if self.authority.current(kind)?.active.is_some() {
            return Err(VaultError::NotGone);
        }
        Ok(())
    }

    fn assert_sign_out_clean(&self, marker: SignOutMarker) -> Result<(), VaultError> {
        let sign_out = marker.sign_out.ok_or(VaultError::Fenced)?;
        if sign_out.phase != Phase::Deleting {
            return Err(VaultError::Fenced);
        }
        self.assert_removed(Kind::Revocations)?;
        match sign_out.disposition {
            Disposition::Erase | Disposition::Discard => self.assert_removed(Kind::Account),
            Disposition::Keep => match self.read::<Account>(Kind::Account)? {
                Some(account)
                    if account.expose().tokens.is_some()
                        || account.expose().email.is_some()
                        || account.expose().plan_enabled =>
                {
                    Err(VaultError::Fenced)
                }
                _ => Ok(()),
            },
        }
    }

    /// Deletes the 262 names earlier builds wrote, never reading one, until a clean pass in any
    /// open after the first one ends it; a refused delete waits for the next open. Every open
    /// also deletes the old staging name as defense against earlier writers.
    fn sweep_legacy(&mut self) {
        match self.authority.legacy_owed() {
            Ok(true) => {}
            Ok(false) => {
                if self
                    .store
                    .delete(&anthropic_staging_target(&self.service))
                    .is_err()
                {
                    tracing::warn!("a staged key paste wasn't deleted");
                }
                return;
            }
            Err(error) => {
                tracing::warn!(%error, "earlier credential names weren't checked for cleanup");
                return;
            }
        }
        let refused = account_targets(&self.service)
            .filter(|name| self.store.delete(name).is_err())
            .count();
        if refused > 0 {
            tracing::warn!(refused, "earlier credential names weren't all deleted");
        }
        if let Err(error) = self.authority.legacy_deleted(refused) {
            tracing::warn!(%error, "an earlier credential cleanup wasn't recorded");
        }
    }

    /// The store a generation's chunks were recorded in. Staging never falls back to the private
    /// store: without its own staging store, this vault's shell writes into `store`.
    fn store_for(&self, store: authority::Store) -> &S {
        match (store, &self.staging) {
            (authority::Store::Staging, Some(staging)) => staging,
            _ => &self.store,
        }
    }

    /// One bounded pass over removed generations' names. A failure stays owed to a later pass,
    /// and nothing the store returns changes which generation is current.
    fn sweep(&mut self) {
        let batch = match self.authority.retired(SWEEP) {
            Ok(batch) => batch,
            Err(error) => {
                tracing::warn!(%error, "removed credentials weren't listed for cleanup");
                return;
            }
        };
        for retired in &batch {
            let observed =
                generation::sweep(self.store_for(retired.store()), &self.service, retired);
            if let Err(error) = self.authority.observed(retired, observed) {
                tracing::warn!(%error, "a credential cleanup wasn't recorded");
            }
        }
    }

    /// Deletes, in name order, up to [`ORPHAN_LIMIT`] generation names no profile can retire,
    /// and tries at most as many refused deletes; the rest wait for the next open. A name is an
    /// orphan only when this authority has no row for its generation and its stamp names this
    /// profile, which covers a recreated authority, or an authority `gone` finds missing for
    /// good. Unstamped names, from before stamps or from the shell's paste, are kept.
    fn sweep_orphans(&self, own: &Path, gone: impl Fn(&Path) -> bool) {
        let prefix = format!("{}/{CREDENTIAL_GENERATION_SEGMENT}/", self.service);
        let listed = match self.store.owned(&prefix) {
            Ok(listed) => listed,
            Err(CredentialStoreError::Unsupported) => return,
            Err(error) => {
                tracing::warn!(%error, "credential names weren't listed for the orphan sweep");
                return;
            }
        };
        let mut probed = HashMap::new();
        let (mut orphans_seen, mut deleted, mut refused, mut kept_unstamped) = (0, 0, 0, 0);
        for stamped in listed {
            let Some(generation) = generation::generation_of(&self.service, &stamped.target) else {
                continue;
            };
            let Some(owner) = stamped.owner else {
                kept_unstamped += 1;
                continue;
            };
            match self.authority.knows(generation) {
                Ok(false) => {}
                Ok(true) => continue,
                Err(error) => {
                    tracing::warn!(%error, "the orphan sweep couldn't check its authority");
                    break;
                }
            }
            // shortcut: a moved or renamed profile keeps old-path stamps and another same-service
            // profile's sweep removes its sign-ins; upgrade by restamping a profile's own
            // generations at open. The walk also re-resolves each component by path, so an
            // ancestor swapped for a junction between lookups is missed; upgrade to
            // handle-relative no-follow lookups to close that race.
            if owner != own && !*probed.entry(owner).or_insert_with_key(|path| gone(path)) {
                continue;
            }
            orphans_seen += 1;
            if deleted == ORPHAN_LIMIT || refused == ORPHAN_LIMIT {
                continue;
            }
            if self.store.delete(&stamped.target).is_ok() {
                deleted += 1;
            } else {
                refused += 1;
            }
        }
        tracing::info!(
            orphans_seen,
            deleted,
            refused,
            kept_unstamped,
            "swept orphaned credentials"
        );
    }
}

fn saved(result: Result<(), VaultError>) -> SaveResult {
    match result {
        Ok(()) => SaveResult::Committed,
        Err(error) => SaveResult::NotCommitted(error),
    }
}

fn deleted(result: Result<(), VaultError>) -> DeleteResult {
    match result {
        Ok(()) => DeleteResult::Gone,
        Err(error) => DeleteResult::Refused(error),
    }
}

struct JsonBuffer {
    bytes: Zeroizing<Vec<u8>>,
    limit: usize,
}

impl fmt::Debug for JsonBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JsonBuffer(***)")
    }
}

impl Write for JsonBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "record exceeds its byte bound",
            ));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn encode<T: Serialize>(value: &T, limit: usize) -> Result<SecretBytes, VaultError> {
    let mut buffer = JsonBuffer {
        bytes: Zeroizing::new(Vec::with_capacity(limit)),
        limit,
    };
    serde_json::to_writer(&mut buffer, value).map_err(|_| VaultError::Bounds)?;
    Ok(Secret::new(buffer.bytes))
}

pub(super) fn decode<T: DeserializeOwned>(
    bytes: &SecretBytes,
    limit: usize,
) -> Result<T, VaultError> {
    if bytes.expose().len() > limit {
        return Err(VaultError::Bounds);
    }
    serde_json::from_slice(bytes.expose()).map_err(|_| VaultError::Unreadable)
}

/// A tokenless registration bound to an identity, which keeps its host from being replaced.
fn bound(account: &Account) -> bool {
    account.tokens.is_none() && account.subject.is_some()
}

pub(super) fn valid_host(host: &str) -> bool {
    host.len() == 45
        && host.starts_with("urn:uuid:")
        && host.bytes().enumerate().skip(9).all(|(index, byte)| {
            if [17, 22, 27, 32].contains(&index) {
                byte == b'-'
            } else {
                byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
            }
        })
        && host.as_bytes()[23] == b'4'
        && b"89ab".contains(&host.as_bytes()[28])
}

#[cfg(any(test, all(debug_assertions, feature = "test-support")))]
pub(crate) mod fake;
#[cfg(test)]
mod tests;
