//! Everything between the Matrix client and the screens. The firmware and the
//! simulator bring network, storage and tasks (see [`matrix::Host`]).

mod call_ui;
pub mod calls;
#[cfg(feature = "commands")]
pub mod commands;
pub mod matrix;
mod picture_ui;
pub mod pictures;
pub mod ui;
