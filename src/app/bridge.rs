use std::sync::{Arc, Mutex, mpsc::Sender};

use crate::{
    Axis, Rect, WorkspaceId, login_item,
    onboarding_plan::{Arrangement, Inventory},
};

use super::{
    Action, UiSwitcherDrop, UiSwitcherSelection, UiSwitcherSnapshot, UiSwitcherState,
    UiWindowOverlay, WindowOverlayCommand, WorkerAction,
};

/// Normalized preview coordinate space for HUD split rectangles.
pub const HUD_PREVIEW_RECT: Rect = Rect {
    x: 0,
    y: 0,
    width: 1500,
    height: 1100,
};

/// [`HUD_PREVIEW_RECT`] turned on its side, for a portrait display's previews.
pub const HUD_PORTRAIT_PREVIEW_RECT: Rect = Rect {
    x: 0,
    y: 0,
    width: HUD_PREVIEW_RECT.height,
    height: HUD_PREVIEW_RECT.width,
};

/// The preview space for a display: [`HUD_PORTRAIT_PREVIEW_RECT`] when `portrait`.
#[must_use]
pub const fn hud_preview_rect(portrait: bool) -> Rect {
    if portrait {
        HUD_PORTRAIT_PREVIEW_RECT
    } else {
        HUD_PREVIEW_RECT
    }
}

/// Actions the in-process Rune window or HUD overlay can send to the agent loop.
#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub enum UiAction {
    ToggleAutomatic,
    /// The first-run setup tour finished: automatic tiling may start.
    FinishSetup,
    /// The first-run setup tour ended without starting: windows stay where they are, paused.
    SkipSetup,
    /// The setup tour asks which windows are open, to suggest an arrangement.
    PlanSetup,
    /// Start tiling with the open windows arranged as the setup tour's plan says.
    Arrange(Arrangement),
    /// Pause tiling and put every window back where it was before the arrangement.
    UndoArrangement,
    /// Restore every window, then quit.
    Quit,
    OpenSettings,
    OpenAccessibility,
    CheckForUpdates,
    /// Restore every window, then install the staged update and relaunch.
    InstallUpdate,
    /// Switch to the update channel's release on offer.
    ConfirmUpdateSwitch,
    /// Open the release's download, for a copy that can't update itself.
    DownloadUpdate,
    ToggleLaunchAtLogin,
    SetLaunchAtLogin(bool),
    SetHud(bool),
    SetSwipeMode(Option<crate::swipe::Fingers>),
    SetSwipeThreshold(crate::swipe::SwipeThreshold),
    SetPauseOnBuiltinDisplay(bool),
    SwitchWorkspace(WorkspaceId),
    Retile,
    MarkWrong,
    /// A Window overlay card's button.
    WindowOverlay(WindowOverlayCommand),
    /// Pointer hovered a target inside the Desk Switcher overlay.
    SwitcherHover(UiSwitcherSelection),
    /// Pointer clicked a target inside the Desk Switcher overlay.
    SwitcherCommit(UiSwitcherSelection),
    /// Pointer dropped a window on a workspace or its float shelf inside the Desk Switcher.
    SwitcherDrop(UiSwitcherDrop),
}

impl From<UiAction> for Action {
    fn from(action: UiAction) -> Self {
        match action {
            UiAction::ToggleAutomatic => Self::ToggleAutomatic,
            UiAction::FinishSetup => Self::FinishSetup,
            UiAction::SkipSetup => Self::SkipSetup,
            UiAction::PlanSetup => Self::PlanSetup,
            UiAction::Arrange(arrangement) => Self::Arrange(arrangement),
            UiAction::UndoArrangement => Self::UndoArrangement,
            UiAction::Quit => Self::Quit,
            UiAction::OpenSettings => Self::OpenSettings,
            UiAction::OpenAccessibility => Self::OpenAccessibility,
            UiAction::CheckForUpdates => Self::CheckForUpdates,
            UiAction::InstallUpdate => Self::InstallUpdate,
            UiAction::ConfirmUpdateSwitch => Self::ConfirmUpdateSwitch,
            UiAction::DownloadUpdate => Self::DownloadUpdate,
            UiAction::ToggleLaunchAtLogin => Self::ToggleLaunchAtLogin,
            UiAction::SetLaunchAtLogin(enabled) => Self::SetLaunchAtLogin(enabled),
            UiAction::SetHud(enabled) => Self::SetHud(enabled),
            UiAction::SetSwipeMode(mode) => Self::SetSwipeMode(mode),
            UiAction::SetSwipeThreshold(threshold) => Self::SetSwipeThreshold(threshold),
            UiAction::SetPauseOnBuiltinDisplay(enabled) => Self::SetPauseOnBuiltinDisplay(enabled),
            UiAction::SwitchWorkspace(workspace) => {
                Self::Worker(WorkerAction::SelectWorkspace(workspace))
            }
            UiAction::Retile => Self::Worker(WorkerAction::Retile),
            UiAction::MarkWrong => Self::Worker(WorkerAction::MarkWrong(None)),
            UiAction::WindowOverlay(command) => Self::Worker(WorkerAction::WindowOverlay(command)),
            UiAction::SwitcherHover(selection) => Self::SwitcherHover(selection),
            UiAction::SwitcherCommit(selection) => Self::SwitcherCommit(selection),
            UiAction::SwitcherDrop(drop) => Self::SwitcherDrop(drop),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub enum UiHudKind {
    Workspace,
    Moved,
    Layout { axis: Axis },
    Fullscreen { enabled: bool },
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub enum UiHudLayout {
    Split(Vec<Rect>),
    Fullscreen,
}

/// The most displays one HUD event describes.
pub const HUD_MAX_DISPLAYS: usize = 8;
/// The most tiles one HUD workspace carries.
pub const HUD_MAX_TILES: usize = 16;
/// The most floating apps one HUD workspace carries.
pub const HUD_MAX_FLOATING: usize = 8;

/// Transient, title-free status toast shown in the non-activating HUD overlay, even when
/// the Workspace HUD is turned off.
#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct UiHudToast {
    pub message: String,
    pub paused: bool,
}

impl UiHudToast {
    #[must_use]
    pub fn paused(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            paused: true,
        }
    }

    #[must_use]
    pub fn resumed(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            paused: false,
        }
    }
}

/// Title-free Workspace HUD event emitted on explicit user actions and when a
/// tiled window joins a visible Fullscreen Layout workspace: every display's
/// row of workspaces, with their layouts and the bundle IDs of the apps in them.
#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct UiHudEvent {
    /// The workspace the action was on: switched to, moved to, or relaid.
    pub workspace: WorkspaceId,
    pub kind: UiHudKind,
    pub displays: Vec<UiHudDisplay>,
}

/// One display's row: its visible workspace and every other one holding windows, in order.
#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct UiHudDisplay {
    /// The display's ID, as `DisplayOutput::id` gives it.
    pub id: String,
    pub visible: Option<WorkspaceId>,
    /// The workspace a switch on this display just left, so the HUD can start from it.
    pub from: Option<WorkspaceId>,
    pub workspaces: Vec<UiHudWorkspace>,
    /// Every workspace in listing order (`settings.workspace_order`, then 1-10 and A-Z), so the
    /// HUD can place a workspace this row leaves out; empty means that default order.
    pub order: Vec<WorkspaceId>,
    /// A portrait display: its previews are in [`HUD_PORTRAIT_PREVIEW_RECT`] space and
    /// the Layouts style draws them tall.
    pub portrait: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct UiHudWorkspace {
    pub workspace: WorkspaceId,
    /// Fullscreen Layout: the first tile is the window in front.
    pub fullscreen: bool,
    /// Tiles in layout order.
    pub tiles: Vec<UiHudTile>,
    /// Bundle IDs of the floating windows the workspace owns, once each.
    pub floating: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct UiHudTile {
    /// The tile's slot, stable while the window keeps its place.
    pub key: u64,
    /// In [`HUD_PREVIEW_RECT`] space, or [`HUD_PORTRAIT_PREVIEW_RECT`] on a portrait row.
    pub rect: Rect,
    pub bundle: Option<String>,
}

impl UiHudEvent {
    /// The display whose row holds `workspace`.
    #[must_use]
    pub fn display_of(&self, workspace: WorkspaceId) -> Option<&UiHudDisplay> {
        self.displays.iter().find(|display| {
            display
                .workspaces
                .iter()
                .any(|entry| entry.workspace == workspace)
        })
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub enum UiLaunchAtLogin {
    #[default]
    Off,
    On,
    NeedsApproval,
    Failed(String),
}

impl UiLaunchAtLogin {
    pub(super) fn from_result(result: Result<login_item::Status, String>) -> Self {
        match result {
            Ok(login_item::Status::Enabled) => Self::On,
            Ok(login_item::Status::Disabled) => Self::Off,
            Ok(login_item::Status::RequiresApproval) => Self::NeedsApproval,
            Err(error) => Self::Failed(error),
        }
    }

    pub(super) fn as_settings_value(&self) -> String {
        match self {
            Self::On => "enabled".into(),
            Self::Off => "disabled".into(),
            Self::NeedsApproval => "requires-approval".into(),
            Self::Failed(error) => format!("error: {error}"),
        }
    }
}

/// What the in-app updater is doing (`crate::updater`).
#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub enum UiUpdateStatus {
    /// Updates are off for this copy: turned off, or not in a `Spaceman.app`.
    #[default]
    Unavailable,
    /// A build from source, which its checkout updates.
    SourceBuild,
    Idle,
    Checking,
    UpToDate,
    Downloading,
    /// A verified update waits for Install & restart.
    Ready {
        version: String,
    },
    /// The update channel setting names another channel, whose release waits
    /// for the user to switch to it.
    Switch {
        channel: String,
        version: String,
    },
    /// A release this copy can't install itself (a read-only or translocated
    /// location); the user downloads it.
    Download {
        version: String,
    },
    /// Windows are restored and the update is swapped in; Spaceman relaunches.
    Installing,
    Failed,
}

impl UiUpdateStatus {
    pub(crate) const fn as_str(&self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::SourceBuild => "source-build",
            Self::Idle => "idle",
            Self::Checking => "checking",
            Self::UpToDate => "up-to-date",
            Self::Downloading => "downloading",
            Self::Ready { .. } => "ready",
            Self::Switch { .. } => "switch-available",
            Self::Download { .. } => "download-available",
            Self::Installing => "installing",
            Self::Failed => "failed",
        }
    }

    /// The version a ready update installs.
    #[must_use]
    pub fn ready_version(&self) -> Option<&str> {
        match self {
            Self::Ready { version } => Some(version),
            _ => None,
        }
    }

    /// Whether a manual check may start now.
    #[must_use]
    pub const fn can_check(&self) -> bool {
        matches!(
            self,
            Self::Idle
                | Self::UpToDate
                | Self::Failed
                | Self::Ready { .. }
                | Self::Switch { .. }
                | Self::Download { .. }
        )
    }
}

/// Active Secure Event Input hold, published once it outlasts a routine blip (or swallows an
/// Option press) and cleared as soon as Secure Input ends.
#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub enum UiSecureInput {
    /// macOS attributed Secure Input to a specific app (such as `"1Password"`).
    App(String),
    /// macOS named an unreliable session fallback (`"loginwindow"` or `"Finder"`).
    Reported(String),
    /// Secure Input is active without a reported process name.
    Unknown,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct UiAgentSnapshot {
    pub accessibility: bool,
    pub automatic: bool,
    pub hud: bool,
    pub launch_at_login: UiLaunchAtLogin,
    pub update: UiUpdateStatus,
    pub active_workspaces: Vec<WorkspaceId>,
    pub last_error: Option<String>,
    /// Live Secure Input hold while another process holds it; `None` when off.
    pub secure_input: Option<UiSecureInput>,
    /// The previous `[shortcuts]` table while it is still registered because the saved one was
    /// rejected; `None` otherwise, including once tiling stops and no shortcut is registered.
    pub running_shortcuts: Option<crate::shortcuts::Shortcuts>,
    /// The named workspaces this session registers shortcuts for, fixed when it started; `None`
    /// when unknown. A workspace enabled by a later config edit gets its shortcuts on next start.
    pub shortcut_workspaces: Option<Vec<WorkspaceId>>,
}

impl UiAgentSnapshot {
    pub(super) fn to_settings_json(&self) -> serde_json::Value {
        serde_json::json!({
            "version": crate::updater::build_version(),
            "accessibility": self.accessibility,
            "automatic": self.automatic,
            "hud": self.hud,
            "launch_at_login": self.launch_at_login.as_settings_value(),
            "update": self.update.as_str(),
            "update_version": self.update.ready_version(),
            "active_workspaces": self.active_workspaces,
            "last_error": self.last_error,
        })
    }
}

/// Interactive finger-tracked HUD scrub update (`[labs] swipe_scrub`, #831).
#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub enum UiHudScrub {
    /// Fingers are gliding horizontally across `row`'s workspaces at continuous `position`
    /// (in workspace index units, softly rubber-banded past ends); `selected` is the
    /// workspace that will commit on release.
    Active {
        row: UiHudDisplay,
        position: f32,
        selected: WorkspaceId,
    },
    /// Fingers lifted and committed `target`: snap the marker onto `target` while the
    /// worker performs the single switch.
    Commit {
        display_id: String,
        target: WorkspaceId,
    },
    /// Fingers returned to the starting workspace or the gesture cancelled: snap back to
    /// the active workspace and resume auto-dismiss.
    Cancel { display_id: String },
}

/// The Window overlay Lab's chord was held long enough (with what it shows), or let go.
#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub enum UiWindowOverlayNews {
    Show(UiWindowOverlay),
    Hide,
}

/// Title-free drop-slot outline shown in the non-activating drag overlay while
/// previewing a tile drag, in global screen coordinates paired with its display.
#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct UiDragOutline {
    pub display_id: String,
    pub screen: Rect,
    pub frame: Rect,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct UiNews {
    pub snapshot: Option<UiAgentSnapshot>,
    pub hud: Option<UiHudEvent>,
    pub hud_scrub: Option<UiHudScrub>,
    pub toast: Option<UiHudToast>,
    pub window_overlay: Option<UiWindowOverlayNews>,
    /// Drag drop-zone outline update: `Some(Some(outline))` shows or moves it,
    /// `Some(None)` hides it, and `None` means unchanged since the last poll.
    pub drag_outline: Option<Option<UiDragOutline>>,
    /// The `⌘Tab` switcher opened, moved or closed.
    pub switcher: Option<UiSwitcherState>,
    /// The open windows the setup tour asked for, title-free.
    pub inventory: Option<Inventory>,
    /// Windows whose original size Undo couldn't restore.
    pub undo_kept: Option<usize>,
    pub config_changed: bool,
}

impl UiNews {
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.snapshot.is_none()
            && self.hud.is_none()
            && self.hud_scrub.is_none()
            && self.toast.is_none()
            && self.window_overlay.is_none()
            && self.drag_outline.is_none()
            && self.switcher.is_none()
            && self.inventory.is_none()
            && self.undo_kept.is_none()
            && !self.config_changed
    }

    /// Whether this batch contains a visible overlay or interactive update that should spawn the
    /// on-demand `--ui-host` child process if it is not already running.
    #[must_use]
    pub fn requires_ui_launch(&self) -> bool {
        self.hud.is_some()
            || self.hud_scrub.is_some()
            || self.toast.is_some()
            || matches!(self.window_overlay, Some(UiWindowOverlayNews::Show(_)))
            || matches!(self.drag_outline, Some(Some(_)))
            || self.switcher.as_ref().is_some_and(|s| s.open)
            || self.inventory.is_some()
            || self.undo_kept.is_some()
    }
}

#[derive(Clone)]
enum ActionSink {
    Channel(Sender<Action>),
    Callback(Arc<dyn Fn(UiAction) + Send + Sync>),
}

#[derive(Default)]
struct SharedState {
    last: Option<UiAgentSnapshot>,
    pending_snapshot: Option<UiAgentSnapshot>,
    pending_hud: Option<UiHudEvent>,
    pending_hud_scrub: Option<UiHudScrub>,
    pending_toast: Option<UiHudToast>,
    pending_window_overlay: Option<UiWindowOverlayNews>,
    pending_drag_outline: Option<Option<UiDragOutline>>,
    pending_switcher: Option<UiSwitcherState>,
    pending_inventory: Option<Inventory>,
    pending_undo_kept: Option<usize>,
    /// The Desk Switcher's latest view; read on demand, so publishing it wakes nothing.
    switcher: Option<UiSwitcherSnapshot>,
    config_changed: bool,
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// Thread-safe bridge between the main-thread agent pump and the Rune window.
#[derive(Clone)]
pub struct UiBridge {
    actions: ActionSink,
    shared: Arc<Mutex<SharedState>>,
}

impl UiBridge {
    pub(super) fn new(actions: Sender<Action>) -> Self {
        Self {
            actions: ActionSink::Channel(actions),
            shared: Arc::new(Mutex::new(SharedState::default())),
        }
    }

    /// Creates a detached bridge for the out-of-process `--ui-host` child, forwarding `UiAction`
    /// values over IPC instead of an in-process channel.
    #[must_use]
    pub fn detached(send_action: Arc<dyn Fn(UiAction) + Send + Sync>) -> Self {
        Self {
            actions: ActionSink::Callback(send_action),
            shared: Arc::new(Mutex::new(SharedState::default())),
        }
    }

    /// Returns the most recently published agent snapshot, if any.
    #[must_use]
    pub fn last_snapshot(&self) -> Option<UiAgentSnapshot> {
        self.shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .last
            .clone()
    }

    /// Merges a `UiNews` batch received over IPC into this bridge and wakes the UI.
    pub fn push_news(&self, news: UiNews) {
        if news.is_empty() {
            return;
        }
        let waker = {
            let mut shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(snapshot) = news.snapshot {
                shared.last = Some(snapshot.clone());
                shared.pending_snapshot = Some(snapshot);
            }
            if let Some(hud) = news.hud {
                shared.pending_hud = Some(hud);
            }
            if let Some(scrub) = news.hud_scrub {
                shared.pending_hud_scrub = Some(scrub);
            }
            if let Some(toast) = news.toast {
                shared.pending_toast = Some(toast);
            }
            if let Some(overlay) = news.window_overlay {
                shared.pending_window_overlay = Some(overlay);
            }
            if let Some(outline) = news.drag_outline {
                shared.pending_drag_outline = Some(outline);
            }
            if let Some(switcher) = news.switcher {
                shared.pending_switcher = Some(switcher);
            }
            if let Some(inventory) = news.inventory {
                shared.pending_inventory = Some(inventory);
            }
            if let Some(undo_kept) = news.undo_kept {
                shared.pending_undo_kept = Some(undo_kept);
            }
            shared.config_changed |= news.config_changed;
            shared.waker.clone()
        };
        if let Some(waker) = waker {
            waker();
        }
    }

    pub fn set_waker(&self, waker: Arc<dyn Fn() + Send + Sync>) {
        let mut shared = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if shared.pending_snapshot.is_none() {
            shared.pending_snapshot = shared.last.clone();
        }
        let has_news = shared.pending_snapshot.is_some()
            || shared.pending_hud.is_some()
            || shared.pending_hud_scrub.is_some()
            || shared.pending_toast.is_some()
            || shared.pending_window_overlay.is_some()
            || shared.pending_drag_outline.is_some()
            || shared.pending_switcher.is_some()
            || shared.pending_inventory.is_some()
            || shared.pending_undo_kept.is_some()
            || shared.config_changed;
        shared.waker = Some(Arc::clone(&waker));
        drop(shared);
        if has_news {
            waker();
        }
    }

    #[must_use]
    pub fn take_news(&self) -> UiNews {
        let mut shared = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        UiNews {
            snapshot: shared.pending_snapshot.take(),
            hud: shared.pending_hud.take(),
            hud_scrub: shared.pending_hud_scrub.take(),
            toast: shared.pending_toast.take(),
            window_overlay: shared.pending_window_overlay.take(),
            drag_outline: shared.pending_drag_outline.take(),
            switcher: shared.pending_switcher.take(),
            inventory: shared.pending_inventory.take(),
            undo_kept: shared.pending_undo_kept.take(),
            config_changed: std::mem::take(&mut shared.config_changed),
        }
    }

    /// The Desk Switcher's view as of the worker's last command, without asking the worker.
    #[must_use]
    pub fn switcher(&self) -> Option<UiSwitcherSnapshot> {
        self.shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .switcher
            .clone()
    }

    /// The `⌘Tab` switcher's state changed: wakes the UI to draw it.
    pub(super) fn publish_switcher_state(&self, state: UiSwitcherState) {
        let waker = {
            let mut shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            shared.pending_switcher = Some(state);
            shared.waker.clone()
        };
        if let Some(waker) = waker {
            waker();
        }
    }

    pub(super) fn publish_switcher(&self, snapshot: UiSwitcherSnapshot) {
        self.shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .switcher = Some(snapshot);
    }

    pub fn send(&self, action: UiAction) {
        match &self.actions {
            ActionSink::Channel(sender) => drop(sender.send(action.into())),
            ActionSink::Callback(callback) => callback(action),
        }
    }

    pub(super) fn publish_hud(&self, event: UiHudEvent) {
        let waker = {
            let mut shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            shared.pending_hud = Some(event);
            shared.waker.clone()
        };
        if let Some(waker) = waker {
            waker();
        }
    }

    pub(super) fn publish_hud_scrub(&self, scrub: UiHudScrub) {
        let waker = {
            let mut shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            shared.pending_hud_scrub = Some(scrub);
            shared.waker.clone()
        };
        if let Some(waker) = waker {
            waker();
        }
    }

    pub(super) fn publish_toast(&self, toast: UiHudToast) {
        let waker = {
            let mut shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            shared.pending_toast = Some(toast);
            shared.waker.clone()
        };
        if let Some(waker) = waker {
            waker();
        }
    }

    pub(super) fn publish_window_overlay(&self, news: UiWindowOverlayNews) {
        let waker = {
            let mut shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            shared.pending_window_overlay = Some(news);
            shared.waker.clone()
        };
        if let Some(waker) = waker {
            waker();
        }
    }

    pub(super) fn publish_drag_outline(&self, outline: Option<UiDragOutline>) {
        let waker = {
            let mut shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            shared.pending_drag_outline = Some(outline);
            shared.waker.clone()
        };
        if let Some(waker) = waker {
            waker();
        }
    }

    pub(super) fn publish_inventory(&self, inventory: Inventory) {
        let waker = {
            let mut shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            shared.pending_inventory = Some(inventory);
            shared.waker.clone()
        };
        if let Some(waker) = waker {
            waker();
        }
    }

    pub(super) fn publish_undo_kept(&self, kept: usize) {
        let waker = {
            let mut shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            shared.pending_undo_kept = Some(kept);
            shared.waker.clone()
        };
        if let Some(waker) = waker {
            waker();
        }
    }

    pub(super) fn publish(&self, snapshot: UiAgentSnapshot, config_changed: bool) {
        let waker = {
            let mut shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let snapshot_changed = shared.last.as_ref() != Some(&snapshot);
            if !snapshot_changed && !config_changed {
                return;
            }
            if snapshot_changed {
                shared.last = Some(snapshot.clone());
                shared.pending_snapshot = Some(snapshot);
            }
            shared.config_changed |= config_changed;
            shared.waker.clone()
        };
        if let Some(waker) = waker {
            waker();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc::channel,
    };

    use super::*;

    #[test]
    fn deduplicates_identical_snapshots_and_wakes_late_subscriber() {
        let (sender, receiver) = channel();
        let bridge = UiBridge::new(sender);
        let wakes = Arc::new(AtomicUsize::new(0));

        let initial = UiAgentSnapshot {
            accessibility: true,
            automatic: true,
            hud: true,
            launch_at_login: UiLaunchAtLogin::On,
            update: UiUpdateStatus::Idle,
            active_workspaces: vec![WorkspaceId::ONE],
            last_error: None,
            secure_input: None,
            running_shortcuts: None,
            shortcut_workspaces: None,
        };
        bridge.publish(initial.clone(), false);

        let wakes_for_hook = Arc::clone(&wakes);
        bridge.set_waker(Arc::new(move || {
            wakes_for_hook.fetch_add(1, Ordering::SeqCst);
        }));
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        assert_eq!(
            bridge.take_news(),
            UiNews {
                snapshot: Some(initial.clone()),
                hud: None,
                hud_scrub: None,
                toast: None,
                window_overlay: None,
                drag_outline: None,
                switcher: None,
                inventory: None,
                undo_kept: None,
                config_changed: false,
            }
        );

        // Identical snapshot without config change does not wake again.
        bridge.publish(initial.clone(), false);
        assert_eq!(wakes.load(Ordering::SeqCst), 1);

        // Config change wakes even when snapshot is unchanged.
        bridge.publish(initial, true);
        assert_eq!(wakes.load(Ordering::SeqCst), 2);
        assert_eq!(
            bridge.take_news(),
            UiNews {
                snapshot: None,
                hud: None,
                hud_scrub: None,
                toast: None,
                window_overlay: None,
                drag_outline: None,
                switcher: None,
                inventory: None,
                undo_kept: None,
                config_changed: true,
            }
        );

        let hud_event = UiHudEvent {
            workspace: WorkspaceId::ONE,
            kind: UiHudKind::Workspace,
            displays: Vec::new(),
        };
        bridge.publish_hud(hud_event.clone());
        assert_eq!(wakes.load(Ordering::SeqCst), 3);
        assert_eq!(
            bridge.take_news(),
            UiNews {
                snapshot: None,
                hud: Some(hud_event),
                hud_scrub: None,
                toast: None,
                window_overlay: None,
                drag_outline: None,
                switcher: None,
                inventory: None,
                undo_kept: None,
                config_changed: false,
            }
        );
        let toast = UiHudToast::paused("Tiling paused — built-in display");
        bridge.publish_toast(toast.clone());
        assert_eq!(wakes.load(Ordering::SeqCst), 4);
        assert_eq!(
            bridge.take_news(),
            UiNews {
                snapshot: None,
                hud: None,
                hud_scrub: None,
                toast: Some(toast),
                window_overlay: None,
                drag_outline: None,
                switcher: None,
                inventory: None,
                undo_kept: None,
                config_changed: false,
            }
        );

        bridge.send(UiAction::ToggleAutomatic);
        assert_eq!(receiver.try_recv().ok(), Some(Action::ToggleAutomatic));
        bridge.send(UiAction::SetLaunchAtLogin(true));
        assert_eq!(
            receiver.try_recv().ok(),
            Some(Action::SetLaunchAtLogin(true))
        );
        bridge.send(UiAction::OpenSettings);
        assert_eq!(receiver.try_recv().ok(), Some(Action::OpenSettings));
        bridge.send(UiAction::SwitchWorkspace(WorkspaceId::THREE));
        assert_eq!(
            receiver.try_recv().ok(),
            Some(Action::Worker(WorkerAction::SelectWorkspace(
                WorkspaceId::THREE
            )))
        );
        bridge.send(UiAction::Retile);
        assert_eq!(
            receiver.try_recv().ok(),
            Some(Action::Worker(WorkerAction::Retile))
        );

        // The setup tour's plan crosses as its own actions, and its inventory comes back.
        bridge.send(UiAction::PlanSetup);
        assert_eq!(receiver.try_recv().ok(), Some(Action::PlanSetup));
        bridge.send(UiAction::SkipSetup);
        assert_eq!(receiver.try_recv().ok(), Some(Action::SkipSetup));
        bridge.send(UiAction::Arrange(Arrangement::default()));
        assert_eq!(
            receiver.try_recv().ok(),
            Some(Action::Arrange(Arrangement::default()))
        );
        bridge.send(UiAction::UndoArrangement);
        assert_eq!(receiver.try_recv().ok(), Some(Action::UndoArrangement));
        bridge.send(UiAction::Quit);
        assert_eq!(receiver.try_recv().ok(), Some(Action::Quit));
        bridge.publish_inventory(Inventory::default());
        assert_eq!(wakes.load(Ordering::SeqCst), 5);
        assert_eq!(bridge.take_news().inventory, Some(Inventory::default()));
        assert_eq!(bridge.take_news().inventory, None);

        // The window overlay's buttons reach the worker, and its news comes back once.
        let command = WindowOverlayCommand::Snapshot;
        bridge.send(UiAction::WindowOverlay(command.clone()));
        assert_eq!(
            receiver.try_recv().ok(),
            Some(Action::Worker(WorkerAction::WindowOverlay(command)))
        );
        bridge.publish_window_overlay(UiWindowOverlayNews::Hide);
        assert_eq!(wakes.load(Ordering::SeqCst), 6);
        assert_eq!(
            bridge.take_news().window_overlay,
            Some(UiWindowOverlayNews::Hide)
        );
        assert_eq!(bridge.take_news().window_overlay, None);

        let outline = UiDragOutline {
            display_id: "main".into(),
            screen: Rect {
                x: 0,
                y: 0,
                width: 2560,
                height: 1440,
            },
            frame: Rect {
                x: 1280,
                y: 30,
                width: 1280,
                height: 1410,
            },
        };
        bridge.publish_drag_outline(Some(outline.clone()));
        assert_eq!(wakes.load(Ordering::SeqCst), 7);
        assert_eq!(bridge.take_news().drag_outline, Some(Some(outline)));
        assert_eq!(bridge.take_news().drag_outline, None);
        bridge.publish_drag_outline(None);
        assert_eq!(wakes.load(Ordering::SeqCst), 8);
        assert_eq!(bridge.take_news().drag_outline, Some(None));
        assert_eq!(bridge.take_news().drag_outline, None);
    }

    #[test]
    fn encodes_snapshot_as_control_settings_json() {
        let snapshot = UiAgentSnapshot {
            accessibility: true,
            automatic: false,
            hud: false,
            launch_at_login: UiLaunchAtLogin::NeedsApproval,
            update: UiUpdateStatus::Checking,
            active_workspaces: vec![WorkspaceId::THREE, WorkspaceId::named('M').unwrap()],
            last_error: Some("Hotkeys unavailable".into()),
            secure_input: None,
            running_shortcuts: None,
            shortcut_workspaces: None,
        };
        let value = snapshot.to_settings_json();
        assert_eq!(value["accessibility"], true);
        assert_eq!(value["automatic"], false);
        assert_eq!(value["hud"], false);
        assert_eq!(value["launch_at_login"], "requires-approval");
        assert_eq!(value["update"], "checking");
        assert_eq!(value["active_workspaces"], serde_json::json!([3, "M"]));
        assert_eq!(value["last_error"], "Hotkeys unavailable");
    }
}
