//! Calls with Element Call and Element X (MatrixRTC): who is in a call, ringing, and
//! the keys for sound and picture. LiveKit carries the media, which is not done here.
//!
//! Like in `p4m-client`, there is no network or hardware code. Everything waits in the
//! caller's task and says when it wants to be called again:
//!
//! - [`presence::Presence`] puts this device into the call and keeps it there.
//! - [`keys::MediaKeys`] exchanges the media keys. It can wait long for other servers,
//!   so give it another task than the presence, which must not be late.
//! - [`ring`] is for calling somebody, being called and declining.
//! - [`transport`] finds the LiveKit server and gets the token for it.
//!
//! This is Element Call's mode `compatibility`: memberships are state events. In its
//! mode `matrix_2_0` they are sticky events (MSC4354) with other content. Only
//! [`member`] and the [`presence::Server`] would have to learn that, and the type of
//! the event with the keys depends on it.

pub mod keys;
pub mod member;
pub mod presence;
pub mod ring;
pub mod transport;

use std::time::Duration;

use p4m_client::api::Error;

/// Until a request is tried again when the network failed.
const RETRY: Duration = Duration::from_secs(1);

/// How long to wait before the same request again; `None` if that is no use.
fn retry_after(e: &Error) -> Option<Duration> {
    match e {
        Error::Server(s) if s.retry_after.is_some() => s.retry_after,
        _ => e.is_temporary().then_some(RETRY),
    }
}

/// Milliseconds since 1970.
pub fn now() -> u64 {
    ruma::MilliSecondsSinceUnixEpoch::now().get().into()
}
