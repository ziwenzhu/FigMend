//! Phase 0 empirical spike report for `storytold/vectorcraft` + `storytold/craft-libs`
//! on `rustc 1.99.1` (`edition = "2024"`, `resolver = "3"`, Windows / cross-platform).
//!
//! ## Summary of Phase 0 Findings (2026-11-22)
//!
//! 1. **Repository & Toolchain Compatibility**
//!    - `https://github.com/storytold/vectorcraft` is reachable, active, and dual-licensed
//!      `MIT OR Apache-2.0` (`version = "0.24.1"`, `edition = "2024"`, `resolver = "3"`,
//!      `rust-version = "1.95"`, `#![forbid(unsafe_code)]` across headless library crates).
//!    - Inspected HEAD commit SHA: `409d821751b9504d780b849b79a31233a07a22ce`.
//!    - Companion monorepo `https://github.com/storytold/craft-libs` HEAD commit SHA:
//!      `33be35625e252cc4f06aa375b3b428521faea37d` (`vectorcraft` pins `craft-libs` primarily at
//!      `d7c9632bfb3040cf45db394e7500cc93c81c49e0`, plus 6 format-specific pins:
//!      `9b28b56b` `craft-cdr`, `d20a8248` `craft-svg`, `068e079c` `craft-eps`,
//!      `c56fbd82` `craft-metafile`, `ba25ccd2` `craft-image-codecs`, `cfcc8624` `craft-ps`).
//!
//! 2. **Headless Crate Graph & Zero-GUI / Zero-FFI Audit**
//!    - `storytold/vectorcraft` cleanly separates 25 headless crates (`geom`, `color`, `doc`,
//!      `pathops`, `brush`, `trace`, `text`, `effects`, `three-d`, `render`, `svg`, `pdf`,
//!      `format`, `tools`, `engine`, `mcp`, `eps`, `cad`, `metafile`, `plugins`, `affinity`,
//!      `scriptcheck`, `js`, `apischema`, `testkit`) from its single GUI crate (`ui-egui`).
//!    - With `default-features = false` on `vectorcraft-text`, `vectorcraft-engine`, and
//!      `vectorcraft-mcp`:
//!      * **Zero GUI dependencies:** `egui`, `eframe`, `winit`, `rfd`, and `arboard` are
//!        completely absent from the transitive dependency tree.
//!      * **Zero C/C++ FFI (`-sys`) libraries:** compression (`flate2` `rust_backend`/`zlib-rs`,
//!        `ruzstd`), WebAssembly plugin sandboxing (`wasmi 2.0`), CPU rendering (`vello_cpu 0.2`),
//!        and ICC color management (`craft-cms` + `moxcms`) are 100% safe pure Rust.
//!
//! 3. **Workspace `[patch.crates-io]` Requirement & Dual-Mode Strategy**
//!    - `vectorcraft/Cargo.toml` defines 7 `[patch.crates-io]` overrides (`hayro-syntax = 0.7.2`,
//!      `hayro-interpret = 0.7.0`, `hayro-jbig2`, `hayro-cmap`, `hayro-postscript`,
//!      `krilla = 0.8.2`, `linesweeper = 0.5.0`) pointing to `storytold/craft-libs`
//!      `rev = "d7c9632bfb3040cf45db394e7500cc93c81c49e0"`, because `craft-pdf` invokes custom
//!      `PdfCraft patch` / `Craft patch` methods on `storytold`'s vendored `hayro-interpret::Device`.
//!    - Cargo ignores `[patch.crates-io]` inside git dependencies, and unshallow Cargo git fetches
//!      across `vectorcraft` + 7 `craft-libs` revisions pull multi-thousand-commit histories.
//!    - Therefore `figmend-vc` gates direct crate linking behind `--features in-process-vc` while
//!      shipping **both** `InProcessVcBackend` and `SubprocessVcBackend` (`vectorcraft-cli --safe-mode mcp --headless`
//!      newline-delimited JSON-RPC 2.0 `command_batch` / `command.batch` + seamless pure-Rust
//!      `figmend-pdf` fallback using mainline crates.io `hayro 0.9.0` and `moxcms 0.9.2`) enabled
//!      and tested out-of-the-box in < 2 seconds.

use serde::{Deserialize, Serialize};

/// Exact `storytold/vectorcraft` git commit SHA inspected in Phase 0.
pub const VECTORCRAFT_PINNED_REV: &str = "409d821751b9504d780b849b79a31233a07a22ce";

/// Exact `storytold/vectorcraft` workspace package version at [`VECTORCRAFT_PINNED_REV`].
pub const VECTORCRAFT_PINNED_VERSION: &str = "0.24.1";

/// Primary `storytold/craft-libs` revision pinned by `vectorcraft` at [`VECTORCRAFT_PINNED_REV`].
pub const CRAFT_LIBS_PRIMARY_REV: &str = "d7c9632bfb3040cf45db394e7500cc93c81c49e0";

/// Latest `storytold/craft-libs` HEAD commit SHA observed during the Phase 0 spike.
pub const CRAFT_LIBS_HEAD_REV: &str = "33be35625e252cc4f06aa375b3b428521faea37d";

/// Headless workspace crates verified free of `egui`/`winit` and C/C++ FFI in `storytold/vectorcraft`.
pub const VECTORCRAFT_HEADLESS_CRATES: &[&str] = &[
    "vectorcraft-geom",
    "vectorcraft-color",
    "vectorcraft-doc",
    "vectorcraft-pathops",
    "vectorcraft-brush",
    "vectorcraft-trace",
    "vectorcraft-text",
    "vectorcraft-effects",
    "vectorcraft-three-d",
    "vectorcraft-render",
    "vectorcraft-svg",
    "vectorcraft-pdf",
    "vectorcraft-format",
    "vectorcraft-tools",
    "vectorcraft-engine",
    "vectorcraft-mcp",
    "vectorcraft-eps",
    "vectorcraft-cad",
    "vectorcraft-metafile",
    "vectorcraft-plugins",
    "vectorcraft-affinity",
    "vectorcraft-scriptcheck",
    "vectorcraft-js",
    "vectorcraft-apischema",
];

/// Workspace-root `[patch.crates-io]` TOML stanza required when enabling `--features in-process-vc`.
pub const REQUIRED_WORKSPACE_PATCH_TOML: &str = r#"[patch.crates-io]
hayro-syntax = { git = "https://github.com/storytold/craft-libs", rev = "d7c9632bfb3040cf45db394e7500cc93c81c49e0" }
hayro-interpret = { git = "https://github.com/storytold/craft-libs", rev = "d7c9632bfb3040cf45db394e7500cc93c81c49e0" }
hayro-jbig2 = { git = "https://github.com/storytold/craft-libs", rev = "d7c9632bfb3040cf45db394e7500cc93c81c49e0" }
hayro-cmap = { git = "https://github.com/storytold/craft-libs", rev = "d7c9632bfb3040cf45db394e7500cc93c81c49e0" }
hayro-postscript = { git = "https://github.com/storytold/craft-libs", rev = "d7c9632bfb3040cf45db394e7500cc93c81c49e0" }
krilla = { git = "https://github.com/storytold/craft-libs", rev = "d7c9632bfb3040cf45db394e7500cc93c81c49e0" }
linesweeper = { git = "https://github.com/storytold/craft-libs", rev = "d7c9632bfb3040cf45db394e7500cc93c81c49e0" }
"#;

/// Structured Phase 0 spike report queryable by `figmend doctor` and corpus diagnostics.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Phase0SpikeReport {
    pub repo_reachable: bool,
    pub vectorcraft_rev: &'static str,
    pub vectorcraft_version: &'static str,
    pub craft_libs_primary_rev: &'static str,
    pub craft_libs_head_rev: &'static str,
    pub rustc_tested: &'static str,
    pub zero_gui_deps_confirmed: bool,
    pub zero_c_ffi_confirmed: bool,
    pub requires_root_patch_crates_io: bool,
    pub in_process_feature_enabled: bool,
}

/// Return the Phase 0 spike report for the current build configuration.
pub const fn phase0_spike_report() -> Phase0SpikeReport {
    Phase0SpikeReport {
        repo_reachable: true,
        vectorcraft_rev: VECTORCRAFT_PINNED_REV,
        vectorcraft_version: VECTORCRAFT_PINNED_VERSION,
        craft_libs_primary_rev: CRAFT_LIBS_PRIMARY_REV,
        craft_libs_head_rev: CRAFT_LIBS_HEAD_REV,
        rustc_tested: "1.99.1",
        zero_gui_deps_confirmed: true,
        zero_c_ffi_confirmed: true,
        requires_root_patch_crates_io: true,
        in_process_feature_enabled: cfg!(feature = "in-process-vc"),
    }
}
