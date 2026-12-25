//! What calls need from the client: state events, delayed ones and encrypted
//! messages to single devices, and what others send of that. The meaning of it is in
//! the crate `p4m-rtc`.

use std::collections::VecDeque;
use std::ops::Deref;
use std::sync::Mutex;
use std::time::Duration;

use log::warn;
use matrix_sdk_common::deserialized_responses::ProcessedToDeviceEvent;
use matrix_sdk_crypto::CollectStrategy;
use ruma::api::client::delayed_events::update_delayed_event::{UpdateAction, msc4140_v2};
use ruma::api::client::delayed_events::{DelayParameters, delayed_state_event};
use ruma::api::client::state::{get_state_event_for_key, send_state_event};
use ruma::api::client::to_device::send_event_to_device;
use ruma::events::AnyStateEventContent;
use ruma::serde::Raw;
use ruma::{DeviceId, OwnedDeviceId, OwnedRoomId, OwnedUserId, RoomId, UserId};
use serde_json::Value;
use serde_json::value::to_raw_value;

use crate::api::Result;
use crate::client::{Client, internal};
use crate::room::Event;

/// Somebody is called.
pub const NOTIFICATION: &str = "org.matrix.msc4075.rtc.notification";
/// Somebody does not want to be called.
pub const DECLINE: &str = "org.matrix.msc4310.rtc.decline";
/// The media key of a device, sent to a device.
pub const MEDIA_KEY: &str = "io.element.call.encryption_keys";

/// Kept until somebody asks for them. A client that knows no calls never does.
const MAX_SIGNALS: usize = 100;

#[derive(Debug, Clone)]
pub enum Signal {
    /// An event of a room: [`NOTIFICATION`] or [`DECLINE`].
    Room(OwnedRoomId, Event),
    /// [`MEDIA_KEY`], with the device that has encrypted it.
    Device(Option<OwnedDeviceId>, Event),
}

#[derive(Default)]
pub(crate) struct Signals(Mutex<VecDeque<Signal>>);

impl Signals {
    fn push(&self, signal: Signal) {
        let mut signals = self.0.lock().unwrap();
        if signals.len() == MAX_SIGNALS {
            signals.pop_front();
        }
        signals.push_back(signal);
    }

    pub(crate) fn keep(&self, room: &RoomId, event: &Event) {
        if matches!(&*event.kind, NOTIFICATION | DECLINE) && event.state_key.is_none() {
            self.push(Signal::Room(room.to_owned(), event.clone()));
        }
    }

    /// Only encrypted ones: everybody else could be the server.
    pub(crate) fn keep_to_device(&self, events: Vec<ProcessedToDeviceEvent>) {
        for event in events {
            let ProcessedToDeviceEvent::Decrypted {
                raw,
                encryption_info,
            } = event
            else {
                continue;
            };
            if raw.get_field::<String>("type").ok().flatten().as_deref() != Some(MEDIA_KEY) {
                continue;
            }
            match serde_json::from_str::<Event>(raw.json().get()) {
                Ok(mut event) => {
                    event.sender = encryption_info.sender.to_string();
                    self.push(Signal::Device(encryption_info.sender_device, event));
                }
                // Without the content, it is a secret.
                Err(_) => warn!("unreadable media key"),
            }
        }
    }
}

fn raw_state(content: &Value) -> Result<Raw<AnyStateEventContent>> {
    Ok(Raw::from_json(to_raw_value(content).map_err(internal)?))
}

impl Client {
    /// What came in for calls since the last time.
    pub fn take_signals(&self) -> Vec<Signal> {
        std::mem::take(&mut *self.signals.0.lock().unwrap()).into()
    }

    pub fn send_state(
        &self,
        room: &RoomId,
        kind: &str,
        key: &str,
        content: &Value,
    ) -> Result<String> {
        let request = send_state_event::v3::Request::new_raw(
            room.to_owned(),
            kind.into(),
            key.into(),
            raw_state(content)?,
        );
        Ok(self.api.call(request)?.event_id.to_string())
    }

    /// The content of a state event the sync leaves out.
    pub fn state(&self, room: &RoomId, kind: &str, key: &str) -> Result<Value> {
        let request =
            get_state_event_for_key::v3::Request::new(room.to_owned(), kind.into(), key.into());
        let response = self.api.call(request)?;
        serde_json::from_str(response.event_or_content.get()).map_err(internal)
    }

    /// Let the server send a state event after `delay` (MSC4140), unless it is told
    /// otherwise. Returns the ID for [`Self::update_delayed`]. Ask
    /// [`Self::has_delayed_events`] first.
    pub fn send_delayed_state(
        &self,
        room: &RoomId,
        kind: &str,
        key: &str,
        content: &Value,
        delay: Duration,
    ) -> Result<String> {
        let request = delayed_state_event::msc4140::Request::new_raw(
            room.to_owned(),
            key.into(),
            kind.into(),
            DelayParameters::Timeout { timeout: delay },
            raw_state(content)?,
        );
        Ok(self.api.call(request)?.delay_id)
    }

    pub fn has_delayed_events(&self) -> bool {
        self.api.supports("org.matrix.msc4140")
    }

    /// Start the delay again, or send or cancel the event now.
    pub fn update_delayed(&self, id: &str, action: UpdateAction, timeout: Duration) -> Result<()> {
        let request = msc4140_v2::Request::new(id.into(), action);
        self.api.call_with_timeout(request, timeout)?;
        Ok(())
    }

    /// Send something encrypted to single devices. Returns those it could not be
    /// encrypted for, because their keys are missing.
    pub fn send_to_devices(
        &self,
        devices: &[(OwnedUserId, OwnedDeviceId)],
        kind: &str,
        content: &Value,
    ) -> Result<Vec<(OwnedUserId, OwnedDeviceId)>> {
        let _sending = self.sending.lock().unwrap();
        let mut users: Vec<OwnedUserId> = devices.iter().map(|(user, _)| user.clone()).collect();
        users.dedup();
        self.open_sessions(&users)?;

        let mut known = Vec::new();
        let mut missing = Vec::new();
        for (user, device) in devices {
            match self.device_data(user, device)? {
                Some(data) => known.push(data),
                None => missing.push((user.clone(), device.clone())),
            }
        }
        // The same devices that get our messages.
        let strategy = CollectStrategy::default();
        let encrypting = self
            .machine
            .encrypt_content_for_devices(known, kind, content, strategy);
        let (requests, withheld) = self.block(encrypting)?;
        for request in requests {
            self.api.call(send_event_to_device::v3::Request::new_raw(
                request.event_type,
                request.txn_id,
                request.messages,
            ))?;
        }
        let withheld = withheld.into_iter().map(|(device, _)| device);
        missing.extend(withheld.map(|d| (d.user_id().to_owned(), d.device_id().to_owned())));
        Ok(missing)
    }

    fn device_data(
        &self,
        user: &UserId,
        device: &DeviceId,
    ) -> Result<Option<matrix_sdk_crypto::DeviceData>> {
        let device = self.block(self.machine.get_device(user, device, None))?;
        Ok(device.map(|d| d.deref().clone()))
    }
}
