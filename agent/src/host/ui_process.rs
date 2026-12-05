//! Daemon-side manager for the on-demand `spaceman-agent --ui-host` child process.
//!
//! Owns the `0600` Unix domain socket, lazily spawns `--ui-host` only when a visible UI event
//! (Settings, Setup Tour, HUD, Drag Outline, Desk Switcher, Window Overlay) needs to render,
//! streams `DaemonToUi` frames, and forwards `UiToDaemon` events back to the daemon.

use std::{
    collections::VecDeque,
    fs,
    io::BufReader,
    os::unix::net::{UnixListener, UnixStream},
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

use spaceman::app::{
    UiAgentSnapshot, UiNews,
    ui_ipc::{
        DaemonToUi, UI_HOST_FLAG, UI_SOCKET_FLAG, UiToDaemon, bind_socket, read_frame, socket_path,
        write_frame,
    },
};

/// Maximum queued daemon-to-UI frames while waiting for a freshly spawned `--ui-host` to connect.
const MAX_PENDING_FRAMES: usize = 64;

struct ActiveChild {
    child: Child,
    /// Kept open for the daemon's lifetime so EOF immediately terminates `--ui-host` on parent exit.
    _parent_pipe: Option<ChildStdin>,
}

struct ManagerState {
    child: Option<ActiveChild>,
    writer: Option<UnixStream>,
    pending: VecDeque<DaemonToUi>,
    latest_snapshot: Option<UiAgentSnapshot>,
}

impl ManagerState {
    fn child_alive(&mut self) -> bool {
        let Some(active) = self.child.as_mut() else {
            return false;
        };
        match active.child.try_wait() {
            Ok(None) => true,
            Ok(Some(_)) | Err(_) => {
                self.child = None;
                self.writer = None;
                false
            }
        }
    }

    fn queue_pending(&mut self, msg: DaemonToUi) {
        if self.pending.len() >= MAX_PENDING_FRAMES {
            self.pending.pop_front();
        }
        self.pending.push_back(msg);
    }
}

/// Thread-safe handle owned by the headless daemon to manage the on-demand `--ui-host` child.
#[derive(Clone)]
pub(super) struct UiProcessManager {
    socket: PathBuf,
    state: Arc<Mutex<ManagerState>>,
    shutting_down: Arc<AtomicBool>,
}

impl UiProcessManager {
    pub(super) fn start(
        on_ui_event: Arc<dyn Fn(UiToDaemon) + Send + Sync>,
    ) -> Result<Self, String> {
        let path = socket_path().ok_or_else(|| {
            "could not determine UI socket path in Application Support".to_owned()
        })?;
        let listener = bind_socket(&path)?;
        let state = Arc::new(Mutex::new(ManagerState {
            child: None,
            writer: None,
            pending: VecDeque::new(),
            latest_snapshot: None,
        }));
        let shutting_down = Arc::new(AtomicBool::new(false));

        spawn_accept_loop(
            listener,
            Arc::clone(&state),
            Arc::clone(&shutting_down),
            on_ui_event,
        );

        Ok(Self {
            socket: path,
            state,
            shutting_down,
        })
    }

    /// Sends `msg` to the `--ui-host` child. When `spawn_if_needed` is `false` and no UI child is
    /// currently running, background updates (like snapshots) are cached without spawning a process.
    pub(super) fn send(&self, msg: DaemonToUi, spawn_if_needed: bool) -> Result<(), String> {
        if self.shutting_down.load(Ordering::Acquire) {
            return Ok(());
        }
        let Ok(mut state) = self.state.lock() else {
            return Ok(());
        };
        if let DaemonToUi::News(news) = &msg
            && let Some(snapshot) = &news.snapshot
        {
            state.latest_snapshot = Some(snapshot.clone());
        }
        let alive = state.child_alive();
        if !alive && !spawn_if_needed {
            return Ok(());
        }
        if !alive {
            let child = spawn_ui_child(&self.socket)?;
            state.child = Some(child);
            state.writer = None;
        }
        if let Some(writer) = state.writer.as_mut() {
            if write_frame(writer, &msg).is_ok() {
                return Ok(());
            }
            // Broken pipe: UI child exited just before this write.
            state.writer = None;
            if !state.child_alive() && spawn_if_needed {
                let child = spawn_ui_child(&self.socket)?;
                state.child = Some(child);
                state.queue_pending(msg);
            }
        } else {
            state.queue_pending(msg);
        }
        Ok(())
    }

    /// Reaps an exited `--ui-host` child if it has already terminated.
    pub(super) fn reap_exited(&self) {
        if let Ok(mut state) = self.state.lock() {
            let _ = state.child_alive();
        }
    }

    /// Sends `DaemonToUi::Quit`, closes the parent-death pipe, and removes the socket file.
    pub(super) fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::Release);
        if let Ok(mut state) = self.state.lock() {
            if let Some(writer) = state.writer.as_mut() {
                drop(write_frame(writer, &DaemonToUi::Quit));
            }
            state.writer = None;
            if let Some(mut active) = state.child.take() {
                drop(active._parent_pipe);
                drop(active.child.try_wait());
            }
            state.pending.clear();
        }
        drop(fs::remove_file(&self.socket));
    }
}

impl Drop for UiProcessManager {
    fn drop(&mut self) {
        if Arc::strong_count(&self.state) == 1 {
            self.shutdown();
        }
    }
}

fn spawn_ui_child(socket: &PathBuf) -> Result<ActiveChild, String> {
    let exe = std::env::current_exe()
        .map_err(|error| format!("could not resolve spaceman-agent executable: {error}"))?;
    let mut command = Command::new(exe);
    command
        .arg(UI_HOST_FLAG)
        .arg(UI_SOCKET_FLAG)
        .arg(socket)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    let mut child = command
        .spawn()
        .map_err(|error| format!("could not spawn spaceman-agent --ui-host: {error}"))?;
    let parent_pipe = child.stdin.take();
    Ok(ActiveChild {
        child,
        _parent_pipe: parent_pipe,
    })
}

fn spawn_accept_loop(
    listener: UnixListener,
    state: Arc<Mutex<ManagerState>>,
    shutting_down: Arc<AtomicBool>,
    on_ui_event: Arc<dyn Fn(UiToDaemon) + Send + Sync>,
) {
    drop(
        thread::Builder::new()
            .name("spaceman-ui-ipc".into())
            .spawn(move || {
                for incoming in listener.incoming() {
                    if shutting_down.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(stream) = incoming else {
                        continue;
                    };
                    let Ok(mut writer) = stream.try_clone() else {
                        continue;
                    };
                    let (initial_snapshot, pending): (Option<UiAgentSnapshot>, Vec<DaemonToUi>) = {
                        let Ok(mut guard) = state.lock() else {
                            continue;
                        };
                        let snapshot = guard.latest_snapshot.clone();
                        let pending = guard.pending.drain(..).collect();
                        guard.writer = stream.try_clone().ok();
                        (snapshot, pending)
                    };
                    if let Some(snapshot) = initial_snapshot {
                        let seed = DaemonToUi::News(Box::new(UiNews {
                            snapshot: Some(snapshot),
                            ..UiNews::default()
                        }));
                        if write_frame(&mut writer, &seed).is_err() {
                            continue;
                        }
                    }
                    for msg in pending {
                        if write_frame(&mut writer, &msg).is_err() {
                            break;
                        }
                    }
                    let state_for_reader = Arc::clone(&state);
                    let on_event = Arc::clone(&on_ui_event);
                    drop(
                        thread::Builder::new()
                            .name("spaceman-ui-reader".into())
                            .spawn(move || {
                                let mut reader = BufReader::new(stream);
                                while let Ok(Some(msg)) = read_frame::<_, UiToDaemon>(&mut reader) {
                                    on_event(msg);
                                }
                                let exited = state_for_reader.lock().ok().and_then(|mut guard| {
                                    guard.writer = None;
                                    guard.child.take()
                                });
                                if let Some(mut active) = exited {
                                    drop(active._parent_pipe);
                                    drop(active.child.wait());
                                }
                            }),
                    );
                }
            }),
    );
}
