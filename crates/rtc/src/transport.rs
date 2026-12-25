//! Where the media goes: the address of the LiveKit server.

use serde_json::{Value, json};

/// A LiveKit server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transport {
    /// Its own address. The homeserver has the tokens for it.
    pub url: Option<String>,
    /// The address of an lk-jwt-service, which older clients ask for the token.
    pub service: Option<String>,
    /// The homeserver it belongs to, if not to that of the member.
    pub server_name: Option<String>,
    /// Has the type `m.livekit`, not the older `livekit`.
    pub stable: bool,
}

impl Transport {
    /// `None` for something other than LiveKit.
    pub fn read(value: &Value) -> Option<Self> {
        let text = |field: &str| value.get(field).and_then(Value::as_str).map(String::from);
        let stable = match &*text("type")? {
            "m.livekit" => true,
            "livekit" => false,
            _ => return None,
        };
        let transport = Self {
            url: text("url"),
            service: text("livekit_service_url"),
            server_name: text("server_name"),
            stable,
        };
        (transport.url.is_some() || transport.service.is_some()).then_some(transport)
    }

    /// For our membership. Clients that only know `livekit` cannot read events with
    /// another type, and some need the alias.
    pub(crate) fn content(&self, room: &str) -> Value {
        let mut content = json!({"type": "livekit"});
        if let Some(service) = &self.service {
            content["livekit_service_url"] = service.as_str().into();
            content["livekit_alias"] = room.into();
        }
        if let Some(url) = &self.url {
            content["url"] = url.as_str().into();
            if let Some(name) = &self.server_name {
                content["server_name"] = name.as_str().into();
            }
        }
        content
    }
}
