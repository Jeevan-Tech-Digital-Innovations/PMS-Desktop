//! Activity tracking while a timer runs: system idle, screenshots, app usage, sleep/lock.

pub mod apps;
pub mod idle;
pub mod input;
#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "linux")]
pub mod logind;
pub mod power;
pub mod screenshot;
