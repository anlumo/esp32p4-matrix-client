//! HTTP and HTTPS for the Matrix client, on ESP-IDF's client.
//!
//! Connections stay open for the next request: a new one costs a TLS handshake.

use core::ffi::{CStr, c_void};
use std::cell::Cell;
use std::ffi::CString;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use esp_idf_svc::sys::*;
use http::{Method, Request, Response, Uri};
use log::{debug, info};
use p4m_client::api::{CERTIFICATE, Http, TIMEOUT};

use crate::clock;
use crate::nap::Awake;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_IDLE: usize = 3;
const MAX_REDIRECTS: usize = 5;
/// More than this does not fit into the memory next to everything else.
const MAX_BODY: usize = 8 * 1024 * 1024;
/// Request line and headers; the filter of the sync is part of its address.
const SEND_BUFFER: i32 = 4096;
const RECEIVE_BUFFER: usize = 4096;

#[derive(Default)]
pub struct EspHttp {
    idle: Mutex<Vec<Connection>>,
}

struct Connection {
    client: esp_http_client_handle_t,
    origin: String,
}
// SAFETY: the client belongs to no task; whoever has the connection uses it alone.
unsafe impl Send for Connection {}

impl Drop for Connection {
    fn drop(&mut self) {
        unsafe { esp_http_client_cleanup(self.client) };
    }
}

impl Http for EspHttp {
    fn send(
        &self,
        request: Request<Vec<u8>>,
        timeout: Duration,
    ) -> Result<Response<Vec<u8>>, String> {
        // Only the sync takes longer: it waits until something happens.
        let _awake = (timeout <= TIMEOUT).then(Awake::new);
        let mut request = request;
        for _ in 0..=MAX_REDIRECTS {
            let (response, target) = self.send_once(&request, timeout)?;
            let Some(target) = target else {
                return Ok(response);
            };
            let target: Uri = target.parse().map_err(|_| "bad redirection")?;
            if request.uri().scheme_str() == Some("https") && target.scheme_str() != Some("https") {
                return Err("redirection to an open connection".into());
            }
            if origin(&target)? != origin(request.uri())? {
                // The access token is not for others.
                request.headers_mut().remove(http::header::AUTHORIZATION);
            }
            *request.uri_mut() = target;
        }
        Err("too many redirections".into())
    }
}

/// Scheme, host and port.
fn origin(uri: &Uri) -> Result<String, String> {
    match (uri.scheme_str(), uri.authority()) {
        (Some(scheme @ ("http" | "https")), Some(authority)) => {
            Ok(format!("{scheme}://{authority}"))
        }
        _ => Err(format!("{uri} is not a web address")),
    }
}

impl EspHttp {
    /// The answer, and where a redirection leads to.
    fn send_once(
        &self,
        request: &Request<Vec<u8>>,
        timeout: Duration,
    ) -> Result<(Response<Vec<u8>>, Option<String>), String> {
        let origin = origin(request.uri())?;
        let start = Instant::now();
        let reused = {
            let mut idle = self.idle.lock().unwrap();
            let at = idle.iter().rposition(|c| c.origin == origin);
            at.map(|i| idle.remove(i))
        };
        if let Some(mut connection) = reused {
            match connection.exchange(request, timeout) {
                Ok(answer) => {
                    self.keep(connection);
                    return Ok(answer);
                }
                // The server closes idle connections, which only shows now. But a
                // request that took long failed for another reason.
                Err(e) if start.elapsed() > Duration::from_secs(5) => return Err(e),
                Err(e) => debug!("{origin}: {e}, connecting again"),
            }
        }
        if origin.starts_with("https") {
            // Certificates have dates.
            clock::wait();
        }
        let mut connection = Connection::new(origin)?;
        let start = Instant::now();
        let answer = connection.exchange(request, timeout)?;
        debug!(
            "{}: new connection, answer after {:?}",
            connection.origin,
            start.elapsed()
        );
        self.keep(connection);
        Ok(answer)
    }

    fn keep(&self, connection: Connection) {
        let mut idle = self.idle.lock().unwrap();
        idle.push(connection);
        if idle.len() > MAX_IDLE {
            idle.remove(0);
        }
    }
}

fn fail(what: &str, rc: i32) -> String {
    let name = unsafe { CStr::from_ptr(esp_err_to_name(rc)) };
    format!("{what}: {}", name.to_string_lossy())
}

fn c_string(text: impl Into<Vec<u8>>) -> Result<CString, String> {
    CString::new(text).map_err(|_| "zero byte in the request".into())
}

thread_local! {
    /// What was wrong with the certificates of the last handshake.
    static REFUSED: Cell<u32> = const { Cell::new(0) };
}

/// Check certificates against the root certificates of ESP-IDF.
pub unsafe extern "C" fn attach_roots(config: *mut c_void) -> esp_err_t {
    let rc = unsafe { esp_crt_bundle_attach(config) };
    if rc == ESP_OK {
        unsafe {
            mbedtls_ssl_conf_verify(config.cast(), Some(judge), core::ptr::null_mut());
        }
    }
    rc
}

/// Called for every certificate of the chain with the faults mbedTLS found. The
/// handshake fails if any are left.
unsafe extern "C" fn judge(
    _: *mut c_void,
    certificate: *mut mbedtls_x509_crt,
    _depth: i32,
    faults: *mut u32,
) -> i32 {
    unsafe {
        // The roots of ESP-IDF consist of a name and a key. mbedTLS takes the
        // missing dates for expired ones. A certificate from the network always
        // has its raw data.
        if (*certificate).raw.p.is_null() {
            *faults &= !MBEDTLS_X509_BADCERT_EXPIRED;
        }
        REFUSED.set(REFUSED.get() | *faults);
    }
    0
}

/// Before a new handshake of this task.
pub fn forget_faults() {
    REFUSED.set(0);
}

/// Why the last handshake was broken off, if the certificate was the reason.
pub fn certificate_fault() -> Option<String> {
    let faults = REFUSED.get();
    let known = [
        (MBEDTLS_X509_BADCERT_EXPIRED, "expired"),
        (MBEDTLS_X509_BADCERT_FUTURE, "not valid yet"),
        (MBEDTLS_X509_BADCERT_CN_MISMATCH, "for another server"),
        (MBEDTLS_X509_BADCERT_NOT_TRUSTED, "from an unknown issuer"),
    ];
    let named = known.iter().filter(|(bit, _)| faults & bit != 0);
    let named: Vec<&str> = named.map(|(_, name)| *name).collect();
    (faults != 0).then(|| format!("{CERTIFICATE}: {} ({faults:#x})", named.join(", ")))
}

impl Connection {
    fn new(origin: String) -> Result<Self, String> {
        let url = c_string(&*origin)?;
        let config = esp_http_client_config_t {
            url: url.as_ptr(),
            crt_bundle_attach: Some(attach_roots),
            timeout_ms: CONNECT_TIMEOUT.as_millis() as i32,
            disable_auto_redirect: true,
            buffer_size: RECEIVE_BUFFER as i32,
            buffer_size_tx: SEND_BUFFER,
            // Notices within 20 s that the network is gone, instead of waiting for
            // the end of a long poll.
            keep_alive_enable: true,
            keep_alive_idle: 5,
            keep_alive_interval: 5,
            keep_alive_count: 3,
            ..Default::default()
        };
        let client = unsafe { esp_http_client_init(&config) };
        if client.is_null() {
            return Err("no HTTP client".into());
        }
        info!("connecting to {origin}");
        Ok(Self { client, origin })
    }

    fn exchange(
        &mut self,
        request: &Request<Vec<u8>>,
        timeout: Duration,
    ) -> Result<(Response<Vec<u8>>, Option<String>), String> {
        let check = |rc, what| {
            if rc == ESP_OK {
                Ok(())
            } else {
                Err(fail(what, rc))
            }
        };
        let method = match *request.method() {
            Method::GET => esp_http_client_method_t_HTTP_METHOD_GET,
            Method::POST => esp_http_client_method_t_HTTP_METHOD_POST,
            Method::PUT => esp_http_client_method_t_HTTP_METHOD_PUT,
            Method::DELETE => esp_http_client_method_t_HTTP_METHOD_DELETE,
            _ => return Err("unknown HTTP method".into()),
        };
        let url = c_string(request.uri().to_string())?;
        let body = request.body();
        unsafe {
            check(
                esp_http_client_set_url(self.client, url.as_ptr()),
                "address",
            )?;
            check(esp_http_client_set_method(self.client, method), "method")?;
            esp_http_client_delete_all_headers(self.client);
            // That also deleted the ones ESP-IDF sets by itself.
            let host = request.uri().authority().map_or("", |a| a.as_str());
            for (name, value) in [("Host", host), ("User-Agent", "esp32p4-matrix")] {
                self.set_header(name, value.as_bytes())?;
            }
            for (name, value) in request.headers() {
                self.set_header(name.as_str(), value.as_bytes())?;
            }
            esp_http_client_set_timeout_ms(self.client, CONNECT_TIMEOUT.as_millis() as i32);
            forget_faults();
            let rc = esp_http_client_open(self.client, body.len() as i32);
            if rc != ESP_OK
                && let Some(fault) = certificate_fault()
            {
                return Err(fault);
            }
            check(rc, "connection")?;
            if !body.is_empty() {
                let data = body.as_ptr().cast();
                let sent = esp_http_client_write(self.client, data, body.len() as i32);
                if sent != body.len() as i32 {
                    return Err("the connection broke while sending".into());
                }
            }
            esp_http_client_set_timeout_ms(self.client, timeout.as_millis() as i32);
            let length = esp_http_client_fetch_headers(self.client);
            if length < 0 {
                return Err(fail("no answer", -length as i32));
            }
            let status = esp_http_client_get_status_code(self.client) as u16;
            let content = self.read_body(length as usize)?;
            let target = if request.method() == Method::GET && (301..=308).contains(&status) {
                self.redirection()
            } else {
                None
            };
            let response = Response::builder().status(status).body(content);
            Ok((response.map_err(|e| e.to_string())?, target))
        }
    }

    fn set_header(&self, name: &str, value: &[u8]) -> Result<(), String> {
        let (name, value) = (c_string(name)?, c_string(value)?);
        match unsafe { esp_http_client_set_header(self.client, name.as_ptr(), value.as_ptr()) } {
            ESP_OK => Ok(()),
            rc => Err(fail("header", rc)),
        }
    }

    fn read_body(&self, length: usize) -> Result<Vec<u8>, String> {
        if length > MAX_BODY {
            return Err(format!("the answer has {length} bytes, too many"));
        }
        // Without enough memory only this request fails, not the whole program. The buffer
        // must not grow beyond a known length: it doubles, and a photo has megabytes.
        let no_memory = |_| "no memory for the answer".to_string();
        let mut body: Vec<u8> = Vec::new();
        body.try_reserve_exact(length).map_err(no_memory)?;
        let mut part = vec![0_u8; RECEIVE_BUFFER];
        loop {
            let to = part.as_mut_ptr().cast();
            let n = unsafe { esp_http_client_read(self.client, to, RECEIVE_BUFFER as i32) };
            match n {
                0 => break,
                n if n < 0 => return Err(fail("the answer broke off", -n)),
                n if body.len() + n as usize > MAX_BODY => {
                    return Err("the answer is too large".into());
                }
                n => {
                    body.try_reserve(n as usize).map_err(no_memory)?;
                    body.extend_from_slice(&part[..n as usize]);
                }
            }
        }
        if !unsafe { esp_http_client_is_complete_data_received(self.client) } {
            return Err("the answer broke off".into());
        }
        Ok(body)
    }

    fn redirection(&self) -> Option<String> {
        let mut url = [0_u8; 1024];
        unsafe {
            if esp_http_client_set_redirection(self.client) != ESP_OK
                || esp_http_client_get_url(self.client, url.as_mut_ptr().cast(), url.len() as i32)
                    != ESP_OK
            {
                return None;
            }
        }
        let url = CStr::from_bytes_until_nul(&url).ok()?;
        Some(url.to_str().ok()?.into())
    }
}
