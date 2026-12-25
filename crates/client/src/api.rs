//! Requests to the homeserver. ruma builds and reads them; the [`Http`] trait only
//! moves the bytes, so the board and the PC can use different HTTP clients.

use std::borrow::Cow;
use std::sync::Arc;
use std::time::Duration;

use http::{Request, Response};
use ruma::api::auth_scheme::{
    AccessToken, AccessTokenOptional, AppserviceTokenOptional, AuthScheme, NoAccessToken,
    NoAuthentication, SendAccessToken,
};
use ruma::api::client::discovery::get_supported_versions;
use ruma::api::path_builder::{PathBuilder, SinglePath, VersionHistory};
use ruma::api::{IncomingResponseExt, OutgoingRequest, OutgoingRequestExt, SupportedVersions};
use serde::Deserialize;

/// For everything but the long poll of the sync.
pub const TIMEOUT: Duration = Duration::from_secs(30);

/// Start of the message when [`Http::send`] refuses the server's certificate.
pub const CERTIFICATE: &str = "certificate";

pub trait Http: Send + Sync {
    /// Send a request and wait for the whole answer. Error statuses are answers;
    /// `Err` means that there was none.
    fn send(
        &self,
        request: Request<Vec<u8>>,
        timeout: Duration,
    ) -> std::result::Result<Response<Vec<u8>>, String>;
}

#[derive(Debug)]
pub enum Error {
    /// No answer from the server. Trying again later can help.
    Offline(String),
    /// The server refused.
    Server(ServerError),
    /// The answer makes no sense, or the request could not be built.
    Protocol(String),
    /// The server only offers logins that need a browser.
    NoPasswordLogin,
    /// The account has no recovery key.
    NoRecovery,
    WrongRecoveryKey,
    /// Encryption or storage.
    Internal(String),
}

#[derive(Debug, Default)]
pub struct ServerError {
    pub status: u16,
    /// Such as `M_FORBIDDEN`; empty if the answer was not from a homeserver.
    pub code: String,
    pub message: String,
    pub retry_after: Option<Duration>,
    /// Some requests need the whole answer (user-interactive authentication).
    pub body: Vec<u8>,
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Offline(e) => write!(f, "no connection to the server: {e}"),
            Self::Server(e) => write!(f, "server error {} {}: {}", e.status, e.code, e.message),
            Self::Protocol(e) => write!(f, "unexpected answer: {e}"),
            Self::NoPasswordLogin => f.write_str("no login with a password"),
            Self::NoRecovery => f.write_str("the account has no recovery key"),
            Self::WrongRecoveryKey => f.write_str("wrong recovery key"),
            Self::Internal(e) => f.write_str(e),
        }
    }
}

impl std::error::Error for Error {}

impl Error {
    /// The access token is no longer valid: the user has to log in again.
    pub fn is_logged_out(&self) -> bool {
        matches!(self, Self::Server(e) if e.code == "M_UNKNOWN_TOKEN")
    }

    /// The same request can succeed later.
    pub fn is_temporary(&self) -> bool {
        match self {
            Self::Offline(_) => true,
            Self::Server(e) => e.status == 429 || e.status >= 500,
            _ => false,
        }
    }
}

impl From<ServerError> for Error {
    fn from(e: ServerError) -> Self {
        Self::Server(e)
    }
}

fn server_error(response: Response<Vec<u8>>) -> ServerError {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct Body {
        errcode: String,
        error: String,
        retry_after_ms: Option<u64>,
    }
    let status = response.status().as_u16();
    let body = response.into_body();
    let content: Body = serde_json::from_slice(&body).unwrap_or_default();
    ServerError {
        status,
        code: content.errcode,
        message: content.error,
        retry_after: content.retry_after_ms.map(Duration::from_millis),
        body,
    }
}

/// How a request gets its access token. ruma's schemes take different inputs.
pub trait Auth: AuthScheme {
    fn input(token: SendAccessToken<'_>) -> Self::Input<'_>;
}

macro_rules! token_auth {
    ($($scheme:ty),*) => {$(
        impl Auth for $scheme {
            fn input(token: SendAccessToken<'_>) -> Self::Input<'_> {
                token
            }
        }
    )*};
}
token_auth!(
    AccessToken,
    AccessTokenOptional,
    AppserviceTokenOptional,
    NoAccessToken
);

impl Auth for NoAuthentication {
    fn input(_: SendAccessToken<'_>) -> Self::Input<'_> {}
}

/// How a request picks its path, for some by the versions of the server.
pub trait Path: PathBuilder {
    fn input(versions: &SupportedVersions) -> Self::Input<'_>;
}

impl Path for VersionHistory {
    fn input(versions: &SupportedVersions) -> Self::Input<'_> {
        Cow::Borrowed(versions)
    }
}

impl Path for SinglePath {
    fn input(_: &SupportedVersions) -> Self::Input<'_> {}
}

/// A homeserver, with or without a login.
#[derive(Clone)]
pub struct Api {
    http: Arc<dyn Http>,
    base_url: String,
    versions: SupportedVersions,
    token: Option<String>,
}

impl Api {
    /// Contact the homeserver at this address.
    pub fn connect(http: Arc<dyn Http>, base_url: &str) -> Result<Self> {
        let mut api = Self {
            http,
            base_url: base_url.trim_end_matches('/').into(),
            versions: SupportedVersions {
                versions: Default::default(),
                features: Default::default(),
            },
            token: None,
        };
        let versions = api.call(get_supported_versions::Request::new())?;
        api.versions = versions.as_supported_versions();
        Ok(api)
    }

    /// Find the homeserver for what the user typed: a server name such as
    /// `example.org`, a whole user ID, or a web address.
    pub fn discover(http: Arc<dyn Http>, input: &str) -> Result<Self> {
        let input = input.trim();
        if input.contains("://") {
            return Self::connect(http, input);
        }
        let name = match input.strip_prefix('@') {
            Some(user) => user.split_once(':').map_or("", |(_, server)| server),
            None => input,
        };
        if name.is_empty() || name.contains(['/', ' ', '@']) {
            return Err(Error::Protocol(format!("{input:?} is not a server name")));
        }
        let base_url = well_known(&*http, name)?.unwrap_or_else(|| format!("https://{name}"));
        Self::connect(http, &base_url)
    }

    pub fn with_token(mut self, token: Option<String>) -> Self {
        self.token = token;
        self
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Whether the server names this among its `unstable_features`.
    pub fn supports(&self, feature: &str) -> bool {
        self.versions.features.iter().any(|f| f.as_str() == feature)
    }

    /// Ask a server that is not the homeserver, without our access token. With a
    /// body it is sent as JSON.
    pub fn call_other(
        &self,
        url: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<serde_json::Value> {
        // What another server or user names must not be less secure than the
        // homeserver, which may have an open connection only if the user typed that.
        if !url.starts_with("https://") && self.base_url.starts_with("https://") {
            return Err(Error::Protocol(format!("{url} is not secure")));
        }
        let request = match body {
            Some(_) => Request::post(url).header("content-type", "application/json"),
            None => Request::get(url),
        };
        let body = body.map_or(Vec::new(), |b| b.to_string().into_bytes());
        let request = request
            .body(body)
            .map_err(|e| Error::Protocol(e.to_string()))?;
        let response = self.http.send(request, TIMEOUT).map_err(Error::Offline)?;
        if response.status().as_u16() >= 400 {
            return Err(server_error(response).into());
        }
        serde_json::from_slice(response.body()).map_err(|e| Error::Protocol(e.to_string()))
    }

    pub fn call<R>(&self, request: R) -> Result<R::IncomingResponse>
    where
        R: OutgoingRequest,
        R::Authentication: Auth,
        R::PathBuilder: Path,
    {
        self.call_with_timeout(request, TIMEOUT)
    }

    pub fn call_with_timeout<R>(&self, request: R, timeout: Duration) -> Result<R::IncomingResponse>
    where
        R: OutgoingRequest,
        R::Authentication: Auth,
        R::PathBuilder: Path,
    {
        let (parts, body) = self.exchange(request, timeout)?.into_parts();
        R::IncomingResponse::try_from_http_response(Response::from_parts(parts, &body[..]))
            .map_err(|e| Error::Protocol(e.to_string()))
    }

    /// Only the content of the answer. For files: ruma would copy them.
    pub fn download<R>(&self, request: R) -> Result<Vec<u8>>
    where
        R: OutgoingRequest,
        R::Authentication: Auth,
        R::PathBuilder: Path,
    {
        Ok(self.exchange(request, TIMEOUT)?.into_body())
    }

    fn exchange<R>(&self, request: R, timeout: Duration) -> Result<Response<Vec<u8>>>
    where
        R: OutgoingRequest,
        R::Authentication: Auth,
        R::PathBuilder: Path,
    {
        let token = match &self.token {
            Some(token) => SendAccessToken::IfRequired(token),
            None => SendAccessToken::None,
        };
        let request = request
            .try_into_http_request::<Vec<u8>>(
                &self.base_url,
                <R::Authentication as Auth>::input(token),
                <R::PathBuilder as Path>::input(&self.versions),
            )
            .map_err(|e| Error::Protocol(e.to_string()))?;
        let response = self.http.send(request, timeout).map_err(Error::Offline)?;
        if response.status().as_u16() >= 400 {
            return Err(server_error(response).into());
        }
        Ok(response)
    }
}

/// The address of the homeserver from `/.well-known/matrix/client`, if the server
/// has that file.
fn well_known(http: &dyn Http, server: &str) -> Result<Option<String>> {
    #[derive(Deserialize)]
    struct WellKnown {
        #[serde(rename = "m.homeserver")]
        homeserver: Homeserver,
    }
    #[derive(Deserialize)]
    struct Homeserver {
        base_url: String,
    }
    let request = Request::get(format!("https://{server}/.well-known/matrix/client"))
        .body(Vec::new())
        .map_err(|e| Error::Protocol(e.to_string()))?;
    let response = http.send(request, TIMEOUT).map_err(Error::Offline)?;
    match response.status().as_u16() {
        404 => Ok(None),
        200 => {
            let content: WellKnown = serde_json::from_slice(response.body())
                .map_err(|e| Error::Protocol(format!("{server}: {e}")))?;
            let url = content.homeserver.base_url;
            // The password goes there. A file fetched over HTTPS must not send it
            // over an open connection.
            if !url.starts_with("https://") {
                return Err(Error::Protocol(format!("{server}: {url} is not secure")));
            }
            Ok(Some(url))
        }
        _ => Err(server_error(response).into()),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use ruma::api::client::account::whoami;

    use super::*;

    /// Answers by address and notes the requests.
    #[derive(Default)]
    struct Fake {
        answers: Vec<(&'static str, u16, &'static str)>,
        requests: Mutex<Vec<(String, Option<String>)>>,
    }

    impl Http for Fake {
        fn send(
            &self,
            request: Request<Vec<u8>>,
            _: Duration,
        ) -> std::result::Result<Response<Vec<u8>>, String> {
            let url = request.uri().to_string();
            let token = request.headers().get("authorization");
            let token = token.map(|t| t.to_str().unwrap().to_string());
            self.requests.lock().unwrap().push((url.clone(), token));
            let answer = self.answers.iter().find(|(address, ..)| *address == url);
            let (_, status, body) = answer.ok_or(format!("no route to {url}"))?;
            let response = Response::builder().status(*status);
            Ok(response.body(body.as_bytes().to_vec()).unwrap())
        }
    }

    const VERSIONS: &str = r#"{"versions": ["v1.1", "v1.11"]}"#;

    #[test]
    fn a_server_name_leads_to_its_homeserver() {
        let http = Arc::new(Fake {
            answers: vec![
                (
                    "https://example.org/.well-known/matrix/client",
                    200,
                    r#"{"m.homeserver": {"base_url": "https://matrix.example.org/"}}"#,
                ),
                (
                    "https://matrix.example.org/_matrix/client/versions",
                    200,
                    VERSIONS,
                ),
            ],
            ..Default::default()
        });
        for input in ["example.org", " @anna:example.org "] {
            let api = Api::discover(http.clone(), input).unwrap();
            assert_eq!(api.base_url(), "https://matrix.example.org");
        }
    }

    #[test]
    fn without_the_file_the_name_is_the_homeserver() {
        let http = Arc::new(Fake {
            answers: vec![
                ("https://example.org/.well-known/matrix/client", 404, ""),
                ("https://example.org/_matrix/client/versions", 200, VERSIONS),
            ],
            ..Default::default()
        });
        let api = Api::discover(http, "example.org").unwrap();
        assert_eq!(api.base_url(), "https://example.org");
    }

    #[test]
    fn a_server_cannot_redirect_the_password_to_plain_http() {
        let http = Arc::new(Fake {
            answers: vec![(
                "https://example.org/.well-known/matrix/client",
                200,
                r#"{"m.homeserver": {"base_url": "http://matrix.example.org"}}"#,
            )],
            ..Default::default()
        });
        assert!(matches!(
            Api::discover(http, "example.org"),
            Err(Error::Protocol(_))
        ));
    }

    #[test]
    fn nonsense_is_not_looked_up() {
        let http = Arc::new(Fake::default());
        for input in ["", "@anna", "two words", "a/b"] {
            assert!(Api::discover(http.clone(), input).is_err());
        }
        assert!(http.requests.lock().unwrap().is_empty());
    }

    #[test]
    fn the_token_is_sent_and_errors_are_understood() {
        let http = Arc::new(Fake {
            answers: vec![
                ("https://m.org/_matrix/client/versions", 200, VERSIONS),
                (
                    "https://m.org/_matrix/client/v3/account/whoami",
                    401,
                    r#"{"errcode": "M_UNKNOWN_TOKEN", "error": "Token is not active"}"#,
                ),
            ],
            ..Default::default()
        });
        let api = Api::connect(http.clone(), "https://m.org").unwrap();
        let error = api
            .with_token(Some("secret".into()))
            .call(whoami::v3::Request::new())
            .unwrap_err();
        assert!(error.is_logged_out() && !error.is_temporary());
        let requests = http.requests.lock().unwrap();
        // The question for the versions needs no login.
        assert_eq!(requests[0].1, None);
        assert_eq!(requests[1].1.as_deref(), Some("Bearer secret"));
    }

    #[test]
    fn overload_and_outages_are_temporary() {
        let http = Arc::new(Fake {
            answers: vec![(
                "https://m.org/_matrix/client/versions",
                429,
                r#"{"errcode": "M_LIMIT_EXCEEDED", "retry_after_ms": 1500}"#,
            )],
            ..Default::default()
        });
        let error = Api::connect(http.clone(), "https://m.org").err().unwrap();
        assert!(error.is_temporary());
        let Error::Server(error) = error else {
            panic!("{error}");
        };
        assert_eq!(error.retry_after, Some(Duration::from_millis(1500)));
        assert!(
            Api::connect(http, "https://other.org")
                .err()
                .unwrap()
                .is_temporary()
        );
    }
}
