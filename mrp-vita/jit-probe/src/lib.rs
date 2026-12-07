//! Host-testable generated cases and interpreter oracle; no native execution API.
pub mod cases;

#[cfg(test)]
#[path = "vm.rs"]
mod vm;
