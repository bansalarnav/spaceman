use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::{Engine, PhysicalWindowId};

mod deck;
mod display_map;
mod id;
mod lanes;
mod pools;
mod residency;
mod state;
#[cfg(test)]
pub(crate) use deck::PEEK;
pub(crate) use deck::{DeckMode, DeckView, StripWidth};
pub(crate) use display_map::DisplayMap;
pub use id::WorkspaceId;
pub(crate) use residency::{FloatCause, Residency};
pub(crate) use state::{SavedSlot, WorkspaceState};

#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub enum DisplaySelector {
    Main,
    Secondary,
    Preferred(String),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum DisplayTarget {
    Next,
    Prev,
    Selector(DisplaySelector),
}

/// One step along a display's workspaces, in `settings.workspace_order`: `switch next|prev`
/// and `move next|prev` (the Workspace Steps Lab). Steps stop at either end.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum WorkspaceStep {
    Next,
    Prev,
}

impl WorkspaceStep {
    /// Parses `next` or `prev`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "next" => Some(Self::Next),
            "prev" => Some(Self::Prev),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Next => "next",
            Self::Prev => "prev",
        }
    }

    /// The workspace one step from `current` in `ordered`, or `None` past either end or when
    /// `current` is not listed.
    #[must_use]
    pub fn target(self, ordered: &[WorkspaceId], current: WorkspaceId) -> Option<WorkspaceId> {
        let index = ordered.iter().position(|workspace| *workspace == current)?;
        match self {
            Self::Next => ordered.get(index + 1).copied(),
            Self::Prev => index
                .checked_sub(1)
                .and_then(|index| ordered.get(index).copied()),
        }
    }
}

impl DisplaySelector {
    #[must_use]
    pub fn parse(value: &str) -> Self {
        match value {
            "main" => Self::Main,
            "secondary" => Self::Secondary,
            value => Self::Preferred(value.to_owned()),
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Main => "main",
            Self::Secondary => "secondary",
            Self::Preferred(value) => value.as_str(),
        }
    }
}

/// The tile and float a workspace remembers as focused ([`Workspaces::focus_intent`]).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FocusIntent {
    tile: Option<crate::SlotId>,
    float: Option<PhysicalWindowId>,
}

static EMPTY_ENGINE: std::sync::LazyLock<Engine> = std::sync::LazyLock::new(Engine::default);

#[derive(Clone, Debug)]
pub struct Workspaces {
    engines: Box<[Option<Box<Engine>>; WorkspaceId::TOTAL_SLOTS]>,
    /// Indices in `engines` that have been allocated, kept in ascending order.
    allocated: Vec<usize>,
    assignments: Box<[DisplaySelector; WorkspaceId::TOTAL_SLOTS]>,
    /// What each display lane and each physical display shows.
    displays: DisplayMap,
    /// Every managed window that holds no tile: floats (pinned or not) and the Scratchpad.
    residency: residency::WindowTable,
    enabled: HashSet<WorkspaceId>,
    last_focused: Box<[Option<crate::SlotId>; WorkspaceId::TOTAL_SLOTS]>,
    last_focused_float: Box<[Option<PhysicalWindowId>; WorkspaceId::TOTAL_SLOTS]>,
    decks: Box<[DeckMode; WorkspaceId::TOTAL_SLOTS]>,
    /// Scrolling Layout: the first column each workspace last showed.
    strip_scroll: Box<[usize; WorkspaceId::TOTAL_SLOTS]>,
    strip_width: Box<[StripWidth; WorkspaceId::TOTAL_SLOTS]>,
    per_display: bool,
}

impl Default for Workspaces {
    fn default() -> Self {
        Self {
            engines: Box::new(std::array::from_fn(|_| None)),
            allocated: Vec::new(),
            assignments: Box::new(std::array::from_fn(|index| {
                if index < WorkspaceId::COUNT {
                    Self::default_assignment(WorkspaceId::from_index(index))
                } else {
                    DisplaySelector::Secondary
                }
            })),
            displays: DisplayMap::new([
                (DisplaySelector::Main, WorkspaceId::ONE),
                (DisplaySelector::Secondary, WorkspaceId::SIX),
            ]),
            residency: residency::WindowTable::default(),
            enabled: WorkspaceId::numbered().collect(),
            last_focused: Box::new(std::array::from_fn(|_| None)),
            last_focused_float: Box::new(std::array::from_fn(|_| None)),
            decks: Box::new([DeckMode::Split; WorkspaceId::TOTAL_SLOTS]),
            strip_scroll: Box::new([0; WorkspaceId::TOTAL_SLOTS]),
            strip_width: Box::new([StripWidth::Half; WorkspaceId::TOTAL_SLOTS]),
            per_display: false,
        }
    }
}

impl Workspaces {
    #[must_use]
    pub(crate) fn state(&self) -> WorkspaceState {
        // An emptied workspace still keeps a split direction chosen for it (#402).
        let default_layout = crate::layout_tree::LayoutTree::default();
        let workspace_count = (0..WorkspaceId::COUNT)
            .rposition(|index| {
                self.engines[index].as_deref().is_some_and(|engine| {
                    !engine.model().workspace.slots.is_empty() || *engine.layout() != default_layout
                })
            })
            .map_or(WorkspaceId::NUMBERED_COUNT, |index| index + 1)
            .max(WorkspaceId::NUMBERED_COUNT);
        let fullscreen_flags: Vec<bool> = self.decks[..WorkspaceId::COUNT]
            .iter()
            .map(|deck| deck.is_monocle())
            .collect();
        let scrolling_flags: Vec<bool> = self.decks[..WorkspaceId::COUNT]
            .iter()
            .map(|deck| deck.is_strip())
            .collect();
        WorkspaceState {
            active: sorted(
                self.displays
                    .lanes()
                    .filter(|(_, ws)| ws.index() < WorkspaceId::COUNT)
                    .map(|(lane, ws)| (lane.clone(), ws)),
            ),
            previous: sorted(
                self.displays
                    .previous_lanes()
                    .filter(|(_, ws)| ws.index() < WorkspaceId::COUNT)
                    .map(|(lane, ws)| (lane.clone(), ws)),
            ),
            fronts: self.displays.fronts_in_order(),
            axes: Vec::new(),
            layouts: (0..workspace_count)
                .map(|index| {
                    self.engines[index]
                        .as_deref()
                        .map_or_else(|| default_layout.clone(), |e| e.layout().clone())
                })
                .collect(),
            slots: (0..workspace_count)
                .map(|index| {
                    let Some(engine) = self.engines[index].as_deref() else {
                        return Vec::new();
                    };
                    let weights = engine.layout().leaf_weights();
                    engine
                        .model()
                        .workspace
                        .slots
                        .iter()
                        .map(|slot| {
                            SavedSlot::with_weight(
                                slot,
                                weights.get(&slot.id).copied().unwrap_or(1),
                            )
                        })
                        .collect()
                })
                .collect(),
            floating: sorted(
                self.floating_entries()
                    .filter(|(_, ws)| ws.index() < WorkspaceId::COUNT)
                    .map(|(window, workspace)| (window.clone(), workspace)),
            ),
            pinned: sorted(self.residency.hand_pinned().cloned()),
            last_focused: trimmed(&self.last_focused[..WorkspaceId::COUNT], Option::is_some),
            fullscreen_layout: trimmed(&fullscreen_flags, |enabled| *enabled),
            scrolling_layout: trimmed(&scrolling_flags, |enabled| *enabled),
            maximized: Vec::new(),
            display_pools: self.saved_display_pools(),
        }
    }

    pub(crate) fn restore(&mut self, state: WorkspaceState) {
        self.enabled.extend(state.named_workspaces_in_use());
        let WorkspaceState {
            active,
            previous,
            fronts,
            axes,
            layouts,
            slots,
            floating,
            pinned,
            last_focused,
            fullscreen_layout,
            scrolling_layout,
            maximized,
            display_pools,
        } = state;
        for (index, saved) in slots.into_iter().take(WorkspaceId::COUNT).enumerate() {
            let workspace = WorkspaceId::from_index(index);
            for saved in &saved {
                let mut slot = saved.slot();
                if let crate::BindingState::Unresolved { since, .. } = &mut slot.binding {
                    // Reconciliation cycles are process-local, so restart the
                    // bounded settling window when restoring persisted state.
                    *since = 0;
                }
                self.engine_mut(workspace).insert_slot(slot);
            }
            let layout = layouts.get(index).cloned().unwrap_or_else(|| {
                crate::layout_tree::LayoutTree::weighted_flat(
                    axes.get(index).copied().unwrap_or_default(),
                    saved.iter().map(|slot| (slot.id, slot.weight)),
                )
            });
            self.engine_mut(workspace).restore_layout(layout);
        }
        for (selector, workspace) in active {
            if self.assignment(workspace) == &selector {
                self.displays.set_lane(selector, workspace);
            }
        }
        // A lane's previous workspace is what its display showed before, which
        // another selector naming the same display may assign (#401).
        for (selector, workspace) in previous {
            if self.is_enabled(workspace) && self.active_for(&selector) != Some(workspace) {
                self.displays.set_previous(selector, workspace);
            }
        }
        // The saved state does not say why a window floated, so every restored float floats
        // by hand until its first observation settles whether a float rule holds it.
        for (window, workspace) in floating {
            if self.workspace_of(&window).is_none() {
                self.float(window, workspace, FloatCause::Restored);
            }
        }
        for index in 0..WorkspaceId::COUNT {
            let workspace = WorkspaceId::from_index(index);
            let valid_slot = |slots: &[Option<crate::SlotId>]| {
                slots
                    .get(index)
                    .copied()
                    .flatten()
                    .filter(|slot| self.has_slot(workspace, *slot))
            };
            let legacy_maximized = valid_slot(&maximized);
            self.last_focused[index] = legacy_maximized.or_else(|| valid_slot(&last_focused));
            let monocle = fullscreen_layout.get(index).copied().unwrap_or(false)
                || legacy_maximized.is_some();
            let strip = scrolling_layout.get(index).copied().unwrap_or(false);
            self.set_deck(workspace, DeckMode::from_flags(monocle, strip));
        }
        self.restore_display_pools(display_pools);
        self.displays.restore_fronts(fronts);
        for window in pinned {
            let _: bool = self.pin(window);
        }
    }

    #[must_use]
    pub fn default_assignment(workspace: WorkspaceId) -> DisplaySelector {
        match workspace.number() {
            Some(number) if number >= 6 => DisplaySelector::Secondary,
            _ => DisplaySelector::Main,
        }
    }

    #[must_use]
    pub fn assignment(&self, workspace: WorkspaceId) -> &DisplaySelector {
        &self.assignments[workspace.index()]
    }

    pub fn enable(&mut self, workspace: WorkspaceId) {
        self.enabled.insert(workspace);
    }

    /// Disables every named workspace keep rejects that nothing refers to any
    /// more: no window, no display history, no Fullscreen Layout (#424).
    pub(crate) fn retain_named(&mut self, keep: impl Fn(WorkspaceId) -> bool) {
        let mut in_use = HashSet::new();
        for (_, ws) in self.displays.lanes() {
            if ws.letter().is_some() {
                in_use.insert(ws);
            }
        }
        for (_, ws) in self.displays.previous_lanes() {
            if ws.letter().is_some() {
                in_use.insert(ws);
            }
        }
        for (_, ws) in self.floating_entries() {
            if ws.letter().is_some() {
                in_use.insert(ws);
            }
        }
        for index in WorkspaceId::NUMBERED_COUNT..WorkspaceId::COUNT {
            let ws = WorkspaceId::from_index(index);
            if self.last_focused[index].is_some()
                || self.decks[index].is_monocle()
                || self.engines[index]
                    .as_deref()
                    .is_some_and(|e| !e.model().workspace.slots.is_empty())
            {
                in_use.insert(ws);
            }
        }
        self.enabled.retain(|workspace| {
            workspace.letter().is_none() || keep(*workspace) || in_use.contains(workspace)
        });
    }

    #[must_use]
    pub fn is_enabled(&self, workspace: WorkspaceId) -> bool {
        self.enabled.contains(&workspace)
    }

    #[must_use]
    pub fn engine(&self, workspace: WorkspaceId) -> &Engine {
        self.engines[workspace.index()]
            .as_deref()
            .unwrap_or(&EMPTY_ENGINE)
    }

    pub fn engine_mut(&mut self, workspace: WorkspaceId) -> &mut Engine {
        let idx = workspace.index();
        if self.engines[idx].is_none() {
            self.engines[idx] = Some(Box::new(Engine::default()));
            if let Err(pos) = self.allocated.binary_search(&idx) {
                self.allocated.insert(pos, idx);
            }
        }
        self.engines[idx]
            .as_deref_mut()
            .unwrap_or_else(|| unreachable!("engine was just initialized"))
    }

    pub fn move_window(
        &mut self,
        window: &PhysicalWindowId,
        target: WorkspaceId,
    ) -> Option<WorkspaceId> {
        self.move_window_with(
            window,
            target,
            crate::config::LayoutMode::Columns,
            crate::Rect::default(),
            crate::Rect::default(),
        )
    }

    pub(crate) fn move_window_with(
        &mut self,
        window: &PhysicalWindowId,
        target: WorkspaceId,
        mode: crate::config::LayoutMode,
        source_output: crate::Rect,
        target_output: crate::Rect,
    ) -> Option<WorkspaceId> {
        let source = self.workspace_of(window)?;
        let source_index = source.index();
        let target_index = target.index();
        if source_index == target_index {
            return None;
        }
        let anchor = match mode {
            crate::config::LayoutMode::Dwindle => self.last_focused[target_index],
            crate::config::LayoutMode::Columns => None,
        };
        let slot = self
            .engine_mut(source)
            .take_slot_with(window, mode, source_output)?;
        self.engine_mut(target)
            .insert_slot_with(slot, mode, target_output, anchor);
        self.prune_intents(source);
        Some(source)
    }

    #[must_use]
    pub fn workspace_of(&self, window: &PhysicalWindowId) -> Option<WorkspaceId> {
        self.allocated
            .iter()
            .copied()
            .find(|&idx| {
                self.engines[idx]
                    .as_deref()
                    .is_some_and(|engine| engine.contains_identity_window(window))
            })
            .map(WorkspaceId::from_index)
    }

    #[must_use]
    pub(crate) fn workspace_of_any(&self, window: &PhysicalWindowId) -> Option<WorkspaceId> {
        self.workspace_of(window)
            .or_else(|| self.floating_workspace_of(window))
    }

    #[must_use]
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn has_windows(&self, workspace: WorkspaceId) -> bool {
        !self.engine(workspace).model().workspace.slots.is_empty()
            || self.floating_entries().any(|(_, owner)| owner == workspace)
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn allocated_workspaces(&self) -> impl Iterator<Item = WorkspaceId> + '_ {
        self.allocated.iter().copied().map(WorkspaceId::from_index)
    }

    /// The workspace's tiles in stable tile order, then its floats in a stable
    /// (app instance, window id) order so callers can walk them predictably.
    pub(crate) fn windows(&self, workspace: WorkspaceId) -> Vec<PhysicalWindowId> {
        let mut floats: Vec<_> = self
            .floating_entries()
            .filter(|(_, owner)| *owner == workspace)
            .map(|(window, _)| window.clone())
            .collect();
        floats.sort();
        let mut windows = self.engine(workspace).bound_windows();
        windows.extend(floats);
        windows
    }

    pub(crate) fn app_instances(
        &self,
        workspace: WorkspaceId,
    ) -> impl Iterator<Item = &crate::AppInstanceId> {
        self.engine(workspace)
            .model()
            .workspace
            .slots
            .iter()
            .map(|slot| &slot.identity_window().app)
    }

    pub(crate) fn app_owns_tiled_windows(&self, app: &crate::AppInstanceId) -> bool {
        self.allocated.iter().copied().any(|idx| {
            self.engines[idx]
                .as_deref()
                .is_some_and(|engine| engine.contains_app(app))
        })
    }

    pub(crate) fn app_owns_windows(&self, app: &crate::AppInstanceId) -> bool {
        self.app_owns_tiled_windows(app)
            || self
                .floating_entries()
                .any(|(window, _)| &window.app == app)
    }

    pub(crate) fn forget_app_with(
        &mut self,
        workspace: WorkspaceId,
        app: &crate::AppInstanceId,
        mode: crate::config::LayoutMode,
        output: crate::Rect,
    ) -> bool {
        if self.engines[workspace.index()].is_none() {
            return false;
        }
        let removed = self
            .engine_mut(workspace)
            .forget_app_with(app, mode, output);
        if removed {
            self.prune_intents(workspace);
        }
        removed
    }

    /// The one enabled workspace holding the app's windows, tiled or floating;
    /// none when they are spread over several. A pinned window shows on every
    /// workspace, so its home workspace does not count (#465).
    #[must_use]
    pub fn workspace_for_app(&self, app: &crate::AppInstanceId) -> Option<WorkspaceId> {
        self.workspace_for_live_app(app, |_| true)
    }

    /// [`Self::workspace_for_app`] counting only windows `alive` keeps. A bound
    /// window the window server no longer lists is closed and must not pull a
    /// switch to its workspace (#516); an unresolved slot counts only while at
    /// least one of its candidates is still alive (or it has none to check).
    #[must_use]
    pub fn workspace_for_live_app(
        &self,
        app: &crate::AppInstanceId,
        alive: impl Fn(&PhysicalWindowId) -> bool,
    ) -> Option<WorkspaceId> {
        let mut found: Option<WorkspaceId> = None;
        for &idx in &self.allocated {
            let workspace = WorkspaceId::from_index(idx);
            if !self.is_enabled(workspace) {
                continue;
            }
            let Some(engine) = self.engines[idx].as_deref() else {
                continue;
            };
            if !engine.contains_app(app) {
                continue;
            }
            let has_live_tile = engine.model().workspace.slots.iter().any(|slot| {
                slot.belongs_to(app)
                    && match &slot.binding {
                        crate::BindingState::Bound(window) => alive(window),
                        crate::BindingState::Unresolved { candidates, .. } => {
                            candidates.is_empty() || candidates.iter().any(&alive)
                        }
                    }
            });
            if has_live_tile {
                if let Some(prev) = found {
                    if prev != workspace {
                        return None;
                    }
                } else {
                    found = Some(workspace);
                }
            }
        }
        for (window, owner) in self.floating_entries() {
            if &window.app == app
                && self.is_enabled(owner)
                && !self.is_pinned(window)
                && alive(window)
            {
                if let Some(prev) = found {
                    if prev != owner {
                        return None;
                    }
                } else {
                    found = Some(owner);
                }
            }
        }
        found
    }

    /// Candidate evidence is reserved, not owned: only reconciliation may bind
    /// it. More than one reserving workspace means adoption must be deferred.
    pub(crate) fn replacement_workspaces<'a>(
        &'a self,
        window: &'a PhysicalWindowId,
    ) -> impl Iterator<Item = WorkspaceId> + 'a {
        self.allocated.iter().copied().filter_map(move |idx| {
            let engine = self.engines[idx].as_deref()?;
            if !engine.has_unresolved() {
                return None;
            }
            engine
                .model()
                .workspace
                .slots
                .iter()
                .any(|slot| {
                    matches!(&slot.binding, crate::BindingState::Unresolved { candidates, .. }
                    if candidates.contains(window))
                })
                .then(|| WorkspaceId::from_index(idx))
        })
    }

    pub fn forget_window(&mut self, workspace: WorkspaceId, window: &PhysicalWindowId) {
        self.forget_window_with(
            workspace,
            window,
            crate::config::LayoutMode::Columns,
            crate::Rect::default(),
        );
    }

    pub(crate) fn forget_window_with(
        &mut self,
        workspace: WorkspaceId,
        window: &PhysicalWindowId,
        mode: crate::config::LayoutMode,
        output: crate::Rect,
    ) {
        self.engine_mut(workspace)
            .take_slot_with(window, mode, output);
        self.prune_intents(workspace);
    }

    /// Remember `window` as the workspace's focused tile or float. Focusing a
    /// float records it without overwriting the remembered tile (#138, #240).
    pub(crate) fn remember_focus(&mut self, workspace: WorkspaceId, window: &PhysicalWindowId) {
        if let Some(slot) = self.engine(workspace).slot_for_window(window) {
            self.last_focused[workspace.index()] = Some(slot);
            self.last_focused_float[workspace.index()] = None;
        } else if self.floating_workspace_of(window) == Some(workspace) {
            self.last_focused_float[workspace.index()] = Some(window.clone());
        }
    }

    /// The tile and float `workspace` remembers as focused, for
    /// [`Self::restore_focus_intent`] to put back when a switch that changed them fails.
    pub(crate) fn focus_intent(&self, workspace: WorkspaceId) -> FocusIntent {
        FocusIntent {
            tile: self.last_focused[workspace.index()],
            float: self.last_focused_float[workspace.index()].clone(),
        }
    }

    pub(crate) fn restore_focus_intent(&mut self, workspace: WorkspaceId, intent: FocusIntent) {
        self.last_focused[workspace.index()] = intent.tile;
        self.last_focused_float[workspace.index()] = intent.float;
    }

    pub(crate) const fn last_focused_tile(&self, workspace: WorkspaceId) -> Option<crate::SlotId> {
        self.last_focused[workspace.index()]
    }

    pub(crate) fn restore_last_focused_tile(
        &mut self,
        workspace: WorkspaceId,
        slot: Option<crate::SlotId>,
    ) {
        self.last_focused[workspace.index()] = slot.filter(|&slot| self.has_slot(workspace, slot));
    }

    /// Remember `window`, focused while `workspace` shows where it sits. A pin
    /// from another workspace (its home hidden or elsewhere) counts as that
    /// workspace's focused float, so coming back refocuses it (#676). The
    /// caller has resolved the workspace the window shows on.
    pub(crate) fn remember_shown_focus(
        &mut self,
        workspace: WorkspaceId,
        window: &PhysicalWindowId,
    ) {
        if self.is_pinned(window) && self.floating_workspace_of(window) != Some(workspace) {
            self.last_focused_float[workspace.index()] = Some(window.clone());
        } else {
            self.remember_focus(workspace, window);
        }
    }

    /// The workspace's most recently focused floating window, if it still
    /// belongs to `workspace` or is a pin (which may show on any workspace of
    /// its display; callers check where it is).
    pub(crate) fn preferred_float_focus(&self, workspace: WorkspaceId) -> Option<PhysicalWindowId> {
        self.last_focused_float[workspace.index()]
            .as_ref()
            .filter(|window| {
                self.floating_workspace_of(window) == Some(workspace) || self.is_pinned(window)
            })
            .cloned()
    }

    pub(crate) fn preferred_focus(&self, workspace: WorkspaceId) -> Option<PhysicalWindowId> {
        let slot = self.last_focused[workspace.index()]?;
        self.engine(workspace)
            .model()
            .slot(slot)?
            .bound_window()
            .cloned()
    }

    /// How the workspace shows its tiles.
    pub(crate) fn deck(&self, workspace: WorkspaceId) -> DeckMode {
        self.decks[workspace.index()]
    }

    /// An empty workspace always shows its (nonexistent) tiles split, so the
    /// next window to arrive starts in the ordinary layout.
    pub(crate) fn set_deck(&mut self, workspace: WorkspaceId, deck: DeckMode) {
        let empty = self.engine(workspace).model().workspace.slots.is_empty();
        self.decks[workspace.index()] = if empty { DeckMode::Split } else { deck };
    }

    pub(crate) fn strip_width(&self, workspace: WorkspaceId) -> StripWidth {
        self.strip_width[workspace.index()]
    }

    pub(crate) fn set_strip_width(&mut self, workspace: WorkspaceId, width: StripWidth) {
        self.strip_width[workspace.index()] = width;
    }

    pub(crate) fn strip_scroll(&self, workspace: WorkspaceId) -> usize {
        self.strip_scroll[workspace.index()]
    }

    pub(crate) fn set_strip_scroll(&mut self, workspace: WorkspaceId, first: usize) {
        self.strip_scroll[workspace.index()] = first;
    }

    pub(crate) fn prune_intents(&mut self, workspace: WorkspaceId) {
        let index = workspace.index();
        self.last_focused[index] =
            self.last_focused[index].filter(|slot| self.has_slot(workspace, *slot));
        self.set_deck(workspace, self.decks[index]);
    }

    pub(super) fn has_slot(&self, workspace: WorkspaceId, slot: crate::SlotId) -> bool {
        self.engine(workspace).has_slot(slot)
    }

    pub(crate) fn inactive_windows_except(
        &self,
        visible: &HashSet<WorkspaceId>,
    ) -> Vec<(WorkspaceId, PhysicalWindowId)> {
        let mut floats_by_ws: std::collections::HashMap<WorkspaceId, Vec<PhysicalWindowId>> =
            std::collections::HashMap::new();
        for (window, owner) in self.floating_entries() {
            if self.is_enabled(owner) && !visible.contains(&owner) {
                floats_by_ws.entry(owner).or_default().push(window.clone());
            }
        }
        let mut result = Vec::new();
        for workspace in WorkspaceId::all_slots() {
            if !self.is_enabled(workspace) || visible.contains(&workspace) {
                continue;
            }
            if let Some(engine) = self.engines[workspace.index()].as_deref() {
                result.extend(
                    engine
                        .bound_windows()
                        .into_iter()
                        .map(|window| (workspace, window)),
                );
            }
            if let Some(mut floats) = floats_by_ws.remove(&workspace) {
                floats.sort();
                result.extend(floats.into_iter().map(|window| (workspace, window)));
            }
        }
        result
    }
}

fn sorted<T: Ord>(items: impl IntoIterator<Item = T>) -> Vec<T> {
    let mut items: Vec<_> = items.into_iter().collect();
    items.sort();
    items
}

fn trimmed<T: Clone>(items: &[T], keep: impl Fn(&T) -> bool) -> Vec<T> {
    let length = items.iter().rposition(keep).map_or(0, |index| index + 1);
    items[..length].to_vec()
}

#[cfg(test)]
mod tests;
