use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::error::PdfError;

/// Result of probing Ghostscript availability for `figmend doctor`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GhostscriptProbe {
    pub available: bool,
    pub binary_path: Option<PathBuf>,
    pub version: Option<String>,
    /// Always `true` when discovered by FigMend (`gs` or `gswin64c.exe`, never GUI `gswin64.exe`).
    pub is_console_safe: bool,
    pub note: Option<String>,
}

/// Color conversion target for Ghostscript PDF finishing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum GsColorStrategy {
    #[default]
    LeaveColorUnchanged,
    Rgb,
    Gray,
}

/// Hardened Ghostscript PDF finishing job specification.
#[derive(Clone, Debug)]
pub struct GhostscriptJob {
    pub input_pdf: PathBuf,
    pub output_pdf: PathBuf,
    pub color_strategy: GsColorStrategy,
    pub embed_all_fonts: bool,
    pub timeout: Duration,
    /// Optional explicit binary path override (validated to reject Windows GUI `gswin64.exe` / `gswin32.exe`).
    pub binary_override: Option<PathBuf>,
}

impl GhostscriptJob {
    pub fn new(input_pdf: impl AsRef<Path>, output_pdf: impl AsRef<Path>) -> Self {
        Self {
            input_pdf: input_pdf.as_ref().to_path_buf(),
            output_pdf: output_pdf.as_ref().to_path_buf(),
            color_strategy: GsColorStrategy::LeaveColorUnchanged,
            embed_all_fonts: true,
            timeout: Duration::from_secs(30),
            binary_override: None,
        }
    }
}

/// Output captured from a completed Ghostscript run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GhostscriptResult {
    pub binary_path: PathBuf,
    pub output_pdf: PathBuf,
    pub bytes_written: u64,
    pub stdout: String,
    pub stderr: String,
}

/// Validate that a Ghostscript binary path is NOT a Windows GUI binary (`gswin64.exe` / `gswin32.exe`),
/// which would pop up an interactive window and hang a headless MCP server.
pub fn validate_console_ghostscript_binary(path: &Path) -> Result<(), PdfError> {
    // Split on both separators so a Windows path is recognised on any host.
    let path_str = path.to_string_lossy();
    let file_name = path_str
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();

    if matches!(
        file_name.as_str(),
        "gswin64.exe" | "gswin64" | "gswin32.exe" | "gswin32"
    ) {
        return Err(PdfError::UnsafeGhostscriptGuiBinary(
            path.display().to_string(),
        ));
    }
    Ok(())
}

/// Discover the console Ghostscript executable (`gswin64c.exe` / `gswin32c.exe` on Windows,
/// `gs` on macOS/Linux) without ever selecting the GUI `gswin64.exe` executable.
pub fn discover_ghostscript_binary() -> Option<PathBuf> {
    if let Some(override_env) = std::env::var_os("FIGMEND_GS_BIN") {
        let p = PathBuf::from(override_env);
        if validate_console_ghostscript_binary(&p).is_ok() && p.is_file() {
            return Some(p);
        }
    }

    let candidates: &[&str] = if cfg!(windows) {
        &["gswin64c.exe", "gswin32c.exe", "gs.exe"]
    } else {
        &["gs"]
    };

    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            for &bin in candidates {
                let full = dir.join(bin);
                if full.is_file() && validate_console_ghostscript_binary(&full).is_ok() {
                    return Some(full);
                }
            }
        }
    }

    #[cfg(windows)]
    {
        for env_key in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(pf) = std::env::var_os(env_key) {
                let gs_root = PathBuf::from(pf).join("gs");
                if let Ok(entries) = std::fs::read_dir(gs_root) {
                    let mut dirs: Vec<PathBuf> = entries
                        .filter_map(|e| e.ok().map(|e| e.path()))
                        .filter(|p| p.is_dir())
                        .collect();
                    // Sort descending so newest `gs10.xx.x` wins.
                    dirs.sort();
                    dirs.reverse();
                    for dir in dirs {
                        for bin in ["gswin64c.exe", "gswin32c.exe"] {
                            let candidate = dir.join("bin").join(bin);
                            if candidate.is_file() {
                                return Some(candidate);
                            }
                        }
                    }
                }
            }
        }
    }

    #[cfg(not(windows))]
    {
        for dir in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] {
            let candidate = Path::new(dir).join("gs");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    None
}

/// Probe Ghostscript asynchronously for `figmend doctor` with `Stdio::null()`, `kill_on_drop(true)`,
/// and a bounded timeout. Returns `available: false` cleanly (never panicking or failing) when
/// Ghostscript is not installed.
pub async fn probe_ghostscript() -> GhostscriptProbe {
    probe_ghostscript_with_binary(discover_ghostscript_binary(), Duration::from_secs(5)).await
}

/// Probe a specific optional Ghostscript path asynchronously.
pub async fn probe_ghostscript_with_binary(
    binary: Option<PathBuf>,
    timeout: Duration,
) -> GhostscriptProbe {
    let Some(bin_path) = binary else {
        return GhostscriptProbe {
            available: false,
            binary_path: None,
            version: None,
            is_console_safe: true,
            note: Some(if cfg!(windows) {
                "Ghostscript console binary (gswin64c.exe) not found in PATH or Program Files; it is optional (used to embed fonts)"
                        .to_string()
            } else {
                "Ghostscript (gs) not found in PATH; it is optional (used to embed fonts)"
                    .to_string()
            }),
        };
    };

    if let Err(e) = validate_console_ghostscript_binary(&bin_path) {
        return GhostscriptProbe {
            available: false,
            binary_path: Some(bin_path),
            version: None,
            is_console_safe: false,
            note: Some(e.to_string()),
        };
    }

    let mut cmd = Command::new(&bin_path);
    cmd.args(["-dSAFER", "-dBATCH", "-dNOPAUSE", "--version"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    match tokio::time::timeout(timeout, cmd.output()).await {
        Ok(Ok(out)) if out.status.success() => {
            let ver = String::from_utf8_lossy(&out.stdout).trim().to_string();
            GhostscriptProbe {
                available: true,
                binary_path: Some(bin_path),
                version: Some(ver),
                is_console_safe: true,
                note: None,
            }
        }
        Ok(Ok(out)) => GhostscriptProbe {
            available: false,
            binary_path: Some(bin_path),
            version: None,
            is_console_safe: true,
            note: Some(format!(
                "Ghostscript exited with status {:?}: {}",
                out.status.code(),
                String::from_utf8_lossy(&out.stderr).trim()
            )),
        },
        Ok(Err(err)) => GhostscriptProbe {
            available: false,
            binary_path: Some(bin_path),
            version: None,
            is_console_safe: true,
            note: Some(format!("failed to spawn Ghostscript: {err}")),
        },
        Err(_) => GhostscriptProbe {
            available: false,
            binary_path: Some(bin_path),
            version: None,
            is_console_safe: true,
            note: Some(format!(
                "Ghostscript --version timed out after {} ms",
                timeout.as_millis()
            )),
        },
    }
}

/// Build the hardened `-dSAFER -dBATCH -dNOPAUSE` argument vector for a [`GhostscriptJob`].
pub fn build_ghostscript_args(job: &GhostscriptJob, temp_output_path: &Path) -> Vec<String> {
    let mut args = vec![
        "-dSAFER".to_string(),
        "-dBATCH".to_string(),
        "-dNOPAUSE".to_string(),
        "-dNOSAFER=false".to_string(),
        "-sDEVICE=pdfwrite".to_string(),
        "-dCompatibilityLevel=1.7".to_string(),
        "-dAutoRotatePages=/None".to_string(),
    ];

    if job.embed_all_fonts {
        args.push("-dEmbedAllFonts=true".to_string());
        args.push("-dSubsetFonts=true".to_string());
        args.push("-dCompressFonts=true".to_string());
        args.push("-dMaxSubsetPct=100".to_string());
    }

    match job.color_strategy {
        GsColorStrategy::LeaveColorUnchanged => {
            args.push("-sColorConversionStrategy=LeaveColorUnchanged".to_string());
        }
        GsColorStrategy::Rgb => {
            args.push("-sColorConversionStrategy=sRGB".to_string());
            args.push("-sProcessColorModel=DeviceRGB".to_string());
        }
        GsColorStrategy::Gray => {
            args.push("-sColorConversionStrategy=Gray".to_string());
            args.push("-sProcessColorModel=DeviceGray".to_string());
        }
    }

    args.push(format!("-sOutputFile={}", temp_output_path.display()));
    args.push("-f".to_string());
    args.push(job.input_pdf.display().to_string());
    args
}

/// Execute a hardened Ghostscript PDF finishing job with `-dSAFER -dBATCH -dNOPAUSE`,
/// `Stdio::null()` stdin, piped stdout/stderr, `kill_on_drop(true)`, atomic output persistence,
/// and `tokio::time::timeout`.
pub async fn run_ghostscript_finish(job: &GhostscriptJob) -> Result<GhostscriptResult, PdfError> {
    let bin_path = match &job.binary_override {
        Some(b) => {
            validate_console_ghostscript_binary(b)?;
            b.clone()
        }
        None => discover_ghostscript_binary().ok_or(PdfError::GhostscriptNotFound)?,
    };

    if !job.input_pdf.is_file() {
        return Err(PdfError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("input PDF does not exist: {}", job.input_pdf.display()),
        )));
    }

    let out_parent = job
        .output_pdf
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(out_parent)?;
    let tmp_out = tempfile::Builder::new()
        .prefix(".figmend-gs-")
        .suffix(".pdf")
        .tempfile_in(out_parent)?;
    let tmp_path = tmp_out.into_temp_path();

    let args = build_ghostscript_args(job, &tmp_path);

    let mut cmd = Command::new(&bin_path);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let timeout_ms = job.timeout.as_millis() as u64;
    let out = tokio::time::timeout(job.timeout, cmd.output())
        .await
        .map_err(|_| PdfError::GhostscriptTimeout { timeout_ms })?
        .map_err(PdfError::Io)?;

    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();

    if !out.status.success() {
        return Err(PdfError::GhostscriptFailed {
            exit_code: out.status.code(),
            stderr: if stderr.trim().is_empty() {
                stdout
            } else {
                stderr
            },
        });
    }

    let meta = std::fs::metadata(&tmp_path)?;
    let bytes_written = meta.len();
    tmp_path
        .persist(&job.output_pdf)
        .map_err(|e| PdfError::Io(e.error))?;

    Ok(GhostscriptResult {
        binary_path: bin_path,
        output_pdf: job.output_pdf.clone(),
        bytes_written,
        stdout,
        stderr,
    })
}
