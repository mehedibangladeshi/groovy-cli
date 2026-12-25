//! OS-specific code. Each platform module provides the same names.
#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

// Pure path rules, also compiled for tests so every host checks them.
#[cfg(any(windows, test))]
mod windows_path;
