//! Sound and picture of a call: a client for LiveKit servers. Who is in the call and
//! with which keys is the business of `p4m-rtc`.
//!
//! There is no network and no clock in here. The caller owns the websocket and the UDP
//! sockets, hands in what arrives together with the time, and sends what comes out.
//!
//! - [`session::Session`] is all of it: give it an address and a token.
//! - [`crypt`] encrypts what is sent between the callers.
//! - [`signal::Signal`] is the conversation over the websocket. The session has one.
//! - [`run::Call`] runs a session in tasks, with connections from a [`run::Net`]. `pc`
//!   has the one for the PC.

pub mod aes;
#[cfg(feature = "bench")]
pub mod bench;
mod cert;
pub mod crypt;
mod h264;
#[cfg(feature = "pc")]
pub mod pc;
mod peer;
pub mod proto;
pub mod run;
pub mod session;
pub mod signal;
