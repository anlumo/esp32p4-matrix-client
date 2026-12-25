//! Calls with Element Call and Element X (MatrixRTC): who is in a call, ringing, and
//! the keys for sound and picture. LiveKit carries the media, which is not done here.
//!
//! Like in `p4m-client`, there is no network or hardware code. Everything waits in the
//! caller's task and says when it wants to be called again:
//!
//! - [`transport`] finds the LiveKit server and gets the token for it.
//!
//! This is Element Call's mode `compatibility`: memberships are state events. In its
//! mode `matrix_2_0` they are sticky events (MSC4354) with other content. Only
//! [`member`] and the [`presence::Server`] would have to learn that, and the type of
//! the event with the keys depends on it.

pub mod member;
pub mod transport;

/// Milliseconds since 1970.
pub fn now() -> u64 {
    ruma::MilliSecondsSinceUnixEpoch::now().get().into()
}
