//! The keyboard's native leaves: per-device key state, Raw Input records and the Esc hotkey. The
//! shell's keyboard callback owns the state and calls in; nothing here registers Raw Input.

pub mod escape;
pub mod physical;
pub mod raw;
