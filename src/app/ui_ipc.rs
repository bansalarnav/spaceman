//! Local owner-only (`0600`) Unix-socket IPC between the headless `spaceman-agent` daemon and its
//! on-demand `--ui-host` Rune child process.
//!
//! Framing is newline-delimited JSON with a 4 MiB line cap. All payloads are strictly title-free,
//! matching [`super::UiBridge`].

use std::{
    fs,
    io::{self, BufRead, Write},
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{
    app::{UiAction, UiNews},
    deep_link::OpenTarget,
    shortcuts::Shortcuts,
};

/// Internal CLI flag selecting the on-demand Rune UI child mode.
pub const UI_HOST_FLAG: &str = "--ui-host";
/// Internal CLI flag naming the daemon's `0600` Unix socket path.
pub const UI_SOCKET_FLAG: &str = "--ui-socket";

/// Maximum accepted JSON frame size in bytes (4 MiB).
const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

/// Messages sent from the headless daemon to the on-demand `--ui-host` child.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub enum DaemonToUi {
    /// Batched UI state / overlay update (`UiBridge::take_news`).
    News(Box<UiNews>),
    /// Open or focus the Settings window.
    OpenSettings,
    /// Open Settings navigated to a resolved `spaceman://` deep-link target.
    OpenTarget(OpenTarget),
    /// Open Settings on the Setup Tour.
    OpenSetup,
    /// Open Settings on the Arrange Preview board.
    OpenArrange,
    /// Daemon is exiting: shut down the UI child immediately.
    Quit,
}

/// Messages sent from the `--ui-host` child back to the headless daemon.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub enum UiToDaemon {
    /// Standard UI action forwarded into `MainThreadAgent`.
    Action(UiAction),
    /// Settings › Shortcuts is recording a chord (hold global hotkeys off).
    ShortcutRecording(bool),
    /// Setup Tour › Try it is practicing shortcuts while its window is key.
    ShortcutPractice(bool),
    /// Settings saved a new `[shortcuts]` table; apply immediately on the daemon.
    ShortcutsSaved(Shortcuts),
    /// A `spaceman://` URL was delivered directly to the UI child process.
    OpenUrl(String),
}

/// Returns the daemon's per-PID Unix socket path inside Application Support.
#[must_use]
pub fn socket_path() -> Option<PathBuf> {
    crate::config::application_support_path(&format!("ui-host-{}.sock", std::process::id()))
}

/// Binds an owner-only (`0600`) Unix listener at `path`, removing any stale socket file first.
pub fn bind_socket(path: &Path) -> Result<UnixListener, String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("could not create UI socket dir: {error}"))?;
    }
    if path.exists() {
        drop(fs::remove_file(path));
    }
    let listener = UnixListener::bind(path)
        .map_err(|error| format!("could not bind UI socket {}: {error}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(|error| {
        drop(fs::remove_file(path));
        format!("could not restrict UI socket permissions: {error}")
    })?;
    Ok(listener)
}

/// Serializes `value` as a single newline-terminated JSON frame.
pub fn write_frame<W: Write, T: Serialize>(writer: &mut W, value: &T) -> io::Result<()> {
    let mut line = serde_json::to_vec(value)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    line.push(b'\n');
    writer.write_all(&line)?;
    writer.flush()
}

/// Reads one newline-terminated JSON frame up to [`MAX_FRAME_BYTES`].
/// Returns `Ok(None)` on clean EOF.
pub fn read_frame<R: BufRead, T: DeserializeOwned>(reader: &mut R) -> io::Result<Option<T>> {
    let mut buf = Vec::new();
    let mut total = 0usize;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if total == 0 {
                return Ok(None);
            }
            break;
        }
        let newline = available.iter().position(|&b| b == b'\n');
        let take = newline.map_or(available.len(), |idx| idx + 1);
        total = total.saturating_add(take);
        if total > MAX_FRAME_BYTES {
            reader.consume(take);
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "UI IPC frame exceeded maximum size",
            ));
        }
        buf.extend_from_slice(&available[..take]);
        reader.consume(take);
        if newline.is_some() {
            break;
        }
    }
    let parsed = serde_json::from_slice(&buf)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    Ok(Some(parsed))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;
    use crate::{WorkspaceId, app::UiHudToast};

    #[test]
    fn round_trips_daemon_and_ui_frames() {
        let mut wire = Vec::new();
        let sent_a = DaemonToUi::OpenSettings;
        let sent_b = DaemonToUi::News(Box::new(UiNews {
            toast: Some(UiHudToast::paused("Paused")),
            ..UiNews::default()
        }));
        write_frame(&mut wire, &sent_a).unwrap();
        write_frame(&mut wire, &sent_b).unwrap();

        let mut reader = Cursor::new(wire);
        assert_eq!(
            read_frame::<_, DaemonToUi>(&mut reader).unwrap(),
            Some(sent_a)
        );
        assert_eq!(
            read_frame::<_, DaemonToUi>(&mut reader).unwrap(),
            Some(sent_b)
        );
        assert_eq!(read_frame::<_, DaemonToUi>(&mut reader).unwrap(), None);

        let mut ui_wire = Vec::new();
        let ui_msg = UiToDaemon::Action(UiAction::SwitchWorkspace(WorkspaceId::THREE));
        write_frame(&mut ui_wire, &ui_msg).unwrap();
        let mut ui_reader = Cursor::new(ui_wire);
        assert_eq!(
            read_frame::<_, UiToDaemon>(&mut ui_reader).unwrap(),
            Some(ui_msg)
        );
    }
}
