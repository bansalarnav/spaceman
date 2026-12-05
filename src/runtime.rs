mod edits;
mod index;
mod space_snapshot;
use index::{EngineIndex, placements_for_indexed};
pub(crate) use space_snapshot::EngineSpaceSnapshot;

use crate::{
    Model, NativeObservation, PhysicalWindowId, Placement, Reconciliation, ReconciliationEvidence,
    Settings, Slot, config::LayoutMode, layout_tree::LayoutTree,
};

/// Each window's known minimum `(width, height)`, learned from size refusals.
pub(crate) type WindowMinimums = std::collections::HashMap<PhysicalWindowId, (i32, i32)>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CycleTicket {
    pub cycle: u64,
    pub revision: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StaleCycle {
    pub ticket: CycleTicket,
    pub current_revision: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Engine {
    model: Model,
    index: EngineIndex,
    layout: LayoutTree,
    // Only the requested layout above is persisted. The fit is shared by
    // placement, navigation and HUD previews until its inputs change.
    fit: Option<DisplayFit>,
    placements_cache: Option<(Settings, Vec<Placement>)>,
    insertion_focus: Option<crate::SlotId>,
    /// Slots in the order they last had focus, most recent first, kept only in
    /// memory. A native tab keeps its slot, so it keeps its place here.
    focus_order: Vec<crate::SlotId>,
    evidence: ReconciliationEvidence,
    recalled_tiles:
        std::collections::HashMap<PhysicalWindowId, crate::window_memory::RememberedTile>,
    known_bundles: std::collections::HashMap<crate::AppInstanceId, String>,
    revision: u64,
    next_cycle: u64,
    pending: Option<CycleTicket>,
}

/// An engine's layout before an edit ([`Engine::layout_snapshot`]).
#[derive(Clone, Debug)]
pub(crate) struct LayoutSnapshot {
    layout: LayoutTree,
    fit: Option<DisplayFit>,
}

#[derive(Clone, Debug)]
struct DisplayFit {
    output: crate::Rect,
    minimums: std::collections::HashMap<crate::SlotId, (i32, i32)>,
    tree: Option<LayoutTree>,
}

impl Engine {
    pub fn invalidate(&mut self) {
        self.pending = None;
        self.placements_cache = None;
        self.revision = self.revision.saturating_add(1);
    }

    pub fn begin_cycle(&mut self) -> CycleTicket {
        self.next_cycle = self.next_cycle.saturating_add(1);
        let ticket = CycleTicket {
            cycle: self.next_cycle,
            revision: self.revision,
        };
        self.pending = Some(ticket);
        ticket
    }

    pub fn accept(
        &mut self,
        ticket: CycleTicket,
        observation: &NativeObservation,
        settings: &Settings,
    ) -> Result<Reconciliation, StaleCycle> {
        let (placements, decisions) = self.accept_parts(ticket, observation, settings)?;
        Ok(Reconciliation {
            model: self.model.clone(),
            placements,
            decisions,
        })
    }

    /// Like [`Self::accept`], returning only the new placements and decisions
    /// without cloning the entire [`Model`] for callers that inspect
    /// [`Self::model`] directly.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn accept_parts(
        &mut self,
        ticket: CycleTicket,
        observation: &NativeObservation,
        settings: &Settings,
    ) -> Result<(Vec<Placement>, Vec<crate::Decision>), StaleCycle> {
        if self.pending != Some(ticket) || observation.cycle != ticket.cycle {
            return Err(StaleCycle {
                ticket,
                current_revision: self.revision,
            });
        }
        self.pending = None;

        if self.try_accept_steady_state(observation) {
            self.evidence.non_tab_windows.clear();
            let placements = if let Some((cached_settings, cached)) = &self.placements_cache
                && cached_settings == settings
            {
                cached.clone()
            } else {
                let computed = placements_for_indexed(
                    self.display_layout(),
                    &self.model,
                    &self.index,
                    settings,
                );
                self.evidence.previous_placements.clear();
                self.evidence
                    .previous_placements
                    .extend(computed.iter().map(|p| (p.slot, p.frame)));
                self.placements_cache = Some((settings.clone(), computed.clone()));
                computed
            };
            return Ok((placements, Vec::new()));
        }

        let decisions = crate::reconcile::reconcile_in_place(
            &mut self.model,
            observation,
            &self.evidence,
            settings,
        );
        self.rebuild_index();
        self.evidence.non_tab_windows.clear();
        let recalled_tiles = std::mem::take(&mut self.recalled_tiles);
        let mut known_bundles = std::mem::take(&mut self.known_bundles);
        if !recalled_tiles.is_empty() {
            for app in &observation.applications {
                if let crate::AppObservation::Complete { app, .. } = app {
                    known_bundles.insert(app.id.clone(), app.bundle_id.clone());
                }
            }
        }
        let slot_recalled: std::collections::HashMap<
            crate::SlotId,
            &crate::window_memory::RememberedTile,
        > = if recalled_tiles.is_empty() {
            std::collections::HashMap::new()
        } else {
            self.model
                .workspace
                .slots
                .iter()
                .filter_map(|slot| {
                    let window = slot.bound_window()?;
                    Some((slot.id, recalled_tiles.get(window)?))
                })
                .collect()
        };
        let slot_bundles: std::collections::HashMap<crate::SlotId, &str> =
            if slot_recalled.is_empty() {
                std::collections::HashMap::new()
            } else {
                self.model
                    .workspace
                    .slots
                    .iter()
                    .filter_map(|slot| {
                        let bundle = known_bundles.get(&slot.identity_window().app)?;
                        Some((slot.id, bundle.as_str()))
                    })
                    .collect()
            };
        let shown = self.fit.as_ref().and_then(|fit| fit.tree.as_ref());
        if self.layout.sync_shown_with_recalled(
            self.layout.root_axis(),
            &self.model.workspace.slots,
            self.insertion_focus,
            settings.layout,
            settings.canvas(),
            shown,
            &slot_recalled,
            &slot_bundles,
        ) {
            self.fit = None;
            self.insertion_focus = self
                .insertion_focus
                .filter(|id| self.index.slot_to_idx.contains_key(id));
        }
        let placements =
            placements_for_indexed(self.display_layout(), &self.model, &self.index, settings);
        self.evidence
            .record_parts(observation, &self.model.workspace.slots, &placements);
        self.placements_cache = Some((settings.clone(), placements.clone()));
        self.prune_focus_order();
        Ok((placements, decisions))
    }

    fn try_accept_steady_state(&mut self, observation: &NativeObservation) -> bool {
        if observation.mouse_down
            || self.index.unresolved_count != 0
            || !self.recalled_tiles.is_empty()
        {
            return false;
        }
        let slot_len = self.model.workspace.slots.len();
        for app_obs in &observation.applications {
            let crate::AppObservation::Complete { app, windows, .. } = app_obs else {
                return false;
            };
            let expected = self
                .index
                .app_bound_counts
                .get(&app.id)
                .copied()
                .unwrap_or(0);
            if windows.is_empty() && expected == 0 {
                continue;
            }
            let epoch = self.index.next_epoch(slot_len);
            let mut matched = 0usize;
            for window in windows {
                let Some(&idx) = self.index.window_to_idx.get(&window.id) else {
                    return false;
                };
                if self.model.workspace.slots[idx].identity_window().app != app.id {
                    return false;
                }
                if self.index.seen_gen[idx] != epoch {
                    self.index.seen_gen[idx] = epoch;
                    matched += 1;
                }
            }
            if matched != expected {
                return false;
            }
        }
        // All applications matched steady state: update continuity and any
        // changed observed frames in place without re-hashing unchanged frames.
        for app_obs in &observation.applications {
            if let crate::AppObservation::Complete {
                app,
                focused,
                windows,
            } = app_obs
            {
                if let Some(focused) = focused {
                    if let Some(entry) = self.model.continuity.get_mut(&app.id) {
                        if entry.previous_focused.as_ref() != Some(focused) {
                            entry.previous_focused = Some(focused.clone());
                        }
                    } else {
                        self.model.continuity.insert(
                            app.id.clone(),
                            crate::model::AppContinuity {
                                previous_focused: Some(focused.clone()),
                            },
                        );
                    }
                }
                for window in windows {
                    if let Some(&idx) = self.index.window_to_idx.get(&window.id)
                        && self.index.last_observed_frames[idx] != Some(window.frame)
                    {
                        self.index.last_observed_frames[idx] = Some(window.frame);
                        let slot_id = self.model.workspace.slots[idx].id;
                        self.evidence.previous_frames.insert(slot_id, window.frame);
                    }
                }
            }
        }
        true
    }

    pub(super) fn rebuild_index(&mut self) {
        self.index.rebuild(&self.model.workspace.slots);
        self.placements_cache = None;
    }

    #[must_use]
    pub(crate) fn contains_identity_window(&self, window: &PhysicalWindowId) -> bool {
        if self.index.window_to_idx.contains_key(window) {
            return true;
        }
        self.index.unresolved_count > 0
            && self
                .model
                .workspace
                .slots
                .iter()
                .any(|slot| slot.identity_window() == window)
    }

    #[must_use]
    pub(crate) fn contains_app(&self, app: &crate::AppInstanceId) -> bool {
        self.index.app_bound_counts.contains_key(app)
            || (self.index.unresolved_count > 0
                && self
                    .model
                    .workspace
                    .slots
                    .iter()
                    .any(|slot| slot.belongs_to(app)))
    }

    #[must_use]
    pub(crate) const fn has_unresolved(&self) -> bool {
        self.index.unresolved_count > 0
    }

    #[must_use]
    pub(crate) fn has_slot(&self, slot: crate::SlotId) -> bool {
        self.index.slot_to_idx.contains_key(&slot)
    }

    #[must_use]
    pub const fn model(&self) -> &Model {
        &self.model
    }

    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    #[must_use]
    pub fn bound_windows(&self) -> Vec<PhysicalWindowId> {
        self.layout
            .slots()
            .into_iter()
            .filter_map(|id| {
                let &idx = self.index.slot_to_idx.get(&id)?;
                self.model.workspace.slots[idx].bound_window().cloned()
            })
            .collect()
    }

    #[must_use]
    pub fn placements(&self, settings: &Settings) -> Vec<Placement> {
        if let Some((cached_settings, cached)) = &self.placements_cache
            && cached_settings == settings
        {
            return cached.clone();
        }
        placements_for_indexed(self.display_layout(), &self.model, &self.index, settings)
    }

    /// Whether this workspace's reconciliation would bind the app's focused window to its
    /// one missing tile as a native-tab replacement
    /// ([`crate::reconcile::replaces_native_tab`]).
    pub(crate) fn replaces_native_tab(
        &self,
        settings: &Settings,
        windows: &[crate::ObservedWindow],
        unbound: &[PhysicalWindowId],
        focused: Option<&PhysicalWindowId>,
    ) -> bool {
        crate::reconcile::replaces_native_tab(
            &self.model,
            &self.evidence,
            settings,
            windows,
            unbound,
            focused,
        )
    }

    /// Whether `candidate` sits at one of its app's tiles here mid native-tab handoff
    /// ([`crate::reconcile::native_tab_handoff_pending`]).
    pub(crate) fn native_tab_handoff_pending(
        &self,
        settings: &Settings,
        candidate: &crate::ObservedWindow,
        windows: &[crate::ObservedWindow],
    ) -> bool {
        crate::reconcile::native_tab_handoff_pending(
            &self.model,
            &self.evidence,
            settings,
            candidate,
            windows,
        )
    }

    /// The bound window of the tile `candidate` sits at mid native-tab handoff
    /// ([`crate::reconcile::native_tab_handoff_target`]).
    pub(crate) fn native_tab_handoff_target(
        &self,
        settings: &Settings,
        candidate: &crate::ObservedWindow,
        windows: &[crate::ObservedWindow],
    ) -> Option<PhysicalWindowId> {
        crate::reconcile::native_tab_handoff_target(
            &self.model,
            &self.evidence,
            settings,
            candidate,
            windows,
        )
    }

    pub(crate) fn set_non_tab_windows(
        &mut self,
        windows: std::collections::HashSet<PhysicalWindowId>,
    ) {
        self.evidence.non_tab_windows = windows;
    }

    pub(crate) fn set_recalled_tiles(
        &mut self,
        tiles: std::collections::HashMap<PhysicalWindowId, crate::window_memory::RememberedTile>,
        bundles: std::collections::HashMap<crate::AppInstanceId, String>,
    ) {
        self.recalled_tiles = tiles;
        self.known_bundles = bundles;
    }

    pub(crate) fn record_placement_target(&mut self, slot: crate::SlotId, frame: crate::Rect) {
        self.evidence.previous_placements.insert(slot, frame);
    }

    /// Remember `frame` as where the slot's window was last seen, as a cycle would.
    pub(crate) fn record_observed_frame(&mut self, slot: crate::SlotId, frame: crate::Rect) {
        if let Some(&idx) = self.index.slot_to_idx.get(&slot) {
            self.index.last_observed_frames[idx] = Some(frame);
        }
        self.evidence.previous_frames.insert(slot, frame);
    }

    #[cfg(test)]
    pub(crate) fn take_slot(&mut self, window: &PhysicalWindowId) -> Option<Slot> {
        self.take_slot_with(window, LayoutMode::Columns, crate::Rect::default())
    }

    pub(crate) fn take_all_slots(&mut self, mode: LayoutMode, output: crate::Rect) -> Vec<Slot> {
        if self.model.workspace.slots.is_empty() {
            return Vec::new();
        }
        let slots = std::mem::take(&mut self.model.workspace.slots);
        self.rebuild_index();
        self.model.continuity.clear();
        self.evidence.previous_placements.clear();
        self.evidence.previous_frames.clear();
        self.sync_layout(None, mode, output);
        self.invalidate_layout();
        slots
    }

    pub(crate) fn take_slot_with(
        &mut self,
        window: &PhysicalWindowId,
        mode: LayoutMode,
        output: crate::Rect,
    ) -> Option<Slot> {
        let index = *self.index.window_to_idx.get(window)?;
        let slot = self.model.workspace.slots.remove(index);
        self.rebuild_index();
        if !self.contains_app(&window.app) {
            self.model.continuity.remove(&window.app);
        }
        self.sync_layout(None, mode, output);
        self.evidence.previous_placements.remove(&slot.id);
        self.evidence.previous_frames.remove(&slot.id);
        self.invalidate_layout();
        Some(slot)
    }

    /// Remove every slot, bound or unresolved, whose identity belongs to `app`.
    pub(crate) fn forget_app_with(
        &mut self,
        app: &crate::AppInstanceId,
        mode: LayoutMode,
        output: crate::Rect,
    ) -> bool {
        let before = self.model.workspace.slots.len();
        self.model
            .workspace
            .slots
            .retain(|slot| !slot.belongs_to(app));
        self.model.continuity.remove(app);
        if self.model.workspace.slots.len() == before {
            return false;
        }
        self.rebuild_index();
        let slot_to_idx = &self.index.slot_to_idx;
        self.evidence
            .previous_placements
            .retain(|id, _| slot_to_idx.contains_key(id));
        self.evidence
            .previous_frames
            .retain(|id, _| slot_to_idx.contains_key(id));
        self.sync_layout(None, mode, output);
        self.invalidate_layout();
        true
    }

    pub(crate) fn insert_slot(&mut self, slot: Slot) {
        self.insert_slot_with(slot, LayoutMode::Columns, crate::Rect::default(), None);
    }

    pub(crate) fn insert_slot_with(
        &mut self,
        slot: Slot,
        mode: LayoutMode,
        output: crate::Rect,
        anchor: Option<crate::SlotId>,
    ) {
        self.insert_recalled_slot_with(
            slot,
            mode,
            output,
            anchor,
            None,
            &std::collections::HashMap::new(),
        );
    }

    pub(crate) fn insert_recalled_slot_with(
        &mut self,
        mut slot: Slot,
        mode: LayoutMode,
        output: crate::Rect,
        anchor: Option<crate::SlotId>,
        recalled: Option<&crate::window_memory::RememberedTile>,
        slot_bundles: &std::collections::HashMap<crate::SlotId, &str>,
    ) {
        if self.index.slot_to_idx.contains_key(&slot.id) {
            slot.id = crate::SlotId(self.model.next_slot_id);
        }
        self.model.next_slot_id = self.model.next_slot_id.max(slot.id.0.saturating_add(1));
        let slot_id = slot.id;
        // A tile arriving here has not had focus here, whatever its ID ranked before.
        self.focus_order.retain(|&id| id != slot_id);
        self.model.workspace.slots.push(slot);
        self.rebuild_index();
        if let Some(tile) = recalled
            && self.layout.insert_remembered(slot_id, tile, slot_bundles)
        {
            self.fit = None;
        } else {
            self.sync_layout(anchor, mode, output);
        }
        self.invalidate_layout();
    }

    /// The slot a newly adopted window is inserted next to.
    pub(crate) const fn insertion_focus(&self) -> Option<crate::SlotId> {
        self.insertion_focus
    }

    pub(crate) fn remember_insertion_focus(&mut self, window: &PhysicalWindowId) {
        self.insertion_focus = self.slot_for_window(window);
        if let Some(slot) = self.insertion_focus {
            self.focus_order.retain(|&id| id != slot);
            self.focus_order.insert(0, slot);
        }
        self.prune_focus_order();
    }

    /// Drops closed or moved-out tiles, so an ID reused later starts unranked.
    fn prune_focus_order(&mut self) {
        let slot_to_idx = &self.index.slot_to_idx;
        self.focus_order.retain(|id| slot_to_idx.contains_key(id));
    }

    /// How recently `window`'s tile had focus: 0 for the most recent, None for
    /// a tile not focused since Spaceman started (or not on this workspace).
    #[must_use]
    pub(crate) fn focus_recency(&self, window: &PhysicalWindowId) -> Option<usize> {
        let slot = self.slot_for_window(window)?;
        self.focus_order.iter().position(|&id| id == slot)
    }

    fn display_layout(&self) -> &LayoutTree {
        self.fit
            .as_ref()
            .and_then(|fit| fit.tree.as_ref())
            .unwrap_or(&self.layout)
    }

    /// Re-evaluate even without a new refusal: a removed sibling or a larger
    /// display can make the original split usable again.
    fn slot_minimums(
        &self,
        settings: &Settings,
        minimums: &std::collections::HashMap<PhysicalWindowId, (i32, i32)>,
    ) -> std::collections::HashMap<crate::SlotId, (i32, i32)> {
        if minimums.is_empty() {
            return std::collections::HashMap::new();
        }
        // Every cell gives one whole gap to the space around its window.
        let gap = settings.spacing.inner;
        self.model
            .workspace
            .slots
            .iter()
            .filter_map(|slot| {
                let (width, height) = *minimums.get(slot.bound_window()?)?;
                Some((slot.id, (width + gap, height + gap)))
            })
            .collect()
    }

    /// Compute placements for a candidate layout tree (including any temporary
    /// minimum-size fit) without mutating the committed workspace layout.
    pub(crate) fn placements_for_tree(
        &self,
        layout: &LayoutTree,
        settings: &Settings,
        minimums: &std::collections::HashMap<PhysicalWindowId, (i32, i32)>,
    ) -> Vec<Placement> {
        let slots = self.slot_minimums(settings, minimums);
        let fitted = (!slots.is_empty())
            .then(|| layout.fitted(settings.canvas(), &slots))
            .flatten();
        placements_for_indexed(
            fitted.as_ref().unwrap_or(layout),
            &self.model,
            &self.index,
            settings,
        )
    }

    /// The requested layout and the fit on display, to make an edit again from the same start.
    pub(crate) fn layout_snapshot(&self) -> LayoutSnapshot {
        LayoutSnapshot {
            layout: self.layout.clone(),
            fit: self.fit.clone(),
        }
    }

    /// Put back a [`Self::layout_snapshot`]; slots and bindings are untouched.
    pub(crate) fn restore_layout_snapshot(&mut self, snapshot: LayoutSnapshot) {
        self.layout = snapshot.layout;
        self.fit = snapshot.fit;
        self.placements_cache = None;
        self.invalidate();
    }

    /// Commit an already-edited layout tree as the workspace's requested layout.
    pub(crate) fn commit_layout_tree(&mut self, layout: LayoutTree) {
        self.layout = layout;
        self.commit_layout();
    }

    pub(crate) fn fit_minimums(
        &mut self,
        settings: &Settings,
        minimums: &std::collections::HashMap<PhysicalWindowId, (i32, i32)>,
    ) -> bool {
        let output = settings.canvas();
        let slots = self.slot_minimums(settings, minimums);
        if slots.is_empty() {
            let changed = self.fit.take().is_some_and(|fit| fit.tree.is_some());
            if changed {
                self.placements_cache = None;
            }
            return changed;
        }
        if self
            .fit
            .as_ref()
            .is_some_and(|fit| fit.output == output && fit.minimums == slots)
        {
            return false;
        }
        let tree = self.layout.fitted(output, &slots);
        let changed = self.fit.as_ref().and_then(|fit| fit.tree.as_ref()) != tree.as_ref();
        self.fit = Some(DisplayFit {
            output,
            minimums: slots,
            tree,
        });
        if changed {
            self.placements_cache = None;
        }
        changed
    }

    pub(crate) fn layout(&self) -> &LayoutTree {
        &self.layout
    }

    pub(crate) fn root_axis(&self) -> crate::Axis {
        self.display_layout().root_axis()
    }

    /// Each tile's slot, window and frame in `output`, in layout order.
    pub(crate) fn preview_placements(&self, output: crate::Rect) -> Vec<Placement> {
        placements_for_indexed(
            self.display_layout(),
            &self.model,
            &self.index,
            &Settings::for_output(output),
        )
    }

    pub(crate) fn preview(&self, output: crate::Rect) -> Vec<crate::Rect> {
        self.display_layout()
            .placements(output)
            .into_iter()
            .map(|(_, frame)| frame)
            .collect()
    }

    pub(crate) fn restore_layout(&mut self, mut layout: LayoutTree) {
        layout.sync(layout.root_axis(), &self.model.workspace.slots);
        self.layout = layout;
        self.commit_layout();
    }

    /// Hands `from`'s slot (its id, weight and place) to `to`: the window a tab
    /// group shows once the tab `from` was is moved out of it.
    pub(crate) fn rebind_window(&mut self, from: &PhysicalWindowId, to: &PhysicalWindowId) -> bool {
        let Some(&idx) = self.index.window_to_idx.get(from) else {
            return false;
        };
        self.model.workspace.slots[idx].binding = crate::BindingState::Bound(to.clone());
        self.rebuild_index();
        self.invalidate_layout();
        true
    }

    /// Where `window`'s tile here was last asked to go and last seen.
    pub(crate) fn known_frames(&self, window: &PhysicalWindowId) -> Vec<crate::Rect> {
        let Some(slot) = self.slot_for_window(window) else {
            return Vec::new();
        };
        [
            self.evidence.previous_placements.get(&slot),
            self.evidence.previous_frames.get(&slot),
        ]
        .into_iter()
        .flatten()
        .copied()
        .collect()
    }

    pub(crate) fn slot_for_window(&self, window: &PhysicalWindowId) -> Option<crate::SlotId> {
        self.index
            .window_to_idx
            .get(window)
            .map(|&idx| self.model.workspace.slots[idx].id)
    }

    fn invalidate_layout(&mut self) {
        self.fit = None;
        self.placements_cache = None;
        self.insertion_focus = self
            .insertion_focus
            .filter(|id| self.index.slot_to_idx.contains_key(id));
        self.prune_focus_order();
        self.invalidate();
    }

    fn commit_layout(&mut self) {
        self.invalidate_layout();
    }

    /// Bring the layout's leaves in step with the model's slots after one was
    /// added or removed. The layout alone holds the split axis and weights.
    fn sync_layout(
        &mut self,
        anchor: Option<crate::SlotId>,
        mode: LayoutMode,
        output: crate::Rect,
    ) {
        let shown = self.fit.as_ref().and_then(|fit| fit.tree.as_ref());
        self.layout.sync_shown(
            self.layout.root_axis(),
            &self.model.workspace.slots,
            anchor,
            mode,
            output,
            shown,
        );
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        AppInstanceId, AppObservation, NativeObservation, ObservedApplication, ObservedWindow,
        PhysicalWindowId, Rect,
    };

    use super::*;

    fn slot(id: u64) -> Slot {
        Slot {
            id: crate::SlotId(id),
            binding: crate::BindingState::Bound(PhysicalWindowId {
                app: AppInstanceId {
                    pid: 1,
                    launched_at: 1,
                },
                window_id: id as u32,
            }),
        }
    }

    #[test]
    fn new_window_joins_the_focused_nested_split() {
        let mut engine = Engine::default();
        for i in 1..=3 {
            engine.insert_slot(slot(i));
        }
        let windows = engine.bound_windows();
        assert!(engine.move_window_relative(&windows[0], &windows[1], crate::Direction::Up));
        engine.remember_insertion_focus(&windows[0]);
        let ticket = engine.begin_cycle();
        let columns = settings().with_layout(LayoutMode::Columns);
        engine
            .accept(ticket, &observation(ticket.cycle, 4), &columns)
            .unwrap();
        let output = crate::Rect {
            width: 1200,
            height: 800,
            ..crate::Rect::default()
        };
        let tiles = engine.layout.placements(output);
        assert_eq!(
            tiles.iter().map(|(s, _)| s.0).collect::<Vec<_>>(),
            [1, 4, 2, 3]
        );
        assert_eq!(tiles[0].1.width, 600);
        assert_eq!(tiles[1].1.width, 600);
        assert_eq!(
            tiles[3].1,
            crate::Rect {
                x: 600,
                width: 600,
                ..output
            }
        );
    }

    #[test]
    fn focus_recency_orders_tiles_and_ignores_floats() {
        let mut engine = Engine::default();
        for i in 1..=3 {
            engine.insert_slot(slot(i));
        }
        let windows = engine.bound_windows();
        assert_eq!(engine.focus_recency(&windows[1]), None);
        engine.remember_insertion_focus(&windows[2]);
        engine.remember_insertion_focus(&windows[1]);
        engine.remember_insertion_focus(&windows[0]);
        let float = PhysicalWindowId {
            app: AppInstanceId {
                pid: 9,
                launched_at: 1,
            },
            window_id: 99,
        };
        engine.remember_insertion_focus(&float);
        assert_eq!(engine.focus_recency(&windows[0]), Some(0));
        assert_eq!(engine.focus_recency(&windows[1]), Some(1));
        assert_eq!(engine.focus_recency(&windows[2]), Some(2));
        engine.remember_insertion_focus(&windows[2]);
        assert_eq!(engine.focus_recency(&windows[2]), Some(0));
        assert_eq!(engine.focus_recency(&windows[0]), Some(1));
    }

    #[test]
    fn a_reused_slot_id_starts_unranked() {
        let mut engine = Engine::default();
        for i in 1..=2 {
            engine.insert_slot(slot(i));
        }
        let windows = engine.bound_windows();
        engine.remember_insertion_focus(&windows[1]);
        engine.remember_insertion_focus(&windows[0]);
        assert_eq!(engine.focus_recency(&windows[1]), Some(1));
        assert!(engine.take_slot(&windows[1]).is_some());

        // A tile moved in from another workspace keeps its ID, here the closed tile's.
        let arriving = Slot {
            id: crate::SlotId(2),
            binding: crate::BindingState::Bound(PhysicalWindowId {
                app: AppInstanceId {
                    pid: 7,
                    launched_at: 1,
                },
                window_id: 70,
            }),
        };
        let window = arriving.bound_window().cloned().unwrap();
        engine.insert_slot(arriving);
        assert_eq!(engine.slot_for_window(&window), Some(crate::SlotId(2)));
        assert_eq!(engine.focus_recency(&window), None);
        assert_eq!(engine.focus_recency(&windows[0]), Some(0));
    }

    #[test]
    fn dwindle_splits_the_focused_tile_along_its_longer_side() {
        let mut engine = Engine::default();
        for i in 1..=3 {
            engine.insert_slot(slot(i));
        }
        let windows = engine.bound_windows();
        assert!(engine.move_window_relative(&windows[0], &windows[1], crate::Direction::Up));
        engine.remember_insertion_focus(&windows[0]);
        let output = crate::Rect {
            width: 1200,
            height: 800,
            ..crate::Rect::default()
        };
        let ticket = engine.begin_cycle();
        engine
            .accept(
                ticket,
                &observation(ticket.cycle, 4),
                &Settings::for_output(output),
            )
            .unwrap();
        // Tile 1 was 600x400 (wider than tall), so window 4 splits it horizontally.
        let tiles = engine.layout.placements(output);
        assert_eq!(
            tiles.iter().map(|(s, _)| s.0).collect::<Vec<_>>(),
            [1, 4, 2, 3]
        );
        assert_eq!(
            tiles[0].1,
            crate::Rect {
                x: 0,
                y: 0,
                width: 300,
                height: 400,
            }
        );
        assert_eq!(
            tiles[1].1,
            crate::Rect {
                x: 300,
                y: 0,
                width: 300,
                height: 400,
            }
        );
    }

    #[test]
    fn structural_layout_edits_commit_axis_and_slot_weights() {
        let mut engine = Engine::default();
        let slots = [slot(1), slot(2), slot(3)];
        let windows = slots
            .iter()
            .map(|slot| slot.bound_window().unwrap().clone())
            .collect::<Vec<_>>();
        for slot in slots {
            engine.insert_slot(slot);
        }
        let output = Rect {
            width: 1000,
            height: 800,
            ..Rect::default()
        };
        assert!(engine.resize_focused_tile(
            &windows[0],
            crate::ResizeDirection::Grow,
            50,
            &Settings::for_output(output),
            &WindowMinimums::new(),
        ));
        assert!(engine.create_implicit_split(&windows[1], crate::Direction::Up));
        assert_eq!(engine.layout().root_axis(), crate::Axis::Vertical);
        assert_eq!(engine.layout().weight(crate::SlotId(2)), Some(1));

        assert!(engine.move_window_relative(&windows[2], &windows[0], crate::Direction::Right));
        assert_eq!(engine.layout().weight(crate::SlotId(3)), Some(1));
    }

    #[test]
    fn implicit_split_returns_false_when_saved_shape_is_unchanged() {
        let output = Rect {
            width: 1000,
            height: 800,
            ..Rect::default()
        };
        for mode in [LayoutMode::Columns, LayoutMode::Dwindle] {
            let mut engine = Engine::default();
            engine.insert_slot_with(slot(1), mode, output, None);
            engine.insert_slot_with(slot(2), mode, output, Some(crate::SlotId(1)));
            let windows = engine.bound_windows();
            let before = engine.layout().clone();
            let revision = engine.revision();

            assert!(!engine.create_implicit_split(&windows[0], crate::Direction::Left));
            assert!(!engine.create_implicit_split(&windows[1], crate::Direction::Right));
            assert_eq!(engine.layout(), &before);
            assert_eq!(engine.revision(), revision);

            // Reversing the pair or re-orienting vertically changes the shape.
            assert!(engine.create_implicit_split(&windows[0], crate::Direction::Up));
            assert_eq!(engine.layout().root_axis(), crate::Axis::Vertical);
        }
    }

    fn observation(cycle: u64, window_id: u32) -> NativeObservation {
        let app = AppInstanceId {
            pid: 10,
            launched_at: 1,
        };
        let window = PhysicalWindowId {
            app: app.clone(),
            window_id,
        };
        NativeObservation {
            cycle,
            mouse_down: false,
            applications: vec![AppObservation::Complete {
                app: ObservedApplication {
                    id: app,
                    bundle_id: "com.example.Editor".into(),
                },
                focused: Some(window.clone()),
                windows: vec![ObservedWindow {
                    id: window,
                    frame: Rect {
                        width: 100,
                        height: 100,
                        ..Rect::default()
                    },
                    resizable: true,
                    title: None,
                    document: None,
                }],
            }],
        }
    }

    fn settings() -> Settings {
        Settings {
            output: Rect {
                width: 100,
                height: 100,
                ..Rect::default()
            },
            frame_tolerance: 2,
            spacing: crate::spacing::Spacing::NONE,
            layout: LayoutMode::default(),
        }
    }

    #[test]
    fn accepted_cycle_commits_model_and_evidence() {
        let mut engine = Engine::default();
        engine.invalidate();
        let ticket = engine.begin_cycle();
        let result = engine.accept(ticket, &observation(ticket.cycle, 1), &settings());

        assert_eq!(result.unwrap().model.workspace.slots.len(), 1);
        assert_eq!(engine.model().workspace.slots.len(), 1);
    }

    #[test]
    fn invalidation_rejects_an_in_flight_cycle_without_mutation() {
        let mut engine = Engine::default();
        engine.invalidate();
        let ticket = engine.begin_cycle();
        engine.invalidate();

        let error = engine
            .accept(ticket, &observation(ticket.cycle, 1), &settings())
            .unwrap_err();
        assert_eq!(error.current_revision, 2);
        assert!(engine.model().workspace.slots.is_empty());
    }

    #[test]
    fn mismatched_observation_cycle_is_rejected() {
        let mut engine = Engine::default();
        let ticket = engine.begin_cycle();

        assert!(
            engine
                .accept(ticket, &observation(ticket.cycle + 1, 1), &settings())
                .is_err()
        );
    }

    #[test]
    fn newer_cycle_supersedes_an_older_ticket_in_the_same_revision() {
        let mut engine = Engine::default();
        let older = engine.begin_cycle();
        let current = engine.begin_cycle();

        assert!(
            engine
                .accept(older, &observation(older.cycle, 1), &settings())
                .is_err()
        );
        assert!(
            engine
                .accept(current, &observation(current.cycle, 1), &settings())
                .is_ok()
        );
    }

    #[test]
    fn accepted_ticket_cannot_be_committed_twice() {
        let mut engine = Engine::default();
        let ticket = engine.begin_cycle();
        let observation = observation(ticket.cycle, 1);

        assert!(engine.accept(ticket, &observation, &settings()).is_ok());
        assert!(engine.accept(ticket, &observation, &settings()).is_err());
    }

    #[test]
    fn reordering_a_window_invalidates_pending_work() {
        let first = PhysicalWindowId {
            app: AppInstanceId {
                pid: 1,
                launched_at: 1,
            },
            window_id: 1,
        };
        let second = PhysicalWindowId {
            window_id: 2,
            ..first.clone()
        };
        let mut engine = Engine::default();
        engine.insert_slot(Slot {
            id: crate::SlotId(1),
            binding: crate::BindingState::Bound(first.clone()),
        });
        engine.insert_slot(Slot {
            id: crate::SlotId(2),
            binding: crate::BindingState::Bound(second.clone()),
        });
        let pending = engine.begin_cycle();

        assert!(engine.swap_windows(&second, &first));
        assert_eq!(engine.bound_windows(), vec![second, first]);
        assert!(
            engine
                .accept(pending, &observation(pending.cycle, 1), &settings())
                .is_err()
        );
    }

    #[test]
    fn taking_a_slot_invalidates_pending_work() {
        let window = PhysicalWindowId {
            app: AppInstanceId {
                pid: 1,
                launched_at: 1,
            },
            window_id: 1,
        };
        let mut engine = Engine::default();
        engine.insert_slot(Slot {
            id: crate::SlotId(1),
            binding: crate::BindingState::Bound(window.clone()),
        });
        let pending = engine.begin_cycle();

        assert!(engine.take_slot(&window).is_some());
        assert!(
            engine
                .accept(pending, &observation(pending.cycle, 1), &settings())
                .is_err()
        );
        assert!(engine.model().workspace.slots.is_empty());
    }

    #[test]
    fn inserting_a_slot_invalidates_pending_work() {
        let mut engine = Engine::default();
        let pending = engine.begin_cycle();
        engine.insert_slot(Slot {
            id: crate::SlotId(1),
            binding: crate::BindingState::Bound(PhysicalWindowId {
                app: AppInstanceId {
                    pid: 1,
                    launched_at: 1,
                },
                window_id: 1,
            }),
        });

        assert!(
            engine
                .accept(pending, &observation(pending.cycle, 1), &settings())
                .is_err()
        );
        assert_eq!(engine.model().workspace.slots.len(), 1);
    }
}
