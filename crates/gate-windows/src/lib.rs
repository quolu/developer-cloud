//! Windows P1 adapter (Cloud Filter API); see `win`. `waiters` is portable so its ordering rules are tested on every OS.
pub mod scan;
pub mod waiters;
#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::*;
