//! Compile-time selection of host integration. Device protocols and voice sessions stay shared.
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

#[cfg(not(target_os = "macos"))]
mod portable;
#[cfg(not(target_os = "macos"))]
pub use portable::*;

#[cfg(not(windows))]
pub fn quote_hook_path(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}
