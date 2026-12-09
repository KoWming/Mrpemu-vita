//! Platform-independent contracts for the unified Vita host.
//! No JS, SDL or GPU objects cross the simulation boundary.
pub mod audio_player;
pub mod catalog;
pub mod diagnostics;
#[cfg(feature = "skymrp")]
pub mod session;
pub mod settings;
pub mod control;
pub mod frame;
pub mod ime;
pub mod input;
pub mod interaction;
pub mod menu_input;
pub mod mopo;
pub mod mopo_crypto;
pub mod performance;
pub mod screen_filter;
pub mod store;
pub mod viewport;
pub mod wing_feedback;
#[cfg(feature = "skymrp")]
pub mod worker;
