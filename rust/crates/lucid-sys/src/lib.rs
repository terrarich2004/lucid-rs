//! Read-only system telemetry sampler (`sys-poll`) with zero heavy runtime dependencies.

pub mod syspoll;

pub use syspoll::run_sys_poll;
