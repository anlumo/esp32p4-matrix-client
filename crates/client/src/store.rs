//! Storage for matrix-sdk-crypto in the key-value store in flash.
//!
//! The layout follows the SDK's SQLite store. Keys are a table name and the
//! columns to search by, separated by [`SEP`]; values are packed JSON (pack.rs).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use matrix_sdk_common::cross_process_lock::CrossProcessLockGeneration;
use matrix_sdk_crypto::olm::{
    InboundGroupSession, OlmMessageHash, OutboundGroupSession, PickledInboundGroupSession,
    PrivateCrossSigningIdentity, SenderDataType, StaticAccountData,
};
use matrix_sdk_crypto::store::types::{
    BackupKeys, Changes, DehydratedDeviceKey, PendingChanges, RoomKeyCounts, RoomKeyWithheldEntry,
    RoomPendingKeyBundleDetails, RoomSettings, StoredRoomKeyBundleData,
};
use matrix_sdk_crypto::store::{CryptoStore, CryptoStoreError};
use matrix_sdk_crypto::vodozemac::Curve25519PublicKey;
use matrix_sdk_crypto::{
    Account, DeviceData, GossipRequest, SecretInfo, Session, TrackedUser, UserIdentityData,
};
use p4m_core::kv::{Batch, Kv};
use ruma::events::secret::request::SecretName;
use ruma::{DeviceId, MilliSecondsSinceUnixEpoch, OwnedDeviceId, RoomId, TransactionId, UserId};
use serde::Serialize;
use serde::de::DeserializeOwned;
use zeroize::Zeroizing;

use crate::pack::{is_packed, pack, unpack};

/// Occurs in no Matrix identifier and no base64.
const SEP: char = '\0';

const ACCOUNT: &str = "account";
const IDENTITY: &str = "identity";
const NEXT_BATCH: &str = "next_batch";
const BACKUP_KEY: &str = "backup_key";
const BACKUP_VERSION: &str = "backup_version";
const DEHYDRATION_KEY: &str = "dehydration_key";

type Result<T, E = CryptoStoreError> = std::result::Result<T, E>;

struct Lease {
    holder: String,
    expires: u64,
    generation: CrossProcessLockGeneration,
}

#[derive(Clone)]
pub struct FlashCryptoStore {
    kv: Arc<Kv>,
    account: Arc<Mutex<Option<StaticAccountData>>>,
    /// Held while something is read, changed and written back.
    saving: Arc<tokio::sync::Mutex<()>>,
    /// Only this process uses the store, so its locks need not survive it.
    leases: Arc<Mutex<HashMap<String, Lease>>>,
    /// The next number of a message key, see [`Numbered`].
    next: Arc<AtomicU32>,
}

impl std::fmt::Debug for FlashCryptoStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FlashCryptoStore")
    }
}

fn key(table: &str, columns: &[&str]) -> String {
    let mut key = table.to_string();
    for column in columns {
        key.push(SEP);
        key.push_str(column);
    }
    key
}

/// Start of all keys with these first columns.
fn prefix(table: &str, columns: &[&str]) -> String {
    key(table, columns) + "\0"
}

fn json(value: &impl Serialize) -> Result<Vec<u8>> {
    Ok(pack(&serde_json::to_vec(value)?))
}

fn read<T: DeserializeOwned>(value: &[u8]) -> Result<T> {
    Ok(serde_json::from_slice(&unpack(value))?)
}

fn unpickle_inbound(value: &[u8]) -> Result<InboundGroupSession> {
    let pickle: PickledInboundGroupSession = read(value)?;
    Ok(InboundGroupSession::from_pickle(pickle)?)
}

/// Message keys have a number in front that counts up, to know the oldest ones.
#[derive(Serialize)]
struct Numbered<'a> {
    number: u32,
    #[serde(flatten)]
    pickle: &'a PickledInboundGroupSession,
}

/// 0 for those from before there were numbers.
fn number(value: &[u8]) -> u32 {
    let digits = value.strip_prefix(b"{\"number\":").unwrap_or_default();
    let digits = digits.iter().take_while(|b| b.is_ascii_digit());
    digits.fold(0, |n, b| n * 10 + u32::from(b - b'0'))
}

/// Without unpacking and reading all of it. Inside of a text the quotes would have
/// backslashes.
fn is_backed_up(value: &[u8]) -> bool {
    let field = b"\"backed_up\":true";
    value.windows(field.len()).any(|w| w == field)
}

impl FlashCryptoStore {
    pub fn new(kv: Arc<Kv>) -> Self {
        let mut last = 0;
        kv.visit(&prefix("inbound", &[]), |_, value| {
            last = last.max(number(value));
        });
        Self {
            kv,
            account: Default::default(),
            saving: Default::default(),
            leases: Default::default(),
            next: Arc::new(AtomicU32::new(last + 1)),
        }
    }

    async fn put_inbound(&self, batch: &mut Batch, session: &InboundGroupSession) -> Result<()> {
        let key = key(
            "inbound",
            &[session.room_id().as_str(), session.session_id()],
        );
        let mut known = None;
        // One is enough, others can only have longer keys.
        self.kv.visit(&key, |found, value| {
            if found == key {
                known = Some(number(value));
            }
        });
        let next = || self.next.fetch_add(1, Ordering::Relaxed);
        let numbered = Numbered {
            number: known.unwrap_or_else(next),
            pickle: &session.pickle().await,
        };
        batch.put_if_room(key, json(&numbered)?);
        Ok(())
    }

    /// Entries from before there was packing take almost twice the space.
    pub fn pack_old(&self) -> Result<()> {
        let mut old = Vec::new();
        self.kv.visit(&prefix("inbound", &[]), |key, value| {
            if !is_packed(value) {
                old.push(key.to_string());
            }
        });
        for keys in old.chunks(32) {
            let _saving = self.saving.try_lock();
            if _saving.is_err() {
                // It comes up again.
                return Ok(());
            }
            let mut batch = Batch::default();
            for key in keys {
                if let Some(value) = self.kv.get(key) {
                    batch.put_if_room(key.clone(), pack(&value));
                }
            }
            self.write(batch)?;
        }
        Ok(())
    }

    /// Delete the oldest message keys that are in the backup until the store is only
    /// so full. Returns how many.
    pub async fn delete_backed_up(&self, percent: usize) -> Result<usize> {
        let _saving = self.saving.lock().await;
        let mut keys = Vec::new();
        self.kv.visit(&prefix("inbound", &[]), |key, value| {
            if is_backed_up(value) {
                keys.push((number(value), key.to_string()));
            }
        });
        keys.sort();
        let mut count = 0;
        for keys in keys.chunks(32) {
            if self.kv.percent() < percent {
                break;
            }
            let mut batch = Batch::default();
            keys.iter().for_each(|(_, key)| batch.delete(key));
            self.write(batch)?;
            count += keys.len();
        }
        Ok(count)
    }

    fn write(&self, batch: Batch) -> Result<()> {
        self.kv.write(batch).map_err(CryptoStoreError::backend)
    }

    fn load<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        let value = self.kv.get(key);
        value.map(|v| read(&v)).transpose()
    }

    fn load_all<T: DeserializeOwned>(&self, prefix: &str) -> Result<Vec<T>> {
        let rows = self.kv.scan(prefix).into_iter();
        rows.map(|(_, v)| read(&v)).collect()
    }

    fn inbound(&self, prefix: &str) -> Result<Vec<InboundGroupSession>> {
        let rows = self.kv.scan(prefix).into_iter();
        rows.map(|(_, v)| unpickle_inbound(&v)).collect()
    }

    fn get_static_account(&self) -> Option<StaticAccountData> {
        self.account.lock().unwrap().clone()
    }
}

#[async_trait]
impl CryptoStore for FlashCryptoStore {
    type Error = CryptoStoreError;

    async fn load_account(&self) -> Result<Option<Account>> {
        let Some(pickle) = self.load(ACCOUNT)? else {
            return Ok(None);
        };
        let account = Account::from_pickle(pickle)?;
        *self.account.lock().unwrap() = Some(account.static_data().clone());
        Ok(Some(account))
    }

    async fn load_identity(&self) -> Result<Option<PrivateCrossSigningIdentity>> {
        let pickle = self.load(IDENTITY)?;
        pickle
            .map(PrivateCrossSigningIdentity::from_pickle)
            .transpose()
            .map_err(CryptoStoreError::backend)
    }

    async fn save_pending_changes(&self, changes: PendingChanges) -> Result<()> {
        let Some(account) = changes.account else {
            return Ok(());
        };
        let mut batch = Batch::default();
        batch.put(ACCOUNT, json(&account.pickle())?);
        self.write(batch)?;
        *self.account.lock().unwrap() = Some(account.static_data().clone());
        Ok(())
    }

    async fn save_changes(&self, changes: Changes) -> Result<()> {
        let _saving = self.saving.lock().await;
        let mut batch = Batch::default();

        if let Some(identity) = changes.private_identity {
            batch.put(IDENTITY, json(&identity.pickle().await)?);
        }
        if let Some(token) = changes.next_batch_token {
            batch.put(NEXT_BATCH, json(&token)?);
        }
        if let Some(backup_key) = changes.backup_decryption_key {
            batch.put(BACKUP_KEY, json(&backup_key)?);
        }
        if let Some(version) = changes.backup_version {
            batch.put(BACKUP_VERSION, json(&version)?);
        }
        if let Some(dehydration_key) = changes.dehydrated_device_pickle_key {
            batch.put(DEHYDRATION_KEY, json(&dehydration_key)?);
        }
        for session in changes.sessions {
            let columns = [&session.sender_key().to_base64(), session.session_id()];
            batch.put(key("session", &columns), json(&session.pickle().await)?);
        }
        for session in &changes.inbound_group_sessions {
            self.put_inbound(&mut batch, session).await?;
        }
        for session in changes.outbound_group_sessions {
            let columns = [session.room_id().as_str()];
            batch.put(key("outbound", &columns), json(&session.pickle().await)?);
        }
        for device in changes.devices.new.iter().chain(&changes.devices.changed) {
            let columns = [device.user_id().as_str(), device.device_id().as_str()];
            batch.put(key("device", &columns), json(device)?);
        }
        for device in &changes.devices.deleted {
            let columns = [device.user_id().as_str(), device.device_id().as_str()];
            batch.delete(key("device", &columns));
        }
        for user in changes
            .identities
            .changed
            .iter()
            .chain(&changes.identities.new)
        {
            batch.put(key("user", &[user.user_id().as_str()]), json(user)?);
        }
        for hash in &changes.message_hashes {
            batch.put(key("olm_hash", &[&hash.sender_key, &hash.hash]), "");
        }
        // A new request for a secret replaces the older ones for the same secret.
        let mut requests: Vec<GossipRequest> = Vec::new();
        if !changes.key_requests.is_empty() {
            requests = self.load_all(&prefix("request", &[]))?;
        }
        for request in changes.key_requests {
            requests.retain(|old| {
                let replaced = old.info == request.info && old.request_id != request.request_id;
                if replaced {
                    batch.delete(key("request", &[old.request_id.as_str()]));
                }
                !replaced
            });
            let columns = [request.request_id.as_str()];
            batch.put(key("request", &columns), json(&request)?);
            requests.push(request);
        }
        for (room, sessions) in &changes.withheld_session_info {
            for (session, entry) in sessions {
                batch.put(key("withheld", &[room.as_str(), session]), json(entry)?);
            }
        }
        for (room, settings) in &changes.room_settings {
            batch.put(key("settings", &[room.as_str()]), json(settings)?);
        }
        let mut secrets: HashMap<String, Vec<String>> = HashMap::new();
        for item in &changes.secrets {
            let inbox = key("secret", &[item.secret_name.as_str()]);
            if !secrets.contains_key(&inbox) {
                let stored = self.load(&inbox)?.unwrap_or_default();
                secrets.insert(inbox.clone(), stored);
            }
            let known = secrets.get_mut(&inbox).unwrap();
            if !known.contains(&item.secret) {
                known.push(item.secret.to_string());
            }
        }
        for (inbox, values) in &secrets {
            batch.put(inbox.clone(), json(values)?);
        }
        for bundle in &changes.received_room_key_bundles {
            let columns = [
                bundle.bundle_data.room_id.as_str(),
                bundle.sender_user.as_str(),
            ];
            batch.put(key("bundle", &columns), json(bundle)?);
        }
        for room in &changes.room_key_backups_fully_downloaded {
            batch.put(key("downloaded", &[room.as_str()]), "");
        }
        for (room, details) in &changes.rooms_pending_key_bundle {
            let key = key("pending_bundle", &[room.as_str()]);
            match details {
                Some(details) => batch.put(key, json(details)?),
                None => batch.delete(key),
            }
        }
        self.write(batch)
    }

    async fn save_inbound_group_sessions(
        &self,
        sessions: Vec<InboundGroupSession>,
        // Like the SQLite store, this one only knows whether a session is in the
        // current backup, and the session itself says so.
        _backed_up_to_version: Option<&str>,
    ) -> Result<()> {
        let changes = Changes {
            inbound_group_sessions: sessions,
            ..Changes::default()
        };
        self.save_changes(changes).await
    }

    async fn get_sessions(&self, sender_key: &str) -> Result<Option<Vec<Session>>> {
        let pickles = self.load_all(&prefix("session", &[sender_key]))?;
        if pickles.is_empty() {
            return Ok(None);
        }
        let device_keys = self.get_own_device().await?.as_device_keys().clone();
        let sessions = pickles.into_iter().map(|pickle| {
            Session::from_pickle(device_keys.clone(), pickle).map_err(CryptoStoreError::backend)
        });
        Ok(Some(sessions.collect::<Result<_>>()?))
    }

    async fn get_inbound_group_session(
        &self,
        room_id: &RoomId,
        session_id: &str,
    ) -> Result<Option<InboundGroupSession>> {
        let value = self
            .kv
            .get(&key("inbound", &[room_id.as_str(), session_id]));
        value.map(|v| unpickle_inbound(&v)).transpose()
    }

    async fn get_withheld_info(
        &self,
        room_id: &RoomId,
        session_id: &str,
    ) -> Result<Option<RoomKeyWithheldEntry>> {
        self.load(&key("withheld", &[room_id.as_str(), session_id]))
    }

    async fn get_withheld_sessions_by_room_id(
        &self,
        room_id: &RoomId,
    ) -> Result<Vec<RoomKeyWithheldEntry>> {
        self.load_all(&prefix("withheld", &[room_id.as_str()]))
    }

    async fn get_inbound_group_sessions(&self) -> Result<Vec<InboundGroupSession>> {
        self.inbound(&prefix("inbound", &[]))
    }

    async fn inbound_group_session_counts(
        &self,
        _backup_version: Option<&str>,
    ) -> Result<RoomKeyCounts> {
        let sessions = self.inbound(&prefix("inbound", &[]))?;
        Ok(RoomKeyCounts {
            total: sessions.len(),
            backed_up: sessions.iter().filter(|s| s.backed_up()).count(),
        })
    }

    async fn get_inbound_group_sessions_by_room_id(
        &self,
        room_id: &RoomId,
    ) -> Result<Vec<InboundGroupSession>> {
        self.inbound(&prefix("inbound", &[room_id.as_str()]))
    }

    async fn get_inbound_group_sessions_for_device_batch(
        &self,
        curve_key: Curve25519PublicKey,
        sender_data_type: SenderDataType,
        after_session_id: Option<String>,
        limit: usize,
    ) -> Result<Vec<InboundGroupSession>> {
        let mut sessions = self.inbound(&prefix("inbound", &[]))?;
        sessions.retain(|s| {
            s.sender_key() == curve_key
                && s.sender_data_type() == sender_data_type
                && after_session_id
                    .as_deref()
                    .is_none_or(|after| s.session_id() > after)
        });
        sessions.sort_by(|a, b| a.session_id().cmp(b.session_id()));
        sessions.truncate(limit);
        Ok(sessions)
    }

    async fn inbound_group_sessions_for_backup(
        &self,
        _backup_version: &str,
        limit: usize,
    ) -> Result<Vec<InboundGroupSession>> {
        // There can be thousands, and after each new key this is asked.
        let mut waiting = Vec::new();
        self.kv.visit(&prefix("inbound", &[]), |_, value| {
            if waiting.len() < limit && !is_backed_up(value) {
                waiting.push(value.to_vec());
            }
        });
        waiting.iter().map(|v| unpickle_inbound(v)).collect()
    }

    async fn mark_inbound_group_sessions_as_backed_up(
        &self,
        _backup_version: &str,
        room_and_session_ids: &[(&RoomId, &str)],
    ) -> Result<()> {
        let _saving = self.saving.lock().await;
        let mut batch = Batch::default();
        for (room, session) in room_and_session_ids {
            if let Some(session) = self.get_inbound_group_session(room, session).await? {
                session.mark_as_backed_up();
                self.put_inbound(&mut batch, &session).await?;
            }
        }
        self.write(batch)
    }

    async fn reset_backup_state(&self) -> Result<()> {
        let _saving = self.saving.lock().await;
        let mut batch = Batch::default();
        for session in self.inbound(&prefix("inbound", &[]))? {
            session.reset_backup_state();
            self.put_inbound(&mut batch, &session).await?;
        }
        self.write(batch)
    }

    async fn load_backup_keys(&self) -> Result<BackupKeys> {
        Ok(BackupKeys {
            decryption_key: self.load(BACKUP_KEY)?,
            backup_version: self.load(BACKUP_VERSION)?,
        })
    }

    async fn load_dehydrated_device_pickle_key(&self) -> Result<Option<DehydratedDeviceKey>> {
        self.load(DEHYDRATION_KEY)
    }

    async fn delete_dehydrated_device_pickle_key(&self) -> Result<()> {
        let mut batch = Batch::default();
        batch.delete(DEHYDRATION_KEY);
        self.write(batch)
    }

    async fn get_outbound_group_session(
        &self,
        room_id: &RoomId,
    ) -> Result<Option<OutboundGroupSession>> {
        let Some(pickle) = self.load(&key("outbound", &[room_id.as_str()]))? else {
            return Ok(None);
        };
        let account = self
            .get_static_account()
            .ok_or(CryptoStoreError::AccountUnset)?;
        let session =
            OutboundGroupSession::from_pickle(account.device_id, account.identity_keys, pickle)?;
        Ok(Some(session))
    }

    async fn load_tracked_users(&self) -> Result<Vec<TrackedUser>> {
        self.load_all(&prefix("tracked", &[]))
    }

    async fn save_tracked_users(&self, users: &[(&UserId, bool)]) -> Result<()> {
        let mut batch = Batch::default();
        for (user, dirty) in users {
            let tracked = TrackedUser {
                user_id: (*user).into(),
                dirty: *dirty,
            };
            batch.put(key("tracked", &[user.as_str()]), json(&tracked)?);
        }
        self.write(batch)
    }

    async fn get_device(
        &self,
        user_id: &UserId,
        device_id: &DeviceId,
    ) -> Result<Option<DeviceData>> {
        self.load(&key("device", &[user_id.as_str(), device_id.as_str()]))
    }

    async fn get_user_devices(
        &self,
        user_id: &UserId,
    ) -> Result<HashMap<OwnedDeviceId, DeviceData>> {
        let devices: Vec<DeviceData> = self.load_all(&prefix("device", &[user_id.as_str()]))?;
        let by_id = devices.into_iter().map(|d| (d.device_id().to_owned(), d));
        Ok(by_id.collect())
    }

    async fn get_own_device(&self) -> Result<DeviceData> {
        let account = self
            .get_static_account()
            .ok_or(CryptoStoreError::AccountUnset)?;
        let device = self
            .get_device(&account.user_id, &account.device_id)
            .await?;
        device.ok_or(CryptoStoreError::AccountUnset)
    }

    async fn get_user_identity(&self, user_id: &UserId) -> Result<Option<UserIdentityData>> {
        self.load(&key("user", &[user_id.as_str()]))
    }

    async fn is_message_known(&self, hash: &OlmMessageHash) -> Result<bool> {
        let key = key("olm_hash", &[&hash.sender_key, &hash.hash]);
        Ok(self.kv.get(&key).is_some())
    }

    async fn get_outgoing_secret_requests(
        &self,
        request_id: &TransactionId,
    ) -> Result<Option<GossipRequest>> {
        self.load(&key("request", &[request_id.as_str()]))
    }

    async fn get_secret_request_by_info(
        &self,
        secret_info: &SecretInfo,
    ) -> Result<Option<GossipRequest>> {
        let requests: Vec<GossipRequest> = self.load_all(&prefix("request", &[]))?;
        Ok(requests.into_iter().find(|r| r.info == *secret_info))
    }

    async fn get_unsent_secret_requests(&self) -> Result<Vec<GossipRequest>> {
        let mut requests: Vec<GossipRequest> = self.load_all(&prefix("request", &[]))?;
        requests.retain(|r| !r.sent_out);
        Ok(requests)
    }

    async fn delete_outgoing_secret_requests(&self, request_id: &TransactionId) -> Result<()> {
        let mut batch = Batch::default();
        batch.delete(key("request", &[request_id.as_str()]));
        self.write(batch)
    }

    async fn get_secrets_from_inbox(
        &self,
        secret_name: &SecretName,
    ) -> Result<Vec<Zeroizing<String>>> {
        let secrets: Option<Vec<String>> = self.load(&key("secret", &[secret_name.as_str()]))?;
        let secrets = secrets.unwrap_or_default().into_iter();
        Ok(secrets.map(Zeroizing::new).collect())
    }

    async fn delete_secrets_from_inbox(&self, secret_name: &SecretName) -> Result<()> {
        let _saving = self.saving.lock().await;
        let mut batch = Batch::default();
        batch.delete(key("secret", &[secret_name.as_str()]));
        self.write(batch)
    }

    async fn get_room_settings(&self, room_id: &RoomId) -> Result<Option<RoomSettings>> {
        self.load(&key("settings", &[room_id.as_str()]))
    }

    async fn get_received_room_key_bundle_data(
        &self,
        room_id: &RoomId,
        user_id: &UserId,
    ) -> Result<Option<StoredRoomKeyBundleData>> {
        self.load(&key("bundle", &[room_id.as_str(), user_id.as_str()]))
    }

    async fn get_pending_key_bundle_details_for_room(
        &self,
        room_id: &RoomId,
    ) -> Result<Option<RoomPendingKeyBundleDetails>> {
        self.load(&key("pending_bundle", &[room_id.as_str()]))
    }

    async fn get_all_rooms_pending_key_bundles(&self) -> Result<Vec<RoomPendingKeyBundleDetails>> {
        self.load_all(&prefix("pending_bundle", &[]))
    }

    async fn has_downloaded_all_room_keys(&self, room_id: &RoomId) -> Result<bool> {
        Ok(self
            .kv
            .get(&key("downloaded", &[room_id.as_str()]))
            .is_some())
    }

    async fn get_custom_value(&self, name: &str) -> Result<Option<Vec<u8>>> {
        Ok(self.kv.get(&key("custom", &[name])))
    }

    async fn set_custom_value(&self, name: &str, value: Vec<u8>) -> Result<()> {
        let mut batch = Batch::default();
        batch.put(key("custom", &[name]), value);
        self.write(batch)
    }

    async fn remove_custom_value(&self, name: &str) -> Result<()> {
        let mut batch = Batch::default();
        batch.delete(key("custom", &[name]));
        self.write(batch)
    }

    async fn try_take_leased_lock(
        &self,
        lease_duration_ms: u32,
        key: &str,
        holder: &str,
    ) -> Result<Option<CrossProcessLockGeneration>> {
        let now = u64::from(MilliSecondsSinceUnixEpoch::now().get());
        let expires = now + u64::from(lease_duration_ms);
        let mut leases = self.leases.lock().unwrap();
        let generation = match leases.get(key) {
            None => 1,
            Some(lease) if lease.holder == holder => lease.generation,
            Some(lease) if lease.expires < now => lease.generation + 1,
            Some(_) => return Ok(None),
        };
        let lease = Lease {
            holder: holder.into(),
            expires,
            generation,
        };
        leases.insert(key.into(), lease);
        Ok(Some(generation))
    }

    async fn next_batch_token(&self) -> Result<Option<String>> {
        self.load(NEXT_BATCH)
    }

    async fn delete_next_batch_token(&self) -> Result<()> {
        let mut batch = Batch::default();
        batch.delete(NEXT_BATCH);
        self.write(batch)
    }

    async fn close(&self) -> Result<()> {
        Ok(())
    }

    async fn reopen(&self) -> Result<()> {
        Ok(())
    }

    async fn get_size(&self) -> Result<Option<usize>> {
        Ok(Some(self.kv.used()))
    }
}

/// The SDK's own tests for stores. Each one that opens a store again reads it
/// back from the (simulated) flash.
#[cfg(test)]
// The macros ask for features of the SDK as if they were ours.
#[allow(unexpected_cfgs)]
mod tests {
    use matrix_sdk_crypto::vodozemac::Ed25519PublicKey;
    use matrix_sdk_crypto::{cryptostore_integration_tests, cryptostore_integration_tests_time};
    use p4m_core::kv::MemoryFlash;

    use super::*;

    static FLASHES: Mutex<Option<HashMap<String, MemoryFlash>>> = Mutex::new(None);

    async fn get_store(name: &str, _passphrase: Option<&str>, clear: bool) -> FlashCryptoStore {
        let mut flashes = FLASHES.lock().unwrap();
        let flashes = flashes.get_or_insert_default();
        if clear {
            flashes.remove(name);
        }
        let flash = flashes
            .entry(name.into())
            .or_insert_with(|| MemoryFlash::new(8 << 20));
        let kv = Kv::open(Box::new(flash.clone())).unwrap();
        FlashCryptoStore::new(Arc::new(kv))
    }

    /// Values from before they were packed and numbered.
    #[tokio::test]
    async fn older_message_keys_are_read_and_packed() {
        use matrix_sdk_crypto::vodozemac::megolm::{GroupSession, SessionConfig};
        let store = get_store("older", None, true).await;
        let config = SessionConfig::version_1();
        let room = RoomId::parse("!a:b").unwrap();
        let sender = Curve25519PublicKey::from_bytes([1; 32]);
        let mut ids = Vec::new();
        for i in 0..40 {
            let key = GroupSession::new(config).session_key();
            let algorithm = matrix_sdk_crypto::types::EventEncryptionAlgorithm::MegolmV1AesSha2;
            let (signing, data) = (
                Ed25519PublicKey::from_slice(&[0; 32]).unwrap(),
                Default::default(),
            );
            let session = InboundGroupSession::new(
                sender, signing, &room, &key, data, None, algorithm, None, false,
            );
            let session = session.unwrap();
            ids.push(session.session_id().to_string());
            let mut batch = Batch::default();
            let name = key_of(&room, &session);
            if i < 39 {
                batch.put(name, serde_json::to_vec(&session.pickle().await).unwrap());
            } else {
                store.put_inbound(&mut batch, &session).await.unwrap();
            }
            store.write(batch).unwrap();
        }
        let before = store.kv.used();
        store.pack_old().unwrap();
        assert!(
            store.kv.used() < before * 7 / 10,
            "{} of {before}",
            store.kv.used()
        );
        let mut packed = 0;
        store.kv.visit("inbound", |_, value| {
            packed += usize::from(is_packed(value))
        });
        assert_eq!(packed, 40);
        for id in &ids {
            let session = store.get_inbound_group_session(&room, id).await.unwrap();
            assert_eq!(session.unwrap().session_id(), id);
        }
        // They are older than the numbered one, also after a change.
        let changed = store
            .get_inbound_group_session(&room, &ids[0])
            .await
            .unwrap();
        store
            .save_inbound_group_sessions(vec![changed.unwrap()], None)
            .await
            .unwrap();
        let of = |id: &str| number(&store.kv.get(&key("inbound", &["!a:b", id])).unwrap());
        assert_eq!((of(&ids[0]), of(&ids[1]), of(&ids[39])), (0, 0, 1));
        // The numbers go on after a restart.
        let again = FlashCryptoStore::new(store.kv.clone());
        assert_eq!(again.next.load(Ordering::Relaxed), 2);
    }

    fn key_of(room: &RoomId, session: &InboundGroupSession) -> String {
        key("inbound", &[room.as_str(), session.session_id()])
    }

    cryptostore_integration_tests!();
    cryptostore_integration_tests_time!();
}
