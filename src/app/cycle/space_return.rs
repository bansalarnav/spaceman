//! Preserving a workspace's tiled layout across a macOS Space round trip (#826).
//!
//! Leaving a macOS desktop orders its windows out and releases their tiles so
//! they are not laid out beside the arriving desktop's windows (#431). Without
//! remembering the released layout, returning to that desktop with the exact
//! same live windows open re-adopts them from scratch in observation order,
//! scrambling nested Dwindle splits, manual rearrangements and split weights.
//!
//! Right before a Space slide releases a workspace's tiles on a display, their
//! slot bindings, layout tree, weights, Fullscreen Layout mode and focused-tile
//! intent are saved in memory under `(workspace, display_id)`. When a Space
//! slide brings every saved window back onto that workspace and display with no
//! missing windows and no uncertain observations, the saved layout is restored
//! first and any newly arrived windows are placed through normal tiling rules
//! (#878); if any saved window closed, moved to another Space, floated, or
//! joined another workspace, the snapshot is discarded and ordinary tiling runs.
//! A tile moved in Mission Control onto the desktop being switched to, before
//! the departing desktop retiled, is dropped from the save as if it had closed
//! so the remaining tiles keep their order on return (#887).
//!
//! A cycle that runs mid-swipe, before the swipe's hold starts, can see the
//! returning windows beside the departing desktop's still-visible tiles. It
//! tiles them together, so by the settled pass the departing layout is gone.
//! That cycle saves the departing tiles' untouched layout provisionally, and
//! the settled pass commits it when its own capture cannot (#845). Later
//! mid-swipe cycles that still see the departing tiles keep that save rather
//! than dropping it (#848), and an unrelated app's unavailable observation
//! does not skip it (#850). A cycle that already sees the departing tiles off
//! screen, with their apps not yet reported, saves the same way (#851). When
//! the arriving desktop has no saved layout, an early cycle that sees its
//! windows arrive from off screen beside the departing tiles saves the same
//! provisional layout before tiling them together (#857).
//!
//! A Control+arrow return brings the saved windows on screen moments before
//! macOS reports the Space change, so no hold covers the cycle that sees them
//! and the previous slide no longer counts as just settled. That cycle keeps
//! the saved layout for the pass after the report instead of discarding it, for
//! at most [`PRE_REPORT_HOLD`] (#862).

mod departure;

use super::*;
use crate::runtime::EngineSpaceSnapshot;

/// Mission Control supports at most 16 Desktop Spaces per display.
const MAX_DEPARTED_SPACES_PER_KEY: usize = 16;

/// How long a provisional save from a cycle that saw arriving windows stays
/// the one to keep while the slide that brought them finishes (#848, #857).
const PROVISIONAL_FRESH: Duration = Duration::from_secs(4);

/// How long a saved layout whose windows came back on screen before macOS
/// reported the Space change waits for that report to settle (#862).
const PRE_REPORT_HOLD: Duration = Duration::from_secs(4);

#[derive(Default)]
pub(in crate::app) struct DepartedSpaces {
    by_target: HashMap<(WorkspaceId, String), Vec<DepartedSpaceSnapshot>>,
    /// The departing tiles' layout saved by a mid-swipe cycle right before it
    /// tiled them beside the returning windows (#845).
    provisional: HashMap<(WorkspaceId, String), DepartedSpaceSnapshot>,
    /// Tile positions of windows released for native fullscreen (#874).
    pub(super) fullscreen_tiles: super::fullscreen_return::FullscreenTiles,
}

pub(in crate::app) struct PendingSpaceDeparture {
    workspace: WorkspaceId,
    display_id: String,
    snapshot: DepartedSpaceSnapshot,
}

pub(super) struct SpaceReturnContext<'a> {
    pub(super) ticket: crate::CycleTicket,
    pub(super) departing: bool,
    pub(super) scoped_observation: &'a crate::NativeObservation,
    pub(super) settings: &'a Settings,
    pub(super) non_tab_windows: &'a HashSet<crate::PhysicalWindowId>,
    pub(super) pre_focus: Option<&'a crate::PhysicalWindowId>,
    pub(super) server_frames: Option<&'a HashMap<u32, crate::Rect>>,
    pub(super) onscreen_frames: Option<&'a HashMap<u32, crate::Rect>>,
}

pub(super) struct SpaceRestore {
    pub(super) restored_decisions: Vec<Decision>,
    pub(super) added_decisions: Vec<Decision>,
    pub(super) spacing_changed: bool,
}

struct DepartedSpaceSnapshot {
    windows: HashSet<crate::PhysicalWindowId>,
    engine: EngineSpaceSnapshot,
    deck: crate::workspace::DeckMode,
    last_focused: Option<crate::SlotId>,
    spacing: crate::spacing::Spacing,
    minimum_sizes: HashMap<crate::PhysicalWindowId, (i32, i32)>,
    constrained: HashMap<crate::PhysicalWindowId, (crate::Rect, crate::Rect)>,
    saved_at: Instant,
    /// When a cycle first saw these saved windows back on screen with no
    /// slide just settled, keeping the layout for the coming report (#862).
    awaiting_report_since: Option<Instant>,
    /// Newly arrived windows already bound beside `windows` by an early
    /// pre-settle pass on this return (#842, #862, #878).
    pre_settled_extras: HashSet<crate::PhysicalWindowId>,
}

impl DepartedSpaceSnapshot {
    fn claims_bound(&self, window: &crate::PhysicalWindowId) -> bool {
        self.windows.contains(window) || self.pre_settled_extras.contains(window)
    }

    fn sync_pre_settled_extras(&mut self, currently_bound: &HashSet<crate::PhysicalWindowId>) {
        if !self.windows.is_disjoint(currently_bound) {
            self.pre_settled_extras
                .retain(|window| currently_bound.contains(window));
        } else {
            self.pre_settled_extras.clear();
        }
    }
}

fn note_pre_settled_extras(
    pre_settled_extras: &mut HashSet<crate::PhysicalWindowId>,
    observed_here: &HashSet<crate::PhysicalWindowId>,
    claimed_saved: &HashSet<crate::PhysicalWindowId>,
    currently_bound: &HashSet<crate::PhysicalWindowId>,
) {
    pre_settled_extras.extend(
        observed_here
            .iter()
            .filter(|window| !claimed_saved.contains(*window) && !currently_bound.contains(*window))
            .cloned(),
    );
}

impl DepartedSpaces {
    pub(in crate::app) fn clear(&mut self) {
        self.by_target.clear();
        self.provisional.clear();
        self.fullscreen_tiles.clear();
    }

    pub(in crate::app) fn forget_workspace(&mut self, workspace: WorkspaceId) {
        self.by_target.retain(|(ws, _), _| *ws != workspace);
        self.provisional.retain(|(ws, _), _| *ws != workspace);
        self.fullscreen_tiles.forget_workspace(workspace);
    }

    pub(in crate::app) fn forget_window(&mut self, window: &crate::PhysicalWindowId) {
        self.by_target.retain(|_, snapshots| {
            snapshots.retain(|snapshot| !snapshot.windows.contains(window));
            for snapshot in snapshots.iter_mut() {
                snapshot.pre_settled_extras.remove(window);
            }
            !snapshots.is_empty()
        });
        self.provisional
            .retain(|_, snapshot| !snapshot.windows.contains(window));
        self.fullscreen_tiles.forget_window(window);
    }

    pub(in crate::app) fn note_displays_changed(&mut self, outputs: &macos::DisplayOutputs) {
        self.by_target.retain(|(_, display_id), snapshots| {
            let connected = outputs
                .displays()
                .iter()
                .any(|display| display.id == *display_id);
            if connected {
                for snapshot in snapshots {
                    snapshot.minimum_sizes.clear();
                    snapshot.constrained.clear();
                }
            }
            connected
        });
        // A provisional layout belongs to one swipe; a display change ends it.
        self.provisional.clear();
    }

    fn remove_intersecting(
        &mut self,
        keep_key: Option<&(WorkspaceId, String)>,
        windows: &HashSet<crate::PhysicalWindowId>,
    ) {
        if windows.is_empty() {
            return;
        }
        self.by_target.retain(|key, snapshots| {
            if keep_key != Some(key) {
                snapshots.retain(|snapshot| snapshot.windows.is_disjoint(windows));
            }
            !snapshots.is_empty()
        });
    }
}

fn eligible_for_workspace(
    workspaces: &Workspaces,
    window: &crate::PhysicalWindowId,
    workspace: WorkspaceId,
) -> bool {
    match workspaces.residency(window) {
        None => true,
        Some(crate::workspace::Residency::Tiled { workspace: owner }) => owner == workspace,
        Some(
            crate::workspace::Residency::Floating { .. }
            | crate::workspace::Residency::Scratchpad { .. },
        ) => false,
    }
}

fn scope_to_windows(
    observation: &crate::NativeObservation,
    keep: &HashSet<crate::PhysicalWindowId>,
) -> crate::NativeObservation {
    let mut scoped = observation.clone();
    for app in &mut scoped.applications {
        if let crate::AppObservation::Complete {
            focused, windows, ..
        } = app
        {
            windows.retain(|window| keep.contains(&window.id));
            if focused
                .as_ref()
                .is_some_and(|focused| !windows.iter().any(|window| &window.id == focused))
            {
                *focused = None;
            }
        }
    }
    scoped
}

fn complete_windows(observation: &crate::NativeObservation) -> HashSet<crate::PhysicalWindowId> {
    observation
        .applications
        .iter()
        .flat_map(|app| match app {
            crate::AppObservation::Complete { windows, .. } => windows.as_slice(),
            crate::AppObservation::Unavailable { .. }
            | crate::AppObservation::Terminated { .. } => &[],
        })
        .map(|window| window.id.clone())
        .collect()
}

impl<B: WorkspaceBackend> WorkspaceRuntime<B> {
    fn prune_departed_spaces(&mut self, server_frames: Option<&HashMap<u32, crate::Rect>>) {
        let backend = &mut self.backend;
        let workspaces = &self.workspaces;
        let parked = &self.parked;
        self.space_transition
            .departed_layouts
            .by_target
            .retain(|(workspace, _), snapshots| {
                snapshots.retain(|snapshot| {
                    snapshot.windows.iter().all(|window| {
                        backend.is_process_running(&window.app)
                            && server_frames
                                .is_none_or(|frames| frames.contains_key(&window.window_id))
                            && eligible_for_workspace(workspaces, window, *workspace)
                            && !parked.contains_key(window)
                    })
                });
                !snapshots.is_empty()
            });
    }

    /// Restore a saved Space layout on `(resolved.workspace, resolved.display_id)`
    /// when a settled Space return keeps every saved window on that desktop,
    /// placing any newly arrived windows afterward (#878); discard any saved
    /// layout that lost a window.
    pub(super) fn try_restore_departed_space(
        &mut self,
        resolved: &ResolvedWorkspace,
        context: SpaceReturnContext<'_>,
    ) -> Result<Option<SpaceRestore>, String> {
        let SpaceReturnContext {
            ticket,
            departing,
            scoped_observation,
            settings,
            non_tab_windows,
            pre_focus,
            server_frames,
            onscreen_frames,
        } = context;
        if !departing {
            self.save_departure_before_arrivals(
                resolved,
                scoped_observation,
                settings,
                onscreen_frames,
            );
        }
        if scoped_observation.mouse_down
            || self.space_transition.departed_layouts.by_target.is_empty()
        {
            return Ok(None);
        }
        self.prune_departed_spaces(server_frames);
        let key = (resolved.workspace, resolved.display_id.clone());
        let observed_here = complete_windows(scoped_observation);
        self.space_transition
            .departed_layouts
            .remove_intersecting(Some(&key), &observed_here);
        let has_unavailable = scoped_observation
            .applications
            .iter()
            .any(|app| matches!(app, crate::AppObservation::Unavailable { .. }));
        if observed_here.is_empty() {
            return Ok(None);
        }
        let Some(snapshots) = self
            .space_transition
            .departed_layouts
            .by_target
            .get_mut(&key)
        else {
            return Ok(None);
        };
        let mut matching: Vec<_> = snapshots
            .extract_if(.., |snapshot| !snapshot.windows.is_disjoint(&observed_here))
            .collect();
        if snapshots.is_empty() {
            self.space_transition
                .departed_layouts
                .by_target
                .remove(&key);
        }
        if matching.is_empty() {
            return Ok(None);
        }
        let workspace = resolved.workspace;
        let currently_bound: HashSet<_> = self
            .workspaces
            .engine(workspace)
            .model()
            .workspace
            .slots
            .iter()
            .map(|slot| slot.identity_window().clone())
            .collect();
        for snapshot in &mut matching {
            snapshot.sync_pre_settled_extras(&currently_bound);
        }
        // A desktop swipe shows the returning windows before the tiles of the
        // desktop being left go off screen, and a cycle can run then before
        // the swipe's hold starts. That mix is not a changed window set: keep
        // the saved layout for the settled pass instead of discarding it and
        // tiling the returning windows afresh in observation order (#842).
        let departing_on_screen = currently_bound.iter().any(|existing| {
            !matching
                .iter()
                .any(|snapshot| snapshot.claims_bound(existing))
                && !self.parked.contains_key(existing)
                && (observed_here.contains(existing)
                    || onscreen_frames
                        .is_some_and(|onscreen| onscreen.contains_key(&existing.window_id)))
        });
        // An unrelated app's unavailable observation must not skip this save:
        // this cycle still tiles the returning windows beside the departing
        // ones, and no later cycle can save the departing layout alone (#850).
        // It does rule out restoring here, so keep the saved layout for a
        // complete pass.
        if departing_on_screen || has_unavailable {
            // The departing tiles can also already be off screen, their apps
            // unavailable until the Space change is reported; this cycle still
            // tiles the returning windows beside them (#851).
            if departing_on_screen
                || self.departing_tiles_left(workspace, &matching, &observed_here, onscreen_frames)
            {
                self.save_provisional_departure(resolved, &matching, settings);
            }
            let claimed_saved: HashSet<_> = matching
                .iter()
                .flat_map(|snapshot| snapshot.windows.iter().cloned())
                .collect();
            for snapshot in &mut matching {
                note_pre_settled_extras(
                    &mut snapshot.pre_settled_extras,
                    &observed_here,
                    &claimed_saved,
                    &currently_bound,
                );
            }
            self.space_transition
                .departed_layouts
                .by_target
                .entry(key)
                .or_default()
                .extend(matching);
            return Ok(None);
        }
        let slide_settled = self.space_slide_just_settled();
        let Ok([mut snapshot]) = <[DepartedSpaceSnapshot; 1]>::try_from(matching) else {
            log_event!(
                "space slide: workspace {workspace} on {} discarded departed Space layouts (merged windows)",
                resolved.display_id
            );
            return Ok(None);
        };
        let no_slot_conflict = currently_bound.iter().all(|existing| {
            !self.parked.contains_key(existing)
                && (snapshot.claims_bound(existing)
                    || (!observed_here.contains(existing)
                        && onscreen_frames
                            .is_some_and(|onscreen| !onscreen.contains_key(&existing.window_id))))
        });
        let all_saved_returned = snapshot.windows.is_subset(&observed_here);
        if !slide_settled && all_saved_returned && no_slot_conflict {
            // Every saved window came back before macOS reported the Space
            // change (a Control+arrow return): keep the layout for the pass
            // after the report rather than tiling them afresh (#862, #878).
            let now = self.backend.now();
            let since = *snapshot.awaiting_report_since.get_or_insert(now);
            if now < since + PRE_REPORT_HOLD {
                if !departing {
                    self.save_provisional_departure(
                        resolved,
                        std::slice::from_ref(&snapshot),
                        settings,
                    );
                }
                note_pre_settled_extras(
                    &mut snapshot.pre_settled_extras,
                    &observed_here,
                    &snapshot.windows,
                    &currently_bound,
                );
                log_event!(
                    "space slide: workspace {workspace} on {} kept departed Space layout until the Space change is reported",
                    resolved.display_id
                );
                self.space_transition
                    .departed_layouts
                    .by_target
                    .entry(key)
                    .or_default()
                    .push(snapshot);
                return Ok(None);
            }
        }
        if !slide_settled || !all_saved_returned || !no_slot_conflict {
            log_event!(
                "space slide: workspace {workspace} on {} discarded departed Space layout (windows changed)",
                resolved.display_id
            );
            return Ok(None);
        }

        let count = snapshot.windows.len();
        let has_added = observed_here.len() > count;
        let spacing_changed = snapshot.spacing != settings.spacing;
        let restored_obs =
            has_added.then(|| scope_to_windows(scoped_observation, &snapshot.windows));
        let reconciliation = self
            .workspaces
            .engine_mut(workspace)
            .accept_space_restore(
                ticket,
                restored_obs.as_ref().unwrap_or(scoped_observation),
                settings,
                snapshot.engine,
            )
            .map_err(|error| format!("stale workspace cycle: {error:?}"))?;
        self.workspaces
            .restore_last_focused_tile(workspace, snapshot.last_focused);
        self.workspaces.set_deck(workspace, snapshot.deck);
        self.fullscreen_set_aside.remove(&workspace);
        self.clear_fullscreen_restore_if_inactive(workspace);
        for (window, min) in snapshot.minimum_sizes {
            self.minimum_sizes.entry(window).or_insert(min);
        }
        for (window, pair) in snapshot.constrained {
            self.constrained[workspace.index()]
                .entry(window)
                .or_insert(pair);
        }
        log_event!(
            "space slide: workspace {workspace} on {} restored {count} tile(s)",
            resolved.display_id
        );
        let added_decisions = if has_added {
            if let Some(focused) = pre_focus.filter(|window| snapshot.windows.contains(*window)) {
                self.workspaces
                    .engine_mut(workspace)
                    .remember_insertion_focus(focused);
                if self.workspaces.deck(workspace).is_monocle() {
                    self.workspaces.remember_focus(workspace, focused);
                }
            }
            self.workspaces
                .engine_mut(workspace)
                .fit_minimums(settings, &self.minimum_sizes);
            let extra_ticket = self.workspaces.engine_mut(workspace).begin_cycle();
            let mut extra_observation = scoped_observation.clone();
            extra_observation.cycle = extra_ticket.cycle;
            extra_observation
                .applications
                .retain(|app| !matches!(app, crate::AppObservation::Terminated { .. }));
            self.accept_scoped_observation(
                workspace,
                extra_ticket,
                &extra_observation,
                settings,
                non_tab_windows.clone(),
            )?
        } else {
            Vec::new()
        };
        Ok(Some(SpaceRestore {
            restored_decisions: reconciliation.decisions,
            added_decisions,
            spacing_changed,
        }))
    }
}
