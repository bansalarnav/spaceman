//! Keeping a tile's workspace and place while its window visits macOS native
//! fullscreen (#874, #884).
//!
//! A window in native fullscreen lives on its own Space, so observation skips
//! it and its slot is released once the omission settles. Leaving fullscreen
//! adopts the window again; without remembering where it was, it is inserted
//! like a new window: beside the focused tile, so a side-by-side pair can come
//! back stacked or swapped (#874), and on whichever workspace is active by
//! then, so a workspace switch right after leaving fullscreen takes it along
//! (#884). Right before a cycle releases a tile whose window macOS confirms is
//! in native fullscreen, its workspace and, beside other tiles, its split
//! position relative to its neighbors are kept in memory; when that same window
//! is seen again unowned, it is sent back to that workspace (parked there when
//! hidden) and returns to that position. Nothing is persisted.

use super::*;
use crate::window_memory::RememberedTile;

/// At most this many windows' positions are kept at once.
const MAX_REMEMBERED: usize = 32;

#[derive(Default)]
pub(in crate::app) struct FullscreenTiles {
    by_window: HashMap<crate::PhysicalWindowId, (WorkspaceId, Option<RememberedTile>)>,
}

impl FullscreenTiles {
    pub(in crate::app) fn clear(&mut self) {
        self.by_window.clear();
    }

    pub(in crate::app) fn forget_workspace(&mut self, workspace: WorkspaceId) {
        self.by_window.retain(|_, (owner, _)| *owner != workspace);
    }

    pub(in crate::app) fn forget_window(&mut self, window: &crate::PhysicalWindowId) {
        self.by_window.remove(window);
    }

    /// The remembered position of `window`, released from `workspace`.
    pub(super) fn tile_for(
        &self,
        window: &crate::PhysicalWindowId,
        workspace: WorkspaceId,
    ) -> Option<&RememberedTile> {
        self.by_window
            .get(window)
            .filter(|(owner, _)| *owner == workspace)
            .and_then(|(_, tile)| tile.as_ref())
    }

    /// The workspace `window` was released from for native fullscreen.
    pub(super) fn workspace_for(&self, window: &crate::PhysicalWindowId) -> Option<WorkspaceId> {
        self.by_window.get(window).map(|(owner, _)| *owner)
    }
}

impl<B: WorkspaceBackend> WorkspaceRuntime<B> {
    pub(super) fn accept_scoped_observation(
        &mut self,
        workspace: WorkspaceId,
        ticket: crate::CycleTicket,
        scoped_observation: &crate::NativeObservation,
        settings: &Settings,
        non_tab_windows: HashSet<crate::PhysicalWindowId>,
    ) -> Result<Vec<crate::Decision>, String> {
        let recalled_tiles: HashMap<crate::PhysicalWindowId, RememberedTile> = scoped_observation
            .applications
            .iter()
            .filter_map(|app| match app {
                crate::AppObservation::Complete { windows, .. } => Some(windows),
                _ => None,
            })
            .flatten()
            .filter_map(|window| {
                Some((
                    window.id.clone(),
                    self.recalled_tile(&window.id, workspace)?,
                ))
            })
            .collect();
        let known_bundles: HashMap<AppInstanceId, String> = if recalled_tiles.is_empty() {
            HashMap::new()
        } else {
            self.workspaces
                .engine(workspace)
                .model()
                .workspace
                .slots
                .iter()
                .filter_map(|slot| {
                    let app = &slot.identity_window().app;
                    Some((app.clone(), self.bundle_id(app)?.to_owned()))
                })
                .collect()
        };
        let engine = self.workspaces.engine_mut(workspace);
        engine.set_non_tab_windows(non_tab_windows);
        engine.set_recalled_tiles(recalled_tiles, known_bundles);
        let (_, decisions) = engine
            .accept_parts(ticket, scoped_observation, settings)
            .map_err(|error| format!("stale workspace cycle: {error:?}"))?;
        Ok(decisions)
    }

    /// Where `window`, joining `workspace` in this cycle, should be tiled: its
    /// relaunch placement, or the place it left for native fullscreen.
    pub(super) fn recalled_tile(
        &self,
        window: &crate::PhysicalWindowId,
        workspace: WorkspaceId,
    ) -> Option<RememberedTile> {
        let Some(recalled) = self.memory.recalled(window) else {
            let fullscreen = &self.space_transition.departed_layouts.fullscreen_tiles;
            return fullscreen.tile_for(window, workspace).cloned();
        };
        (recalled.workspace == workspace && !recalled.floating)
            .then(|| recalled.tile.clone())
            .flatten()
    }

    /// The workspace a window seen unowned was released from for native
    /// fullscreen, when that workspace can still take it (#884).
    pub(super) fn fullscreen_home(&self, window: &crate::PhysicalWindowId) -> Option<WorkspaceId> {
        let fullscreen = &self.space_transition.departed_layouts.fullscreen_tiles;
        fullscreen.workspace_for(window).filter(|&workspace| {
            self.workspaces.is_enabled(workspace)
                && self
                    .scope
                    .manages_selector(self.workspaces.assignment(workspace))
        })
    }

    /// Before reconciling `workspace`: the bound tiles that `observation` no
    /// longer lists and whose windows are in native fullscreen, with their
    /// split positions beside other tiles, in case this cycle releases them.
    pub(super) fn native_fullscreen_positions(
        &mut self,
        workspace: WorkspaceId,
        observation: &crate::NativeObservation,
    ) -> Vec<(crate::PhysicalWindowId, Option<RememberedTile>)> {
        // Only a complete snapshot that omits a window can release its tile;
        // an unavailable or terminated app's tiles are held this cycle, so
        // probing them would only cost an Accessibility query each.
        let mut complete_apps: HashSet<&crate::AppInstanceId> = HashSet::new();
        let mut observed: HashSet<&crate::PhysicalWindowId> = HashSet::new();
        for app in &observation.applications {
            if let crate::AppObservation::Complete { app, windows, .. } = app {
                complete_apps.insert(&app.id);
                observed.extend(windows.iter().map(|window| &window.id));
            }
        }
        let slots = &self.workspaces.engine(workspace).model().workspace.slots;
        let missing: Vec<(crate::SlotId, crate::PhysicalWindowId)> = slots
            .iter()
            .filter_map(|slot| {
                let window = slot.bound_window()?;
                (complete_apps.contains(&window.app) && !observed.contains(window))
                    .then(|| (slot.id, window.clone()))
            })
            .collect();
        let missing: Vec<_> = missing
            .into_iter()
            .filter(|(_, window)| self.backend.confirms_native_fullscreen(window))
            .collect();
        if missing.is_empty() {
            return Vec::new();
        }
        let engine = self.workspaces.engine(workspace);
        let slot_bundles: HashMap<crate::SlotId, &str> = engine
            .model()
            .workspace
            .slots
            .iter()
            .filter_map(|slot| Some((slot.id, self.bundle_id(&slot.identity_window().app)?)))
            .collect();
        missing
            .into_iter()
            .map(|(slot, window)| {
                let tile = engine.layout().remember_tile(slot, &slot_bundles);
                (window, tile)
            })
            .collect()
    }

    /// After reconciling `workspace`: keep the workspaces and positions of
    /// tiles this cycle released for native fullscreen, and drop those of
    /// windows that are tiled again anywhere.
    pub(super) fn settle_native_fullscreen_positions(
        &mut self,
        workspace: WorkspaceId,
        before: Vec<(crate::PhysicalWindowId, Option<RememberedTile>)>,
        server_frames: Option<&HashMap<u32, crate::Rect>>,
    ) {
        let workspaces = &self.workspaces;
        let tiles = &mut self.space_transition.departed_layouts.fullscreen_tiles;
        // A window tiled again has its place back; one the window server no
        // longer knows has closed.
        tiles.by_window.retain(|window, _| {
            workspaces.workspace_of(window).is_none()
                && server_frames.is_none_or(|frames| frames.contains_key(&window.window_id))
        });
        for (window, tile) in before {
            if workspaces.workspace_of(&window).is_some() {
                continue;
            }
            if tiles.by_window.len() >= MAX_REMEMBERED && !tiles.by_window.contains_key(&window) {
                continue;
            }
            log_event!(
                "native fullscreen: keeping {:?}'s tile on workspace {} until it returns",
                window,
                workspace
            );
            tiles.by_window.insert(window, (workspace, tile));
        }
    }
}
