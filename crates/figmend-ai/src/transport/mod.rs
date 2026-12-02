use std::path::Path;

use crate::error::BridgeError;

pub mod mock;

#[cfg(target_os = "windows")]
pub mod windows_com;

#[cfg(target_os = "macos")]
pub mod macos_osascript;

/// OS-neutral transport trait for invoking Illustrator's single-threaded ExtendScript engine.
pub trait IllustratorTransport: Send + Sync {
    /// Short identifier of the active transport (e.g. `"windows-sta-com"`, `"macos-appleevents"`, `"mock"`).
    fn transport_name(&self) -> &'static str;

    /// Executes `jsx_path` inside Adobe Illustrator, passing `request_path` and `response_path`
    /// as UTF-8 exchange file arguments, and returns ExtendScript's short status string.
    fn execute_jsx_file(
        &self,
        jsx_path: &Path,
        request_path: &Path,
        response_path: &Path,
    ) -> Result<String, BridgeError>;

    /// Non-launching installation check used by `probe_illustrator()` when Illustrator is closed.
    fn is_registered_on_system(&self) -> bool {
        false
    }
}

/// Default native OS transport for the current compilation target.
#[cfg(target_os = "windows")]
pub type DefaultPlatformTransport = windows_com::WindowsComTransport;

/// Default native OS transport for the current compilation target.
#[cfg(target_os = "macos")]
pub type DefaultPlatformTransport = macos_osascript::MacOsAppleEventsTransport;

/// Fallback stub transport on headless non-Adobe OSes (e.g. Linux CI).
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub type DefaultPlatformTransport = UnsupportedPlatformTransport;

/// Clean `IllustratorUnavailable` stub for platforms where Adobe Illustrator does not exist (Linux).
#[derive(Debug, Default, Clone, Copy)]
pub struct UnsupportedPlatformTransport;

impl IllustratorTransport for UnsupportedPlatformTransport {
    fn transport_name(&self) -> &'static str {
        "unsupported"
    }

    fn execute_jsx_file(
        &self,
        _jsx_path: &Path,
        _request_path: &Path,
        _response_path: &Path,
    ) -> Result<String, BridgeError> {
        Err(BridgeError::IllustratorUnavailable {
            platform: std::env::consts::OS,
            detail:
                "Adobe Illustrator is only supported on Windows (STA COM) and macOS (AppleEvents)"
                    .to_owned(),
        })
    }
}
