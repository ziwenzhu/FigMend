use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::error::BridgeError;
use crate::transport::IllustratorTransport;

/// Options for the macOS AppleEvents / `osascript` Illustrator transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MacTransportOptions {
    /// Whether to allow AppleEvents to launch Illustrator if it is installed but not open.
    pub launch_if_closed: bool,
    /// Maximum wall-clock duration before killing a hung `osascript` call.
    pub timeout: Duration,
}

impl Default for MacTransportOptions {
    fn default() -> Self {
        Self {
            launch_if_closed: true,
            timeout: Duration::from_secs(60),
        }
    }
}

/// macOS AppleEvents / `osascript` transport targeting `com.adobe.illustrator`.
#[derive(Debug, Clone, Copy, Default)]
pub struct MacOsAppleEventsTransport {
    options: MacTransportOptions,
}

impl MacOsAppleEventsTransport {
    #[must_use]
    pub const fn new(options: MacTransportOptions) -> Self {
        Self { options }
    }
}

/// RAII guard ensuring `osascript` child process is killed on timeout or early drop.
struct ChildKillGuard(Option<Child>);

impl Drop for ChildKillGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn find_installed_illustrator_bundle() -> bool {
    let Ok(entries) = std::fs::read_dir("/Applications") else {
        return false;
    };
    entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .any(|name| name.starts_with("Adobe Illustrator"))
}

impl IllustratorTransport for MacOsAppleEventsTransport {
    fn transport_name(&self) -> &'static str {
        "macos-appleevents"
    }

    fn is_registered_on_system(&self) -> bool {
        find_installed_illustrator_bundle()
    }

    fn execute_jsx_file(
        &self,
        jsx_path: &Path,
        request_path: &Path,
        response_path: &Path,
    ) -> Result<String, BridgeError> {
        if !self.options.launch_if_closed && !self.is_registered_on_system() {
            return Err(BridgeError::IllustratorUnavailable {
                platform: "macos",
                detail: "No Adobe Illustrator bundle found under /Applications".to_owned(),
            });
        }

        let apple_script = if self.options.launch_if_closed {
            r#"on run argv
    set jsxFile to POSIX file (item 1 of argv)
    set reqPath to item 2 of argv
    set respPath to item 3 of argv
    tell application id "com.adobe.illustrator"
        return do javascript file jsxFile with arguments {reqPath, respPath}
    end tell
end run"#
        } else {
            r#"on run argv
    if application id "com.adobe.illustrator" is not running then
        error "NOT_RUNNING" number -128
    end if
    set jsxFile to POSIX file (item 1 of argv)
    set reqPath to item 2 of argv
    set respPath to item 3 of argv
    tell application id "com.adobe.illustrator"
        return do javascript file jsxFile with arguments {reqPath, respPath}
    end tell
end run"#
        };

        let child = Command::new("/usr/bin/osascript")
            .arg("-e")
            .arg(apple_script)
            .arg(jsx_path.as_os_str())
            .arg(request_path.as_os_str())
            .arg(response_path.as_os_str())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| BridgeError::IllustratorUnavailable {
                platform: "macos",
                detail: format!("Failed to spawn /usr/bin/osascript: {err}"),
            })?;

        let mut guard = ChildKillGuard(Some(child));
        let start = Instant::now();

        let status = loop {
            let proc_ref = guard.0.as_mut().expect("child present");
            match proc_ref.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {
                    if start.elapsed() >= self.options.timeout {
                        return Err(BridgeError::Transport {
                            detail: format!(
                                "osascript timed out after {:?} waiting for Adobe Illustrator",
                                self.options.timeout
                            ),
                        });
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                Err(err) => {
                    return Err(BridgeError::Transport {
                        detail: format!("Failed waiting on osascript child: {err}"),
                    });
                }
            }
        };

        let mut finished = guard.0.take().expect("child present");
        let mut stdout_buf = String::new();
        let mut stderr_buf = String::new();
        if let Some(mut out) = finished.stdout.take() {
            let _ = out.read_to_string(&mut stdout_buf);
        }
        if let Some(mut err) = finished.stderr.take() {
            let _ = err.read_to_string(&mut stderr_buf);
        }

        if !status.success() {
            let trimmed_err = stderr_buf.trim();
            if trimmed_err.contains("NOT_RUNNING")
                || trimmed_err.contains("Unable to find application")
                || trimmed_err.contains("-10814")
            {
                return Err(BridgeError::IllustratorUnavailable {
                    platform: "macos",
                    detail: trimmed_err.to_owned(),
                });
            }
            return Err(BridgeError::Transport {
                detail: format!("osascript exited with {status}: {trimmed_err}"),
            });
        }

        Ok(stdout_buf.trim().to_owned())
    }
}
