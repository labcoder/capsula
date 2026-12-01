//! The keyboard behind Raw Input: per-device key state, Raw Input records, the Esc hotkey, and the
//! dispatcher that registers Raw Input for the proxy window and owns the state.

pub mod dispatch;
pub mod escape;
pub mod physical;
pub mod raw;
