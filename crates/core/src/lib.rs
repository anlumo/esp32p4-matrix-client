//! Logic of the Matrix client that needs no hardware, so `cargo test` covers it
//! on the PC.

pub mod battery;
pub mod channel;
pub mod clock;
pub mod exposure;
pub mod kv;
pub mod lock;
pub mod picture;
pub mod portal;
pub mod qr;
pub mod quiet;
pub mod sas;
pub mod sleep;
pub mod volume;
pub mod wifi;
pub mod wifi_code;
