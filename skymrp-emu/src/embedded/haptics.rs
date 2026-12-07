//! Embedded vibration is deliberately unsupported.
pub fn start(_: i32) -> Result<(), &'static str> { Err("haptics disabled in embedded builds") }
pub fn stop() -> Result<(), &'static str> { Err("haptics disabled in embedded builds") }
