use std::path::{Path, PathBuf};

use super::Config;

/// Wall-clock duration since the Unix epoch.
#[must_use]
#[expect(
    clippy::disallowed_methods,
    reason = "config::now is the central wall-clock adapter"
)]
pub fn now() -> std::time::Duration {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
}

/// Optional `SPACEMAN_MANAGED_DISPLAY` override read at startup.
#[expect(
    clippy::disallowed_methods,
    reason = "startup environment variables are read in config"
)]
pub fn managed_display_env() -> Result<Option<String>, String> {
    match std::env::var("SPACEMAN_MANAGED_DISPLAY") {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => {
            Err("SPACEMAN_MANAGED_DISPLAY must be valid UTF-8".into())
        }
    }
}

/// When the config file last changed, or `None` while it doesn't exist.
#[must_use]
pub fn modified() -> Option<std::time::SystemTime> {
    std::fs::metadata(config_path()?).ok()?.modified().ok()
}

pub fn config_path() -> Option<PathBuf> {
    std::env::var_os("SPACEMAN_CONFIG")
        .map(PathBuf::from)
        .or_else(|| application_support_path("config.toml"))
}

pub fn application_support_path(file: &str) -> Option<PathBuf> {
    std::env::var_os("SPACEMAN_APPLICATION_SUPPORT")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .map(|home| home.join("Library/Application Support/Spaceman"))
        })
        .map(|directory| directory.join(file))
}

pub const PAUSED_AFTER_SKIP_FILE: &str = "paused-after-skip";

#[cfg(test)]
pub(crate) const FIRST_RUN_STATE_MARKERS: [&str; 8] = FIRST_RUN_MARKERS;

const FIRST_RUN_MARKERS: [&str; 8] = [
    "onboarding-complete",
    "onboarding-step",
    PAUSED_AFTER_SKIP_FILE,
    "workspace-state.json",
    "parked-windows.json",
    "window-memory.json",
    crate::journal::JOURNAL_FILE,
    crate::journal::ROTATED_JOURNAL_FILE,
];

/// Whether the user skipped or dismissed the first-run setup tour before arranging, keeping
/// Spaceman paused across launches until they resume and confirm their arrangement.
#[must_use]
pub fn paused_after_skip() -> bool {
    application_support_path(PAUSED_AFTER_SKIP_FILE)
        .and_then(|path| path.parent().map(paused_after_skip_at))
        .unwrap_or(false)
}

#[must_use]
pub fn paused_after_skip_at(directory: &Path) -> bool {
    directory.join(PAUSED_AFTER_SKIP_FILE).is_file()
}

pub fn record_paused_after_skip() {
    if let Some(path) = application_support_path(PAUSED_AFTER_SKIP_FILE)
        && let Some(directory) = path.parent()
        && let Err(error) = record_paused_after_skip_at(directory)
    {
        crate::agent_log::write_line(&format!(
            "could not record {PAUSED_AFTER_SKIP_FILE}: {error}\n"
        ));
    }
}

pub fn record_paused_after_skip_at(directory: &Path) -> Result<(), String> {
    crate::state_file::write_atomic_owner_only(&directory.join(PAUSED_AFTER_SKIP_FILE), b"1\n")
        .map_err(|error| error.to_string())
}

pub fn clear_paused_after_skip() {
    if let Some(path) = application_support_path(PAUSED_AFTER_SKIP_FILE)
        && let Some(directory) = path.parent()
    {
        clear_paused_after_skip_at(directory);
    }
}

pub fn clear_paused_after_skip_at(directory: &Path) {
    drop(std::fs::remove_file(directory.join(PAUSED_AFTER_SKIP_FILE)));
}

const FIRST_RUN_CTRL_ALT_CONFIG: &str =
    "# Spaceman configuration.\nversion = 1\n\n[shortcuts]\nmodifier = \"ctrl+alt\"\n";

fn is_missing(path: &Path) -> bool {
    matches!(
        std::fs::symlink_metadata(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound
    )
}

/// Seeds `config.toml` with `modifier = "ctrl+alt"` on a brand-new install when the active
/// keyboard layout relies on Option to type ASCII punctuation. Custom `SPACEMAN_CONFIG` paths,
/// existing `config.toml` files, and existing installs are left untouched.
#[cfg(target_os = "macos")]
pub(crate) fn seed_first_run_config() -> Result<bool, String> {
    if std::env::var_os("SPACEMAN_CONFIG").is_some() {
        return Ok(false);
    }
    let Some(config_path) = application_support_path("config.toml") else {
        return Ok(false);
    };
    let Some(support_dir) = config_path.parent() else {
        return Ok(false);
    };
    seed_first_run_config_at(support_dir, &config_path, || {
        crate::keyboard_layout::LayoutSnapshot::current()
            .is_ok_and(|layout| layout.option_types_ascii_punctuation())
    })
}

pub(crate) fn seed_first_run_config_at(
    support_dir: &Path,
    config_path: &Path,
    option_types_punctuation: impl FnOnce() -> bool,
) -> Result<bool, String> {
    if !is_missing(config_path)
        || FIRST_RUN_MARKERS
            .iter()
            .any(|marker| !is_missing(&support_dir.join(marker)))
        || !option_types_punctuation()
    {
        return Ok(false);
    }
    crate::state_file::write_atomic_owner_only(config_path, FIRST_RUN_CTRL_ALT_CONFIG.as_bytes())
        .map_err(|error| error.to_string())?;
    Ok(true)
}

pub fn load_path(path: &Path) -> Result<Config, String> {
    let source = std::fs::read_to_string(path)
        .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
    parse_path(path, &source)
}

pub(super) fn parse_path(path: &Path, source: &str) -> Result<Config, String> {
    Config::parse(source).map_err(|error| format!("{}: {error}", path.display()))
}
