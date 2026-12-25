//! Where the media goes: the address of the LiveKit server and the token for it
//! (`media-backend/livekit/auth` in Element Call, MSC4195).

use log::info;
use p4m_client::api::{Error, Result};
use p4m_client::client::Client;
use ruma::api::client::account::request_openid_token;
use ruma::api::client::rtc::livekit::get_token;
use ruma::api::client::rtc::{RtcTransport, transports};
use ruma::serde::Base64;
use ruma::serde::base64::UrlSafe;
use ruma::{OwnedServerName, RoomId, UserId};
use serde_json::{Value, json};

use crate::member::{Own, SLOT};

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

/// What connecting to LiveKit takes. The token is a secret, so there is no `Debug`.
pub struct Access {
    pub url: String,
    pub token: String,
    /// The name of the call on that server.
    pub room: String,
    /// Our name there. The others look for the media under it.
    pub identity: String,
    /// Another homeserver's LiveKit may only let us listen.
    pub may_send: bool,
}

/// Do we only listen to somebody there, or send as well?
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Send,
    Listen,
}

fn is_missing(e: &Error) -> bool {
    matches!(e, Error::Server(e)
        if e.status == 404 || matches!(&*e.code, "M_NOT_FOUND" | "M_UNRECOGNIZED"))
}

/// The LiveKit server of our homeserver. `None` if it has none: then there are no
/// calls.
pub fn discover(client: &Client) -> Result<Option<Transport>> {
    let api = client.api();
    let answer = if api.supports("org.matrix.msc4143.stable") {
        let answer = api.call(transports::v1::Request::new());
        answer.map(|a| a.transports)
    } else if api.supports("org.matrix.msc4143") {
        let answer = api.call(transports::msc4143::Request::new());
        answer.map(|a| a.rtc_transports)
    } else {
        Ok(Vec::new())
    };
    let answer = match answer {
        Err(e) if !is_missing(&e) => return Err(e),
        answer => answer.unwrap_or_default(),
    };
    if let Some(transport) = best(answer.iter().filter_map(from_ruma)) {
        return Ok(Some(transport));
    }

    // Before that there was an entry in a file of the server.
    let server = client.user().server_name();
    let file = api.call_other(&format!("https://{server}/.well-known/matrix/client"), None);
    let file = file.inspect_err(|e| info!("no file of {server}: {e}"));
    let foci = file.unwrap_or_default();
    let foci = foci.get("org.matrix.msc4143.rtc_foci");
    let foci = foci.and_then(Value::as_array).into_iter().flatten();
    Ok(best(foci.filter_map(Transport::read)))
}

fn from_ruma(transport: &RtcTransport) -> Option<Transport> {
    let mut value = Value::Object(transport.data().into_owned());
    value["type"] = transport.transport_type().into();
    Transport::read(&value)
}

fn best(all: impl Iterator<Item = Transport>) -> Option<Transport> {
    // The first one of equal ones.
    all.min_by_key(|t| !t.stable)
}

/// Get a token for a LiveKit server: our own, or that of `member`, who sends there.
pub fn access(
    client: &Client,
    room: &RoomId,
    own: &Own,
    transport: &Transport,
    member: &UserId,
    role: Role,
) -> Result<Access> {
    if let Some(url) = &transport.url {
        let name = transport.server_name.as_deref();
        let name = name.unwrap_or(member.server_name().as_str());
        let mut request =
            get_token::v1::Request::new(url.clone(), room.to_owned(), SLOT.into(), own.id());
        let name = OwnedServerName::try_from(name);
        request.server_name = Some(name.map_err(|e| Error::Protocol(e.to_string()))?);
        match client.api().call(request) {
            Ok(answer) => return read_token(url.clone(), answer.jwt),
            // Then the older way is left, if there is one.
            Err(e) if is_missing(&e) && transport.service.is_some() => {
                info!("the homeserver has no LiveKit tokens");
            }
            Err(e) => return Err(e),
        }
    }
    let Some(service) = &transport.service else {
        return Err(Error::Protocol("a transport without address".into()));
    };
    ask_service(client, room, own, service, role)
}

/// The older way: prove to an lk-jwt-service who we are, and get the token there.
fn ask_service(
    client: &Client,
    room: &RoomId,
    own: &Own,
    service: &str,
    role: Role,
) -> Result<Access> {
    let request = request_openid_token::v3::Request::new(client.user().to_owned());
    let proof = client.api().call(request)?;
    let proof = json!({
        "access_token": proof.access_token,
        "token_type": proof.token_type.as_str(),
        "matrix_server_name": proof.matrix_server_name,
        "expires_in": proof.expires_in.as_secs(),
    });
    let service = service.trim_end_matches('/');
    let answer = match role {
        // Gives the identity that all clients look for.
        Role::Send => client.api().call_other(
            &format!("{service}/sfu/get"),
            Some(&json!({
                "room": room, "openid_token": proof, "device_id": own.device,
            })),
        )?,
        Role::Listen => client.api().call_other(
            &format!("{service}/get_token"),
            Some(&json!({
                "room_id": room, "slot_id": SLOT, "openid_token": proof,
                "member": {
                    "id": own.id(),
                    "claimed_user_id": own.user,
                    "claimed_device_id": own.device,
                },
            })),
        )?,
    };
    let text = |field: &str| {
        let value = answer.get(field).and_then(Value::as_str);
        let value = value.map(String::from);
        value.ok_or_else(|| Error::Protocol(format!("no {field} for LiveKit")))
    };
    read_token(text("url")?, text("jwt")?)
}

/// The token says what it is for. Only LiveKit checks the signature.
fn read_token(url: String, token: String) -> Result<Access> {
    let payload = token.split('.').nth(1).unwrap_or("");
    let payload = Base64::<UrlSafe>::parse(payload).ok();
    let payload: Option<Value> = payload.and_then(|p| serde_json::from_slice(p.as_bytes()).ok());
    let payload = payload.ok_or_else(|| Error::Protocol("unreadable LiveKit token".into()))?;
    let text = |path: &str| {
        let value = payload.pointer(path).and_then(Value::as_str);
        value.unwrap_or("").to_string()
    };
    Ok(Access {
        room: text("/video/room"),
        identity: text("/sub"),
        // Left out, it is allowed.
        may_send: payload.pointer("/video/canPublish") != Some(&Value::Bool(false)),
        url,
        token,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use http::{Request, Response};
    use p4m_client::api::Http;
    use p4m_core::kv::{Kv, MemoryFlash};
    use ruma::{room_id, user_id};

    use super::*;
    use crate::member::tests::own;

    /// Answers by the end of the address and notes the requests.
    #[derive(Default)]
    struct Fake {
        answers: Mutex<Vec<(&'static str, u16, Value)>>,
        requests: Mutex<Vec<(String, bool, Value)>>,
    }

    impl Http for Fake {
        fn send(
            &self,
            request: Request<Vec<u8>>,
            _: Duration,
        ) -> std::result::Result<Response<Vec<u8>>, String> {
            let url = request.uri().to_string();
            let answers = self.answers.lock().unwrap();
            let answer = answers.iter().find(|(end, ..)| url.ends_with(end));
            let (status, body) = answer.map_or((404, json!({"errcode": "M_UNRECOGNIZED"})), |a| {
                (a.1, a.2.clone())
            });
            let sent = serde_json::from_slice(request.body()).unwrap_or_default();
            let with_token = request.headers().contains_key("authorization");
            self.requests.lock().unwrap().push((url, with_token, sent));
            let response = Response::builder().status(status);
            Ok(response.body(body.to_string().into_bytes()).unwrap())
        }
    }

    /// {"sub": "me", "video": {"room": "call", "canPublish": false}}
    const TOKEN: &str =
        "x.eyJzdWIiOiAibWUiLCAidmlkZW8iOiB7InJvb20iOiAiY2FsbCIsICJjYW5QdWJsaXNoIjogZmFsc2V9fQ.x";

    fn client(features: Value, answers: Vec<(&'static str, u16, Value)>) -> (Client, Arc<Fake>) {
        let fake = Arc::new(Fake::default());
        let login = json!({
            "user_id": "@display:b.org", "device_id": "DISPLAY", "access_token": "secret",
        });
        fake.answers.lock().unwrap().extend([
            (
                "/versions",
                200,
                json!({"versions": ["v1.11"], "unstable_features": features}),
            ),
            (
                "/login",
                200,
                json!({"flows": [{"type": "m.login.password"}]}),
            ),
        ]);
        // The answer to the login and to the question for its kinds has one address.
        let mut both = json!({"flows": [{"type": "m.login.password"}]});
        both.as_object_mut()
            .unwrap()
            .extend(login.as_object().unwrap().clone());
        fake.answers.lock().unwrap()[1].2 = both;
        fake.answers.lock().unwrap().extend(answers);
        let kv = Arc::new(Kv::open(Box::new(MemoryFlash::new(8 << 20))).unwrap());
        let client =
            Client::login(fake.clone(), kv, "https://m.b.org", "display", "x", "test").unwrap();
        fake.requests.lock().unwrap().clear();
        (client, fake)
    }

    fn get(client: &Client, role: Role, transport: &Transport) -> Result<Access> {
        let member = user_id!("@anna:c.org");
        access(
            client,
            room_id!("!r:b.org"),
            &own(),
            transport,
            member,
            role,
        )
    }

    #[test]
    fn the_homeserver_names_its_livekit() {
        let both = json!({"transports": [
            {"type": "other"},
            {"type": "livekit", "livekit_service_url": "https://old"},
            {"type": "m.livekit", "url": "wss://new", "livekit_service_url": "https://jwt"},
        ]});
        let answers = vec![("/client/v1/rtc/transports", 200, both)];
        let (client, _) = client(json!({"org.matrix.msc4143.stable": true}), answers);
        let found = discover(&client).unwrap().unwrap();
        assert_eq!(found.url.as_deref(), Some("wss://new"));
        assert_eq!(found.service.as_deref(), Some("https://jwt"));
    }

    #[test]
    fn an_older_homeserver_has_it_in_a_file() {
        let file = json!({"org.matrix.msc4143.rtc_foci": [
            {"type": "livekit", "livekit_service_url": "https://jwt"},
        ]});
        let answers = vec![("https://b.org/.well-known/matrix/client", 200, file)];
        let (client, _) = client(json!({}), answers);
        let found = discover(&client).unwrap().unwrap();
        assert_eq!(
            (found.url, found.service.as_deref()),
            (None, Some("https://jwt"))
        );
    }

    #[test]
    fn a_homeserver_can_have_none() {
        let (client, _) = client(json!({}), vec![]);
        assert_eq!(discover(&client).unwrap(), None);
    }

    #[test]
    fn the_homeserver_gives_the_token() {
        let answers = vec![("/rtc/livekit/get_token", 200, json!({"jwt": TOKEN}))];
        let (client, fake) = client(json!({}), answers);
        let access = get(&client, Role::Send, &own().transport).unwrap();
        assert_eq!((&*access.room, &*access.identity), ("call", "me"));
        assert_eq!(access.url, "wss://sfu.b.org");
        assert!(!access.may_send);
        let requests = fake.requests.lock().unwrap();
        assert_eq!(
            requests[0].2,
            json!({
                "url": "wss://sfu.b.org", "room_id": "!r:b.org", "slot_id": "m.call#ROOM",
                "member_id": "@display:b.org:DISPLAY", "server_name": "c.org",
            })
        );
    }

    #[test]
    fn without_that_the_service_gives_it() {
        let proof = json!({
            "access_token": "proof", "token_type": "Bearer",
            "matrix_server_name": "b.org", "expires_in": 3600,
        });
        let token = json!({"url": "wss://sfu.b.org", "jwt": TOKEN});
        let answers = vec![
            ("/openid/request_token", 200, proof),
            ("https://jwt.b.org/sfu/get", 200, token.clone()),
            ("https://jwt.b.org/get_token", 200, token),
        ];
        let (client, fake) = client(json!({}), answers);
        for (role, end) in [(Role::Send, "/sfu/get"), (Role::Listen, "/get_token")] {
            get(&client, role, &own().transport).unwrap();
            let requests = fake.requests.lock().unwrap();
            let (url, with_token, body) = requests.last().unwrap();
            assert!(url.ends_with(end));
            // Our access token is not for that service.
            assert!(!with_token);
            assert_eq!(body["openid_token"]["access_token"], "proof");
        }
    }

    #[test]
    fn a_refusal_does_not_lead_to_the_service() {
        let answers = vec![(
            "/rtc/livekit/get_token",
            403,
            json!({"errcode": "M_FORBIDDEN"}),
        )];
        let (client, fake) = client(json!({}), answers);
        assert!(get(&client, Role::Send, &own().transport).is_err());
        assert_eq!(fake.requests.lock().unwrap().len(), 1);
    }

    #[test]
    fn the_proof_is_not_sent_over_an_open_connection() {
        let proof = json!({
            "access_token": "proof", "token_type": "Bearer",
            "matrix_server_name": "b.org", "expires_in": 3600,
        });
        let (client, fake) = client(json!({}), vec![("/openid/request_token", 200, proof)]);
        let transport = Transport {
            url: None,
            service: Some("http://jwt.evil.org".into()),
            ..own().transport
        };
        assert!(get(&client, Role::Listen, &transport).is_err());
        let requests = fake.requests.lock().unwrap();
        assert!(!requests.iter().any(|(url, ..)| url.contains("evil")));
    }
}
