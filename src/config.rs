use std::collections::HashSet;

use serde::Deserialize;

mod choices;
mod disposition;
mod labs;
mod paths;
mod write;
pub use choices::{
    HudPosition, HudStyle, LayoutMode, MenuBarIcon, MouseFollowsFocus, RouteWindows, UpdateChannel,
};
pub use disposition::{DispositionPatch, Management};
use labs::RawLabs;
pub use labs::{LabFeature, LabsConfig};
use paths::parse_path;
#[cfg(target_os = "macos")]
pub(crate) use paths::seed_first_run_config;
#[cfg(test)]
pub(crate) use paths::{FIRST_RUN_STATE_MARKERS, seed_first_run_config_at};
pub use paths::{
    PAUSED_AFTER_SKIP_FILE, application_support_path, clear_paused_after_skip,
    clear_paused_after_skip_at, config_path, load_path, managed_display_env, modified, now,
    paused_after_skip, paused_after_skip_at, record_paused_after_skip, record_paused_after_skip_at,
};
pub use write::{
    ConfigLock, lock_config, resolve_write_target, save_workspace_monitor_at, write_config_atomic,
};

use crate::{
    DisplaySelector, ObservedWindow, WorkspaceId, Workspaces,
    shortcuts::{RawShortcuts, Shortcuts},
    spacing::{Spacing, SpacingKey, check_outer},
    swipe::{Fingers, SwipeThreshold},
};

#[derive(Clone, Copy, Debug)]
struct AppSettings {
    hud: bool,
    hud_style: HudStyle,
    hud_position: HudPosition,
    layout: LayoutMode,
    update_channel: UpdateChannel,
    mouse_follows_focus: MouseFollowsFocus,
    trackpad_swipe: bool,
    trackpad_swipe_fingers: Fingers,
    trackpad_swipe_threshold: SwipeThreshold,
    trackpad_swipe_suppress_scroll: bool,
    menu_bar_icon: MenuBarIcon,
    pause_on_builtin_display: bool,
    per_display_workspaces: bool,
    spacing: Spacing,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            hud: true,
            hud_style: HudStyle::default(),
            hud_position: HudPosition::default(),
            layout: LayoutMode::default(),
            update_channel: UpdateChannel::default(),
            mouse_follows_focus: MouseFollowsFocus::default(),
            trackpad_swipe: true,
            trackpad_swipe_fingers: Fingers::default(),
            trackpad_swipe_threshold: SwipeThreshold::default(),
            trackpad_swipe_suppress_scroll: true,
            menu_bar_icon: MenuBarIcon::default(),
            pause_on_builtin_display: false,
            per_display_workspaces: false,
            spacing: Spacing::default(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Config {
    settings: AppSettings,
    labs: LabsConfig,
    rules: Vec<WindowRule>,
    workspace_monitors: Vec<(WorkspaceId, DisplaySelector)>,
    workspace_launches: Vec<(WorkspaceId, String)>,
    workspace_order: Vec<WorkspaceId>,
    shortcuts: Shortcuts,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowDisposition {
    Managed,
    /// Native size, owned by one workspace: parks and restores with it.
    Floating,
    /// Floating, and shown on every workspace of its display: never parked by a switch.
    Pinned,
    /// Tiled even when the window looks like a dialog or non-resizable panel.
    Tiled,
    Route(WorkspaceId),
    /// Never tiled, owned, moved, or parked. For windows whose applications
    /// insist on managing them themselves.
    Ignored,
}

#[derive(Clone, Debug)]
struct WindowRule {
    matcher: WindowMatcher,
    action: WindowDisposition,
    /// `windows = "all"`: a `route` rule that routes every new window of its app.
    every_window: bool,
}

#[derive(Clone, Debug)]
struct WindowMatcher {
    bundle_id: Option<String>,
    title: Option<String>,
    /// Lowercased; matched case-insensitively against the live title, in memory only.
    title_contains: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    version: u32,
    #[serde(default)]
    settings: RawSettings,
    #[serde(default)]
    labs: RawLabs,
    #[serde(default)]
    rules: Vec<RawWindowRule>,
    #[serde(default)]
    workspaces: Vec<RawWorkspace>,
    #[serde(default)]
    shortcuts: RawShortcuts,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSettings {
    #[serde(default = "default_hud")]
    hud: bool,
    #[serde(default)]
    hud_style: HudStyle,
    #[serde(default)]
    hud_position: HudPosition,
    #[serde(default)]
    layout: LayoutMode,
    #[serde(default)]
    update_channel: UpdateChannel,
    #[serde(default)]
    mouse_follows_focus: MouseFollowsFocus,
    #[serde(default = "default_trackpad_swipe")]
    trackpad_swipe: bool,
    #[serde(default)]
    trackpad_swipe_fingers: Option<i64>,
    #[serde(default)]
    trackpad_swipe_threshold: Option<i64>,
    #[serde(default = "default_trackpad_swipe_suppress_scroll")]
    trackpad_swipe_suppress_scroll: bool,
    #[serde(default)]
    menu_bar_icon: MenuBarIcon,
    #[serde(default)]
    pause_on_builtin_display: bool,
    #[serde(default)]
    per_display_workspaces: bool,
    #[serde(default)]
    single_window_max_width: i64,
    #[serde(default)]
    single_window_max_height: i64,
    #[serde(default)]
    workspace_order: Vec<WorkspaceId>,
    #[serde(default)]
    gaps: RawGaps,
}

impl Default for RawSettings {
    fn default() -> Self {
        Self {
            hud: true,
            hud_style: HudStyle::default(),
            hud_position: HudPosition::default(),
            layout: LayoutMode::default(),
            update_channel: UpdateChannel::default(),
            mouse_follows_focus: MouseFollowsFocus::default(),
            trackpad_swipe: true,
            trackpad_swipe_fingers: None,
            trackpad_swipe_threshold: None,
            trackpad_swipe_suppress_scroll: true,
            menu_bar_icon: MenuBarIcon::default(),
            pause_on_builtin_display: false,
            per_display_workspaces: false,
            single_window_max_width: 0,
            single_window_max_height: 0,
            workspace_order: Vec::new(),
            gaps: RawGaps::default(),
        }
    }
}

/// `[settings.gaps]`, read wide so out-of-range values get a clear message.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawGaps {
    inner: Option<i64>,
    outer: Option<i64>,
    top: Option<i64>,
    bottom: Option<i64>,
    left: Option<i64>,
    right: Option<i64>,
}

impl RawSettings {
    fn spacing(&self) -> Result<Spacing, String> {
        let gaps = &self.gaps;
        let outer = gaps.outer.map(check_outer).transpose()?;
        let mut spacing = Spacing::default();
        for (key, value) in [
            (SpacingKey::Inner, gaps.inner),
            (SpacingKey::Top, gaps.top),
            (SpacingKey::Bottom, gaps.bottom),
            (SpacingKey::Left, gaps.left),
            (SpacingKey::Right, gaps.right),
            (
                SpacingKey::SingleWindowMaxWidth,
                Some(self.single_window_max_width),
            ),
            (
                SpacingKey::SingleWindowMaxHeight,
                Some(self.single_window_max_height),
            ),
        ] {
            let value = match value {
                Some(value) => key.check(value)?,
                None => key.fallback(outer),
            };
            key.set(&mut spacing, value);
        }
        Ok(spacing)
    }

    fn swipe_fingers(&self, legacy_four_finger_swipe: bool) -> Result<Fingers, String> {
        match self.trackpad_swipe_fingers {
            Some(value) => Fingers::check(value),
            None if legacy_four_finger_swipe => Ok(Fingers::Four),
            None => Ok(Fingers::Three),
        }
    }

    fn swipe_threshold(&self) -> Result<SwipeThreshold, String> {
        self.trackpad_swipe_threshold
            .map(SwipeThreshold::check)
            .transpose()
            .map(Option::unwrap_or_default)
    }
}

const fn default_hud() -> bool {
    true
}

const fn default_trackpad_swipe() -> bool {
    true
}

const fn default_trackpad_swipe_suppress_scroll() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWindowRule {
    bundle_id: Option<String>,
    title: Option<String>,
    title_contains: Option<String>,
    action: String,
    workspace: Option<WorkspaceId>,
    windows: Option<RouteWindows>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWorkspace {
    workspace: WorkspaceId,
    monitor: Option<String>,
    launch: Option<String>,
}

/// Checks that `bundle_id` is a safe reverse-DNS macOS bundle identifier.
pub fn validate_bundle_id(bundle_id: &str) -> Result<(), String> {
    if bundle_id.trim().is_empty() {
        return Err("cannot be empty".into());
    }
    let valid = bundle_id.len() <= 255
        && bundle_id
            .bytes()
            .next()
            .is_some_and(|first| first.is_ascii_alphanumeric())
        && bundle_id.contains('.')
        && bundle_id.split('.').all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        });
    if !valid {
        return Err(format!(
            "must be a valid bundle identifier (for example \"com.apple.mail\"), got {bundle_id:?}"
        ));
    }
    Ok(())
}

impl Config {
    #[must_use]
    #[cfg(test)]
    pub fn has_rules(&self) -> bool {
        !self.rules.is_empty()
    }

    pub fn parse(source: &str) -> Result<Self, String> {
        let raw: RawConfig = toml::from_str(source).map_err(|error| error.to_string())?;
        if raw.version != 1 {
            return Err(format!(
                "unsupported config version {}; expected 1",
                raw.version
            ));
        }
        let mut rules = Vec::with_capacity(raw.rules.len());
        for rule in raw.rules {
            if rule.bundle_id.is_none() && rule.title.is_none() && rule.title_contains.is_none() {
                return Err("window rule must contain at least one matcher".into());
            }
            if rule.title_contains.as_deref().is_some_and(str::is_empty) {
                return Err("title_contains cannot be empty".into());
            }
            let action = match (rule.action.as_str(), rule.workspace) {
                ("float", None) => WindowDisposition::Floating,
                ("pin", None) => WindowDisposition::Pinned,
                ("ignore", None) => WindowDisposition::Ignored,
                ("tile", None) => WindowDisposition::Tiled,
                ("route", Some(workspace)) => WindowDisposition::Route(workspace),
                ("float", Some(_)) => return Err("float rule cannot specify workspace".into()),
                ("pin", Some(_)) => return Err("pin rule cannot specify workspace".into()),
                ("ignore", Some(_)) => return Err("ignore rule cannot specify workspace".into()),
                ("tile", Some(_)) => return Err("tile rule cannot specify workspace".into()),
                ("route", None) => return Err("route rule requires workspace".into()),
                (action, _) => return Err(format!("unknown window rule action {action:?}")),
            };
            if rule.windows.is_some() && !matches!(action, WindowDisposition::Route(_)) {
                return Err(format!("{} rule cannot specify windows", rule.action));
            }
            rules.push(WindowRule {
                matcher: WindowMatcher {
                    bundle_id: rule.bundle_id,
                    title: rule.title,
                    title_contains: rule.title_contains.map(|value| value.to_lowercase()),
                },
                action,
                every_window: rule.windows == Some(RouteWindows::All),
            });
        }
        let mut seen_workspaces = HashSet::with_capacity(raw.workspaces.len());
        let mut workspace_monitors = Vec::with_capacity(raw.workspaces.len());
        let mut workspace_launches = Vec::new();
        for workspace in raw.workspaces {
            let id = workspace.workspace;
            if !seen_workspaces.insert(id) {
                return Err(format!("workspace {id} is configured more than once"));
            }
            if workspace.monitor.is_none() && workspace.launch.is_none() {
                return Err(format!("workspace {id} must specify monitor or launch"));
            }
            if let Some(monitor) = workspace.monitor {
                if monitor.trim().is_empty() {
                    return Err(format!("workspace {id} monitor cannot be empty"));
                }
                workspace_monitors.push((id, DisplaySelector::parse(&monitor)));
            }
            if let Some(launch) = workspace.launch {
                validate_bundle_id(&launch)
                    .map_err(|reason| format!("workspace {id} launch {reason}"))?;
                workspace_launches.push((id, launch));
            }
        }
        for (index, workspace) in raw.settings.workspace_order.iter().enumerate() {
            if raw.settings.workspace_order[..index].contains(workspace) {
                return Err(format!(
                    "workspace {workspace} appears more than once in settings.workspace_order"
                ));
            }
        }
        let mut shortcuts = raw.shortcuts.parse()?;
        shortcuts.scratchpad = raw.labs.scratchpad;
        Ok(Self {
            settings: AppSettings {
                hud: raw.settings.hud,
                hud_style: raw.settings.hud_style,
                hud_position: raw.settings.hud_position,
                layout: raw.settings.layout,
                update_channel: raw.settings.update_channel,
                mouse_follows_focus: raw.settings.mouse_follows_focus,
                trackpad_swipe: raw.settings.trackpad_swipe,
                trackpad_swipe_fingers: raw.settings.swipe_fingers(raw.labs.four_finger_swipe)?,
                trackpad_swipe_threshold: raw.settings.swipe_threshold()?,
                trackpad_swipe_suppress_scroll: raw.settings.trackpad_swipe_suppress_scroll,
                menu_bar_icon: raw.settings.menu_bar_icon,
                pause_on_builtin_display: raw.settings.pause_on_builtin_display,
                per_display_workspaces: raw.settings.per_display_workspaces,
                spacing: raw.settings.spacing()?,
            },
            labs: raw.labs.into(),
            rules,
            workspace_monitors,
            workspace_launches,
            workspace_order: raw.settings.workspace_order,
            shortcuts,
        })
    }

    /// The `[shortcuts]` table: user bindings and whether built-in shortcuts stay.
    #[must_use]
    pub const fn shortcuts(&self) -> &Shortcuts {
        &self.shortcuts
    }

    /// The `[labs]` switches: experimental features, all off by default.
    #[must_use]
    pub const fn labs(&self) -> LabsConfig {
        self.labs
    }

    #[must_use]
    pub const fn hud(&self) -> bool {
        self.settings.hud
    }

    #[must_use]
    pub const fn hud_style(&self) -> HudStyle {
        self.settings.hud_style
    }

    #[must_use]
    pub const fn hud_position(&self) -> HudPosition {
        self.settings.hud_position
    }

    #[must_use]
    pub const fn layout(&self) -> LayoutMode {
        self.settings.layout
    }

    #[must_use]
    pub const fn update_channel(&self) -> UpdateChannel {
        self.settings.update_channel
    }

    #[must_use]
    pub const fn mouse_follows_focus(&self) -> MouseFollowsFocus {
        self.settings.mouse_follows_focus
    }

    /// Whether a horizontal trackpad swipe steps through workspaces: `settings.trackpad_swipe`
    /// (default: `true`); off leaves the gesture to macOS alone.
    #[must_use]
    pub const fn trackpad_swipe(&self) -> bool {
        self.settings.trackpad_swipe
    }

    /// How far a horizontal workspace swipe must travel across the trackpad (`3..=40%`,
    /// default `15%`), for both three- and four-finger swipes:
    /// `settings.trackpad_swipe_threshold`.
    #[must_use]
    pub const fn trackpad_swipe_threshold(&self) -> SwipeThreshold {
        self.settings.trackpad_swipe_threshold
    }

    /// Whether Spaceman drops application `ScrollWheel` events (including inertial
    /// momentum) belonging to recognized workspace swipes while tiling:
    /// `settings.trackpad_swipe_suppress_scroll` (default: `true`).
    #[must_use]
    pub const fn trackpad_swipe_suppress_scroll(&self) -> bool {
        self.settings.trackpad_swipe_suppress_scroll
    }

    /// How the menu bar icon looks: `settings.menu_bar_icon` (default: [`MenuBarIcon::Full`]).
    #[must_use]
    pub const fn menu_bar_icon(&self) -> MenuBarIcon {
        self.settings.menu_bar_icon
    }

    #[must_use]
    pub const fn pause_on_builtin_display(&self) -> bool {
        self.settings.pause_on_builtin_display
    }

    /// Whether each connected display gets its own independent workspaces `1–10`
    /// (`settings.per_display_workspaces`, default: `false`).
    #[must_use]
    pub const fn per_display_workspaces(&self) -> bool {
        self.settings.per_display_workspaces
    }

    /// How many fingers the workspace swipe takes: `settings.trackpad_swipe_fingers`
    /// (default: three; legacy `[labs] four_finger_swipe = true` still resolves to four
    /// when `trackpad_swipe_fingers` is unset). Swipes with the other count are left to macOS.
    #[must_use]
    pub const fn swipe_fingers(&self) -> Fingers {
        self.settings.trackpad_swipe_fingers
    }

    /// `settings.workspace_order`: workspaces the HUD, menu bar and swipes list first, in order.
    #[must_use]
    pub fn workspace_order(&self) -> &[WorkspaceId] {
        &self.workspace_order
    }

    /// Every workspace in listing order: `settings.workspace_order`, then the rest by number,
    /// then A-Z. Only the order workspaces are listed in; identities and hotkeys don't change.
    pub fn ordered_workspaces(&self) -> impl Iterator<Item = WorkspaceId> + '_ {
        self.workspace_order
            .iter()
            .copied()
            .chain(WorkspaceId::all().filter(|workspace| !self.workspace_order.contains(workspace)))
    }

    /// Gaps between tiles, outer screen padding and the lone-window width/height caps.
    #[must_use]
    pub const fn spacing(&self) -> Spacing {
        self.settings.spacing
    }

    pub fn load() -> Result<Self, String> {
        let path = config_path().ok_or("HOME is unavailable")?;
        match std::fs::read_to_string(&path) {
            Ok(source) => parse_path(&path, &source),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(format!("failed to read {}: {error}", path.display())),
        }
    }

    fn matching_rule(&self, bundle_id: &str, window: &ObservedWindow) -> Option<&WindowRule> {
        self.rules
            .iter()
            .find(|rule| rule.matcher.matches(bundle_id, window))
    }

    /// How `window` is handled: the first matching user rule, else the built-in default
    /// ([`crate::defaults`]), else managed.
    #[must_use]
    pub fn disposition(&self, bundle_id: &str, window: &ObservedWindow) -> WindowDisposition {
        self.matching_rule(bundle_id, window).map_or_else(
            || crate::defaults::disposition(bundle_id),
            |rule| rule.action,
        )
    }

    /// What the rules and built-in defaults say about `window`: the first matching user rule
    /// over the built-in default. Callers add the window's traits with
    /// [`DispositionPatch::over`].
    #[must_use]
    pub fn patch(&self, bundle_id: &str, window: &ObservedWindow) -> DispositionPatch {
        let rule = self
            .matching_rule(bundle_id, window)
            .map_or(DispositionPatch::NONE, |rule| rule.action.into());
        rule.over(crate::defaults::patch(bundle_id))
    }

    /// Whether the `route` rule matching `window` routes it even when its app already has a
    /// window: a title-matched route, or one with `windows = "all"`. A bundle-level route
    /// otherwise takes only an app's first window.
    #[must_use]
    pub fn routes_every_window(&self, bundle_id: &str, window: &ObservedWindow) -> bool {
        self.matching_rule(bundle_id, window).is_some_and(|rule| {
            matches!(rule.action, WindowDisposition::Route(_))
                && (rule.matcher.matches_titles() || rule.every_window)
        })
    }

    /// Whether `window` matched a title-specific `route` rule rather than a bundle-level one.
    #[must_use]
    pub fn matches_title_route(&self, bundle_id: &str, window: &ObservedWindow) -> bool {
        self.matching_rule(bundle_id, window).is_some_and(|rule| {
            matches!(rule.action, WindowDisposition::Route(_)) && rule.matcher.matches_titles()
        })
    }

    #[must_use]
    pub fn has_bundle_route(&self, bundle_id: &str) -> bool {
        self.rules
            .iter()
            .find(|rule| {
                !rule.matcher.matches_titles()
                    && rule
                        .matcher
                        .bundle_id
                        .as_deref()
                        .is_some_and(|value| value == bundle_id)
            })
            .is_some_and(|rule| matches!(rule.action, WindowDisposition::Route(_)))
    }

    pub fn configure_workspaces(&self, workspaces: &mut Workspaces) {
        self.configure_workspaces_with(workspaces, |_, _, _| false);
    }

    /// Applies the named workspaces and display assignments. keeps_front says
    /// whether a workspace is shown and its old and new selectors name the one
    /// connected display showing it, so it stays in front when only its
    /// selector changes.
    pub(crate) fn configure_workspaces_with(
        &self,
        workspaces: &mut Workspaces,
        keeps_front: impl Fn(WorkspaceId, &DisplaySelector, &DisplaySelector) -> bool,
    ) {
        workspaces.set_per_display(self.settings.per_display_workspaces);
        let named: HashSet<_> = self.named_workspaces().collect();
        workspaces.retain_named(|workspace| named.contains(&workspace));
        for workspace in named {
            workspaces.enable(workspace);
        }
        for workspace in WorkspaceId::all() {
            if !workspaces.is_enabled(workspace) {
                continue;
            }
            if self.settings.per_display_workspaces && workspace.number().is_some() {
                // In per-display mode, pool 0 owns Main's 1..=10; extra pools own other displays'.
                continue;
            }
            let target = self
                .workspace_monitors
                .iter()
                .find(|(id, _)| *id == workspace)
                .map_or_else(
                    || Workspaces::default_assignment(workspace),
                    |(_, selector)| selector.clone(),
                );
            workspaces.set_assignment_with(workspace, target, &keeps_front);
        }
    }

    /// The macOS application bundle identifier configured to launch when switching to
    /// `workspace` while it has no open windows (`[[workspaces]] launch = "..."`).
    #[must_use]
    pub fn workspace_launch(&self, workspace: WorkspaceId) -> Option<&str> {
        let workspace = workspace.canonical();
        self.workspace_launches
            .iter()
            .find(|(existing, _)| *existing == workspace)
            .map(|(_, bundle_id)| bundle_id.as_str())
    }

    pub fn set_workspace_monitor(&mut self, workspace: WorkspaceId, selector: DisplaySelector) {
        let should_clear = selector == Workspaces::default_assignment(workspace)
            && (workspace.number().is_some()
                || self.has_workspace_route(workspace)
                || self.workspace_launch(workspace).is_some());
        if should_clear {
            self.workspace_monitors
                .retain(|(existing, _)| *existing != workspace);
            return;
        }
        if let Some((_, existing)) = self
            .workspace_monitors
            .iter_mut()
            .find(|(existing, _)| *existing == workspace)
        {
            *existing = selector;
        } else {
            self.workspace_monitors.push((workspace, selector));
        }
    }

    fn has_workspace_route(&self, workspace: WorkspaceId) -> bool {
        self.rules
            .iter()
            .any(|rule| rule.action == WindowDisposition::Route(workspace))
    }

    pub fn named_workspaces(&self) -> impl Iterator<Item = WorkspaceId> + '_ {
        self.workspace_monitors
            .iter()
            .map(|(workspace, _)| *workspace)
            .chain(
                self.workspace_launches
                    .iter()
                    .map(|(workspace, _)| *workspace)
                    .filter(|workspace| {
                        !self
                            .workspace_monitors
                            .iter()
                            .any(|(existing, _)| existing == workspace)
                    }),
            )
            .chain(self.rules.iter().filter_map(|rule| match rule.action {
                WindowDisposition::Route(workspace) => Some(workspace),
                _ => None,
            }))
            .filter(|workspace| workspace.letter().is_some())
    }
}

impl WindowMatcher {
    fn matches(&self, bundle_id: &str, window: &ObservedWindow) -> bool {
        self.bundle_id
            .as_deref()
            .is_none_or(|value| value == bundle_id)
            && self
                .title
                .as_deref()
                .is_none_or(|value| window.title.as_deref() == Some(value))
            && self.title_contains.as_deref().is_none_or(|needle| {
                window
                    .title
                    .as_deref()
                    .is_some_and(|title| title.to_lowercase().contains(needle))
            })
    }

    /// Whether this matcher looks at window titles, so it covers only some of an app's windows.
    const fn matches_titles(&self) -> bool {
        self.title.is_some() || self.title_contains.is_some()
    }
}

#[cfg(test)]
mod tests;
