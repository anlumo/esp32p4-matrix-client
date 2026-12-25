//! Sound and picture of a call: a client for LiveKit servers. Who is in the call and
//! with which keys is the business of `p4m-rtc`.
//!
//! There is no network and no clock in here. The caller owns the websocket and the UDP
//! sockets, hands in what arrives together with the time, and sends what comes out.
//!
//! - [`signal::Signal`] is the conversation over the websocket.

pub mod proto;
pub mod signal;
