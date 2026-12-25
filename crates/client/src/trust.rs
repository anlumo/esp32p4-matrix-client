//! Making this device a trusted one, and the backup of the message keys.
//!
//! Both ways end the same: the device is signed by the user's identity and knows
//! the key of the backup. Either another device of the user hands it over after both
//! have shown the same pictures, or the user types the recovery key.

use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use log::{info, warn};
use matrix_sdk_crypto::olm::ExportedRoomKey;
use matrix_sdk_crypto::secret_storage::SecretStorageKey;
use matrix_sdk_crypto::store::types::{BackupDecryptionKey, CrossSigningKeyExport};
use matrix_sdk_crypto::types::RoomKeyBackupInfo;
use matrix_sdk_crypto::types::requests::OutgoingVerificationRequest;
use matrix_sdk_crypto::{
    SasState, UserIdentity, Verification as Method, VerificationRequest, VerificationRequestState,
};
use ruma::OwnedRoomId;
use ruma::api::client::backup::{
    add_backup_keys, get_backup_keys_for_session, get_latest_backup_info,
};
use ruma::api::client::config::get_global_account_data;
use ruma::api::client::keys::upload_signatures;
use ruma::api::client::to_device::send_event_to_device;
use ruma::events::EventContentFromType;
use ruma::events::GlobalAccountDataEventType;
use ruma::events::secret::request::SecretName;
use ruma::events::secret_storage::key::SecretStorageKeyEventContent;
use serde::Deserialize;
use serde_json::value::RawValue;

use crate::api::{Error, Result};
use crate::client::{Client, internal};

/// Keys fetched from the backup in one go. Each one is a request.
const LOOKUPS: usize = 10;
/// From this on the oldest message keys are deleted if the backup has them, until so
/// much is left. Below `Kv::LIMIT`, so that there always is room for new ones. In percent.
const FULL: usize = 60;
const ENOUGH: usize = 45;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trust {
    /// The account has no identity that could sign a device.
    NoIdentity,
    Unverified,
    Verified,
}

/// Where the verification with another device stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verification {
    /// Another device of the user asks for it.
    Asked,
    /// It is the other device's turn.
    Waiting,
    /// Both devices have to show the same pictures, by their number in the Matrix
    /// specification.
    Compare([u8; 7]),
    Done,
    /// The other device stopped it, or nobody answered.
    Stopped,
}

#[derive(Default)]
pub(crate) struct TrustState {
    current: Mutex<Option<Current>>,
    /// There are message keys that may not be in the backup yet.
    pub(crate) new_keys: AtomicBool,
    /// Sessions that were not in the backup or of no use. Another device may upload
    /// them later, so they are looked up again, less and less often.
    looked_up: Mutex<HashMap<(OwnedRoomId, String), Lookup>>,
    /// How full the store was after the last attempt to make room.
    after_making_room: AtomicUsize,
}

struct Lookup {
    tries: u32,
    again: Instant,
}

/// Until a missing key is looked up again.
fn pause(tries: u32) -> Duration {
    Duration::from_secs(10 << (2 * tries).min(8))
}

struct Current {
    request: VerificationRequest,
    /// The secrets were requested after the end.
    settled: bool,
}

fn is_over(request: &VerificationRequest) -> bool {
    request.is_done() || request.is_cancelled() || request.timed_out() || request.is_passive()
}

fn not_found(e: &Error) -> bool {
    matches!(e, Error::Server(e) if e.status == 404)
}

impl Client {
    /// Whether the user's other devices and contacts can trust this one, and this one
    /// has checked them. When a verification is cut off near its end, the other device
    /// may have signed this one already; then it has to be done again.
    pub fn trust(&self) -> Result<Trust> {
        let identity = self.block(self.machine.get_identity(&self.user, None))?;
        let Some(UserIdentity::Own(identity)) = identity else {
            return Ok(Trust::NoIdentity);
        };
        let device = self.block(self.machine.get_device(&self.user, &self.device, None))?;
        let signed = device.is_some_and(|d| d.is_cross_signed_by_owner());
        Ok(if signed && identity.is_verified() {
            Trust::Verified
        } else {
            Trust::Unverified
        })
    }

    // --- With another device ---

    /// Ask the user's other devices to verify this one.
    pub fn request_verification(&self) -> Result<()> {
        self.refresh_own_keys()?;
        let identity = self.block(self.machine.get_identity(&self.user, None))?;
        let Some(UserIdentity::Own(identity)) = identity else {
            return Err(internal("the account has no identity"));
        };
        let (request, outgoing) = self.block(identity.request_verification())?;
        self.send_verification(outgoing)?;
        *self.trust.current.lock().unwrap() = Some(Current {
            request,
            settled: false,
        });
        Ok(())
    }

    /// A copy, because the screens must not wait for a request to the server.
    fn current_request(&self) -> Option<VerificationRequest> {
        let current = self.trust.current.lock().unwrap();
        current.as_ref().map(|c| c.request.clone())
    }

    /// `None` when there is nothing to show.
    pub fn verification(&self) -> Option<Verification> {
        let request = self.current_request()?;
        Some(match request.state() {
            VerificationRequestState::Done => Verification::Done,
            VerificationRequestState::Cancelled(_) => Verification::Stopped,
            _ if request.timed_out() => Verification::Stopped,
            VerificationRequestState::Requested { .. } => Verification::Asked,
            VerificationRequestState::Transitioned {
                verification: Method::SasV1(sas),
                ..
            } => match sas.state() {
                SasState::KeysExchanged {
                    emojis: Some(pictures),
                    ..
                } => Verification::Compare(pictures.indices),
                SasState::Cancelled(_) => Verification::Stopped,
                SasState::Done { .. } => Verification::Done,
                _ => Verification::Waiting,
            },
            _ => Verification::Waiting,
        })
    }

    /// The user agrees to what another device asked for.
    pub fn accept_verification(&self) -> Result<()> {
        let outgoing = self.current_request().and_then(|r| r.accept());
        outgoing.map_or(Ok(()), |o| self.send_verification(o))
    }

    /// The user has compared the pictures.
    pub fn finish_verification(&self, same: bool) -> Result<()> {
        let state = self.current_request().map(|r| r.state());
        let Some(VerificationRequestState::Transitioned {
            verification: Method::SasV1(sas),
            ..
        }) = state
        else {
            return Ok(());
        };
        if !same {
            let code = ruma::events::key::verification::cancel::CancelCode::MismatchedSas;
            let outgoing = sas.cancel_with_code(code);
            return outgoing.map_or(Ok(()), |o| self.send_verification(o));
        }
        let (outgoing, signatures) = self.block(sas.confirm())?;
        for request in outgoing {
            self.send_verification(request)?;
        }
        if let Some(signatures) = signatures {
            self.api.call(signatures)?;
        }
        Ok(())
    }

    /// Stop a verification that is running, or put the result of the last one away.
    pub fn close_verification(&self) -> Result<()> {
        let current = self.trust.current.lock().unwrap().take();
        let outgoing = current
            .filter(|c| !is_over(&c.request))
            .and_then(|c| c.request.cancel());
        outgoing.map_or(Ok(()), |o| self.send_verification(o))
    }

    /// Do the steps that need no user. Called after every sync.
    pub(crate) fn advance_verification(&self) -> Result<()> {
        let Some(request) = self.pick_request() else {
            return Ok(());
        };
        match request.state() {
            VerificationRequestState::Ready { .. } => {
                // If the other side does the same, the SDK picks one of the two.
                if let Some((_, outgoing)) = self.block(request.start_sas())? {
                    self.send_verification(outgoing)?;
                }
            }
            VerificationRequestState::Transitioned {
                verification: Method::SasV1(sas),
                ..
            } if !sas.we_started() && matches!(sas.state(), SasState::Started { .. }) => {
                if let Some(outgoing) = sas.accept() {
                    self.send_verification(outgoing)?;
                }
            }
            VerificationRequestState::Done if self.settle() => {
                info!("the verification is done");
                // The other device has signed this one.
                self.refresh_own_keys()?;
                self.block(self.machine.query_missing_secrets_from_other_sessions())?;
                self.send_outgoing()?;
            }
            _ => {}
        }
        Ok(())
    }

    /// The current request, or a new one of another device once that is over.
    fn pick_request(&self) -> Option<VerificationRequest> {
        let mut current = self.trust.current.lock().unwrap();
        if current.as_ref().is_none_or(|c| is_over(&c.request)) {
            let requests = self.machine.get_verification_requests(&self.user);
            let new = requests
                .into_iter()
                .find(|r| !is_over(r) && !r.we_started());
            if let Some(request) = new {
                info!("another device asks for a verification");
                *current = Some(Current {
                    request,
                    settled: false,
                });
            }
        }
        current.as_ref().map(|c| c.request.clone())
    }

    /// True once per verification.
    fn settle(&self) -> bool {
        let mut current = self.trust.current.lock().unwrap();
        current
            .as_mut()
            .is_some_and(|c| !std::mem::replace(&mut c.settled, true))
    }

    fn send_verification(&self, request: OutgoingVerificationRequest) -> Result<()> {
        let OutgoingVerificationRequest::ToDevice(request) = request else {
            return Err(internal("verification in a room"));
        };
        let response = self.api.call(send_event_to_device::v3::Request::new_raw(
            request.event_type.clone(),
            request.txn_id.clone(),
            request.messages.clone(),
        ))?;
        let sent = self
            .machine
            .mark_request_as_sent(&request.txn_id, &response);
        self.block(sent)
    }

    fn refresh_own_keys(&self) -> Result<()> {
        use ruma::api::client::keys::get_keys;
        let (id, query) = self.machine.query_keys_for_users([&*self.user]);
        let mut request = get_keys::v3::Request::new();
        request.device_keys = query.device_keys;
        let response = self.api.call(request)?;
        self.block(self.machine.mark_request_as_sent(&id, &response))
    }

    // --- With the recovery key ---

    /// Open the secrets on the server with the recovery key or passphrase, sign this
    /// device and turn the backup on.
    pub fn recover(&self, input: &str) -> Result<()> {
        #[derive(Deserialize)]
        struct DefaultKey {
            key: String,
        }
        let default = self.account_data(GlobalAccountDataEventType::SecretStorageDefaultKey)?;
        let default = default.ok_or(Error::NoRecovery)?;
        let default: DefaultKey = serde_json::from_str(default.get()).map_err(internal)?;
        let kind = GlobalAccountDataEventType::SecretStorageKey(default.key);
        let description = self.account_data(kind.clone())?.ok_or(Error::NoRecovery)?;
        let description = SecretStorageKeyEventContent::from_parts(&kind.to_string(), &description)
            .map_err(internal)?;
        let key = SecretStorageKey::from_account_data(input.trim(), description)
            .map_err(|_| Error::WrongRecoveryKey)?;

        let secret = |name| self.secret(&key, name);
        let export = CrossSigningKeyExport {
            master_key: secret(SecretName::CrossSigningMasterKey)?,
            self_signing_key: secret(SecretName::CrossSigningSelfSigningKey)?,
            user_signing_key: secret(SecretName::CrossSigningUserSigningKey)?,
        };
        // The private keys are only taken if they fit the public ones.
        self.refresh_own_keys()?;
        let status = self.block(self.machine.import_cross_signing_keys(export))?;
        if status.has_self_signing {
            let device = self.block(self.machine.get_device(&self.user, &self.device, None))?;
            let device = device.ok_or_else(|| internal("this device is unknown"))?;
            let signatures: upload_signatures::v3::Request = self.block(device.verify())?;
            self.api.call(signatures)?;
            self.refresh_own_keys()?;
        }
        match secret(SecretName::RecoveryKey)? {
            Some(key) => {
                self.enable_backup(&key)?;
            }
            None => info!("the account has no backup of its message keys"),
        }
        Ok(())
    }

    /// Something from the user's account; `None` if it is not there.
    pub(crate) fn account_data(
        &self,
        kind: GlobalAccountDataEventType,
    ) -> Result<Option<Box<RawValue>>> {
        let request = get_global_account_data::v3::Request::new(self.user.clone(), kind);
        match self.api.call(request) {
            Ok(response) => Ok(Some(response.account_data.into_json())),
            Err(e) if not_found(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn secret(&self, key: &SecretStorageKey, name: SecretName) -> Result<Option<String>> {
        #[derive(Deserialize)]
        struct Secret {
            encrypted: std::collections::BTreeMap<String, serde_json::Value>,
        }
        let Some(stored) = self.account_data(name.clone().into())? else {
            return Ok(None);
        };
        let mut stored: Secret = serde_json::from_str(stored.get()).map_err(internal)?;
        let Some(encrypted) = stored.encrypted.remove(key.key_id()) else {
            return Ok(None);
        };
        let encrypted = serde_json::from_value(encrypted).map_err(internal)?;
        let secret = key.decrypt(&encrypted, &name).map_err(internal)?;
        String::from_utf8(secret).map(Some).map_err(internal)
    }

    // --- Backup of the message keys ---

    /// Whether old messages can be made readable and new keys are kept safe.
    pub fn has_backup(&self) -> bool {
        self.runtime
            .block_on(self.machine.backup_machine().enabled())
    }

    /// Use the backup on the server, if this is its key.
    fn enable_backup(&self, key: &str) -> Result<bool> {
        let key = BackupDecryptionKey::from_base64(key).map_err(internal)?;
        let current = match self.api.call(get_latest_backup_info::v3::Request::new()) {
            Ok(current) => current,
            Err(e) if not_found(&e) => {
                info!("there is no backup on the server");
                return Ok(false);
            }
            Err(e) => return Err(e),
        };
        let description: RoomKeyBackupInfo =
            serde_json::from_str(current.algorithm.json().get()).map_err(internal)?;
        if !key.backup_key_matches(&description) {
            warn!("this is not the key of the backup on the server");
            return Ok(false);
        }
        let backup = self.machine.backup_machine();
        self.block(backup.disable_backup())?;
        let public = key.megolm_v1_public_key();
        public.set_version(current.version.clone());
        self.block(backup.save_decryption_key(Some(key), Some(current.version)))?;
        self.block(backup.enable_backup_v1(public))?;
        self.trust.looked_up.lock().unwrap().clear();
        self.trust.after_making_room.store(0, Ordering::Relaxed);
        self.trust.new_keys.store(true, Ordering::Relaxed);
        info!("the backup of the message keys is on");
        Ok(true)
    }

    /// Another device may have sent the key of the backup. Called after every sync.
    pub(crate) fn take_backup_key(&self) -> Result<()> {
        let store = self.machine.store();
        let keys = self.block(store.get_secrets_from_inbox(&SecretName::RecoveryKey))?;
        if keys.is_empty() {
            return Ok(());
        }
        for key in &keys {
            if self.enable_backup(key)? {
                break;
            }
        }
        self.block(store.delete_secrets_from_inbox(&SecretName::RecoveryKey))
    }

    /// Whether [`Self::fetch_missing_keys`] has something to do.
    pub fn misses_keys(&self) -> bool {
        self.has_backup() && !self.missing_sessions().is_empty()
    }

    /// Whether [`Self::back_up_keys`] has something to do.
    pub fn has_new_keys(&self) -> bool {
        self.trust.new_keys.load(Ordering::Relaxed) && self.has_backup()
    }

    fn missing_sessions(&self) -> BTreeSet<(OwnedRoomId, String)> {
        #[derive(Deserialize)]
        struct Encrypted {
            content: Content,
        }
        #[derive(Deserialize)]
        struct Content {
            session_id: String,
        }
        let rooms = self.rooms.lock().unwrap();
        let looked_up = self.trust.looked_up.lock().unwrap();
        let mut missing = BTreeSet::new();
        for (id, room) in rooms.iter() {
            for (_, original) in room.undecrypted() {
                if let Ok(event) = serde_json::from_str::<Encrypted>(&original) {
                    missing.insert((id.clone(), event.content.session_id));
                }
            }
        }
        let now = Instant::now();
        missing.retain(|session| looked_up.get(session).is_none_or(|l| now >= l.again));
        missing
    }

    /// Look keys of unreadable messages up in the backup, but not all at once.
    /// Returns whether messages became readable.
    pub fn fetch_missing_keys(&self) -> Result<bool> {
        let keys = self.block(self.machine.store().load_backup_keys())?;
        let (Some(key), Some(version)) = (keys.decryption_key, keys.backup_version) else {
            return Ok(false);
        };
        let mut rooms = BTreeSet::new();
        for (room, session) in self.missing_sessions().into_iter().take(LOOKUPS) {
            let request = get_backup_keys_for_session::v3::Request::new(
                version.clone(),
                room.clone(),
                session.clone(),
            );
            match self.api.call(request) {
                Ok(response) => {
                    let stored = response.key_data.deserialize().map_err(internal);
                    let stored = stored.and_then(|data| {
                        key.decrypt_session_data(data.session_data)
                            .map_err(internal)
                    });
                    match stored {
                        Ok(stored) => {
                            let exported = ExportedRoomKey::from_backed_up_room_key(
                                room.clone(),
                                session.clone(),
                                stored,
                            );
                            let import = self.machine.store().import_room_keys(
                                vec![exported],
                                Some(&version),
                                |_, _| {},
                            );
                            self.block(import)?;
                            rooms.insert(room.clone());
                        }
                        Err(e) => warn!("{room}: unusable key in the backup: {e}"),
                    }
                }
                Err(e) if not_found(&e) => {}
                Err(e) => return Err(e),
            }
            let mut looked_up = self.trust.looked_up.lock().unwrap();
            let tries = looked_up
                .get(&(room.clone(), session.clone()))
                .map_or(0, |l| l.tries + 1);
            let again = Instant::now() + pause(tries);
            looked_up.insert((room, session), Lookup { tries, again });
        }
        let mut found = false;
        for room in rooms {
            found |= self.decrypt_waiting(&room);
        }
        Ok(found)
    }

    /// Put new message keys into the backup.
    pub fn back_up_keys(&self) -> Result<()> {
        self.trust.new_keys.store(false, Ordering::Relaxed);
        let result = self.upload_keys();
        if result.is_err() {
            self.trust.new_keys.store(true, Ordering::Relaxed);
        }
        result
    }

    // --- A full store ---

    /// Whether [`Self::make_room`] has something to do. If that did not help, it is
    /// tried again when there is more.
    pub fn needs_room(&self) -> bool {
        let percent = self.kv.percent();
        percent >= FULL && percent > self.trust.after_making_room.load(Ordering::Relaxed)
    }

    /// Delete the oldest message keys that are in the backup. They come back from there
    /// when an old message needs one. Keys that nobody else may have are never deleted.
    pub fn make_room(&self) -> Result<()> {
        self.block(async { self.store.pack_old() })?;
        if self.kv.percent() >= FULL && self.backup_is_there()? {
            let count = self.block(self.store.delete_backed_up(ENOUGH))?;
            info!("deleted {count} message keys that are in the backup");
        }
        self.kv.save_rest().map_err(internal)?;
        let percent = self.kv.percent();
        info!("the store is {percent} % full");
        let after = &self.trust.after_making_room;
        after.store(percent, Ordering::Relaxed);
        Ok(())
    }

    /// Message keys that found no room: they are gone after a restart.
    pub fn unsaved_keys(&self) -> usize {
        self.kv.unsaved()
    }

    /// Whether the server still has the backup that our keys are in, and we can read it.
    fn backup_is_there(&self) -> Result<bool> {
        let keys = self.block(self.machine.store().load_backup_keys())?;
        let (Some(_), Some(version), true) =
            (keys.decryption_key, keys.backup_version, self.has_backup())
        else {
            return Ok(false);
        };
        match self.api.call(get_latest_backup_info::v3::Request::new()) {
            Ok(current) => Ok(current.version == version),
            Err(e) if not_found(&e) => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn upload_keys(&self) -> Result<()> {
        let backup = self.machine.backup_machine();
        while self.has_backup()
            && let Some((id, request)) = self.block(backup.backup())?
        {
            let upload = add_backup_keys::v3::Request::new(request.version, request.rooms);
            match self.api.call(upload) {
                Ok(response) => {
                    self.block(self.machine.mark_request_as_sent(&id, &response))?;
                    // Now more can be deleted.
                    self.trust.after_making_room.store(0, Ordering::Relaxed);
                }
                Err(Error::Server(e))
                    if e.status == 404 || e.code == "M_WRONG_ROOM_KEYS_VERSION" =>
                {
                    warn!("the backup on the server was replaced or deleted");
                    self.block(backup.disable_backup())?;
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_keys_are_looked_up_less_and_less_often() {
        let pauses: Vec<u64> = (0..7).map(|tries| pause(tries).as_secs()).collect();
        assert_eq!(pauses, [10, 40, 160, 640, 2560, 2560, 2560]);
    }
}

/// What Element does when an account is new. Only for tests.
#[cfg(feature = "pc")]
impl Client {
    /// How full the store is, in percent.
    pub fn fullness(&self) -> usize {
        self.kv.percent()
    }

    /// Message keys that are there, and how many of them are in the backup.
    pub fn key_counts(&self) -> Result<(usize, usize)> {
        let counts = self.block(self.machine.backup_machine().room_key_counts())?;
        Ok((counts.total, counts.backed_up))
    }

    /// Take in the keys of so many sessions of nobody, as if they came from the backup
    /// or not.
    pub fn import_made_up_keys(
        &self,
        room: &ruma::RoomId,
        count: usize,
        backed_up: bool,
    ) -> Result<()> {
        use matrix_sdk_crypto::types::EventEncryptionAlgorithm::MegolmV1AesSha2;
        use matrix_sdk_crypto::vodozemac::megolm::{
            GroupSession, InboundGroupSession, SessionConfig,
        };
        let sender_key = self.machine.identity_keys().curve25519;
        let keys = (0..count).map(|_| {
            let session = GroupSession::new(SessionConfig::version_1());
            let key = session.session_key();
            ExportedRoomKey {
                algorithm: MegolmV1AesSha2,
                room_id: room.to_owned(),
                sender_key,
                session_id: session.session_id(),
                session_key: InboundGroupSession::new(&key, SessionConfig::version_1())
                    .export_at_first_known_index(),
                sender_claimed_keys: Default::default(),
                forwarding_curve25519_key_chain: Vec::new(),
                shared_history: false,
            }
        });
        let keys = keys.collect();
        let stored = self.block(self.machine.store().load_backup_keys())?;
        let version = stored.backup_version.filter(|_| backed_up);
        let store = self.machine.store();
        self.block(store.import_room_keys(keys, version.as_deref(), |_, _| {}))?;
        Ok(())
    }

    /// Create an identity and sign this device with it. The server asks for no
    /// password when the account never had one.
    pub fn create_identity(&self) -> Result<()> {
        use ruma::api::client::keys::upload_signing_keys;
        let created = self.block(self.machine.bootstrap_cross_signing(true))?;
        if let Some(upload) = &created.upload_keys_req {
            self.send_request(upload)?;
        }
        let keys = created.upload_signing_keys_req;
        let mut request = upload_signing_keys::v3::Request::new();
        let raw = |key: Option<_>| -> Result<_> {
            key.map(|k| ruma::serde::Raw::new(&k).map(|r| r.cast_unchecked()))
                .transpose()
                .map_err(internal)
        };
        request.master_key = raw(keys.master_key)?;
        request.self_signing_key = raw(keys.self_signing_key)?;
        request.user_signing_key = raw(keys.user_signing_key)?;
        self.api.call(request)?;
        self.api.call(created.upload_signatures_req)?;
        self.refresh_own_keys()
    }

    /// Put the secrets on the server and turn the backup on. Returns the recovery
    /// key.
    pub fn create_recovery(&self) -> Result<String> {
        use ruma::api::client::backup::create_backup_version;
        use ruma::api::client::config::set_global_account_data;
        let put = |kind: GlobalAccountDataEventType, content: serde_json::Value| {
            let content = serde_json::value::to_raw_value(&content).map_err(internal)?;
            let request = set_global_account_data::v3::Request::new_raw(
                self.user.clone(),
                kind,
                ruma::serde::Raw::from_json(content),
            );
            self.api.call(request).map(|_| ())
        };
        let mut random = [0; 32];
        getrandom::fill(&mut random).map_err(internal)?;
        let backup_key = BackupDecryptionKey::from_bytes(&random);
        let info = serde_json::value::to_raw_value(&backup_key.to_backup_info());
        let request = create_backup_version::v3::Request::new(ruma::serde::Raw::from_json(
            info.map_err(internal)?,
        ));
        self.api.call(request)?;

        let key = SecretStorageKey::new();
        let description = serde_json::to_value(key.event_content()).map_err(internal)?;
        put(key.event_type(), description)?;
        put(
            GlobalAccountDataEventType::SecretStorageDefaultKey,
            serde_json::json!({"key": key.key_id()}),
        )?;
        let export = self.block(self.machine.export_cross_signing_keys())?;
        let export = export.ok_or_else(|| internal("no identity"))?;
        for (name, secret) in [
            (SecretName::CrossSigningMasterKey, export.master_key.clone()),
            (
                SecretName::CrossSigningSelfSigningKey,
                export.self_signing_key.clone(),
            ),
            (
                SecretName::CrossSigningUserSigningKey,
                export.user_signing_key.clone(),
            ),
            (SecretName::RecoveryKey, Some(backup_key.to_base64())),
        ] {
            let secret = secret.ok_or_else(|| internal("incomplete identity"))?;
            let encrypted = key.encrypt(secret.into_bytes(), &name);
            let encrypted = serde_json::to_value(encrypted).map_err(internal)?;
            let content = serde_json::json!({"encrypted": {key.key_id(): encrypted}});
            put(name.into(), content)?;
        }
        self.enable_backup(&backup_key.to_base64())?;
        self.back_up_keys()?;
        Ok(key.to_base58())
    }
}
