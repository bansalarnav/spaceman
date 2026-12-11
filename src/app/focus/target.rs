//! Where a directional focus command goes. One resolver serves the command
//! itself and the targets spaceman ctl debug and the terminal HUD print, so
//! the diagnostics can never drift from the action (#382): split tiles,
//! Fullscreen Layout stacks, a focused float, an empty workspace and a focus
//! request still in flight all resolve the same way in both.

use super::super::commands::{CommandOrigin, rect_center};
use super::super::*;

pub(in crate::app) enum FocusDestination {
    Window(crate::PhysicalWindowId),
    EmptyDisplay(ResolvedWorkspace),
}

impl<B: WorkspaceBackend> WorkspaceRuntime<B> {
    pub(in crate::app) fn focus_relative(
        &mut self,
        direction: Direction,
        outputs: macos::DisplayOutputs,
        cancelled: &AtomicBool,
    ) -> Result<CycleStatus, String> {
        // While an empty workspace chosen on another display stands for focus,
        // origin is None but Accessibility keeps reporting the window that kept
        // focus; the request must treat that lagging report as stale too.
        let choice_stale = self
            .focus
            .empty_choice()
            .map_or_else(Vec::new, |choice| choice.stale.clone());
        let origin = self.current_focus();
        if let Some(window) = &origin
            && self.workspaces.workspace_of(window).is_none()
        {
            // A window reconciliation has not adopted yet may be a new tile.
            // A failed refresh only means navigating from where focus is now.
            if let Err(error) = self.cycle(outputs.clone(), cancelled) {
                log_event!("focus: refresh before navigating failed: {error}");
            }
        }
        match self.focus_destination(origin.as_ref(), direction, &outputs) {
            Some(FocusDestination::Window(target)) => {
                // Focus crossing into another workspace leaves this one on screen:
                // remember its window (tile or float) so back-and-forth returns to it
                // (#639).
                if let Some(target_workspace) = self.workspaces.workspace_of_any(&target) {
                    self.remember_departing_visible_focus(
                        origin.clone(),
                        target_workspace,
                        target_workspace,
                        &outputs,
                    );
                }
                let mut left = choice_stale;
                if let Some(origin) = origin
                    && !left.contains(&Some(origin.clone()))
                {
                    left.push(Some(origin));
                }
                self.focus_tile_from(left, &target, &outputs, CommandOrigin::Explicit)?;
                Ok(self.status(0, &outputs))
            }
            Some(FocusDestination::EmptyDisplay(resolved)) => {
                let primary_left = choice_stale.into_iter().find_map(|entry| entry);
                self.focus_empty_display(origin, primary_left, &resolved, &outputs)
            }
            None => Ok(self.status(0, &outputs)),
        }
    }

    /// The tile a directional focus command moves to from origin, the
    /// effective focus. None when the command would request no window focus.
    pub(in crate::app) fn focus_target(
        &mut self,
        origin: Option<&crate::PhysicalWindowId>,
        direction: Direction,
        outputs: &macos::DisplayOutputs,
    ) -> Option<crate::PhysicalWindowId> {
        match self.focus_destination(origin, direction, outputs) {
            Some(FocusDestination::Window(window)) => Some(window),
            Some(FocusDestination::EmptyDisplay(_)) | None => None,
        }
    }

    pub(in crate::app) fn focus_destination(
        &mut self,
        origin: Option<&crate::PhysicalWindowId>,
        direction: Direction,
        outputs: &macos::DisplayOutputs,
    ) -> Option<FocusDestination> {
        let managed = origin
            .and_then(|window| self.workspaces.workspace_of(window))
            .filter(|workspace| self.is_visible(*workspace, outputs));
        match (origin, managed) {
            (Some(focused), Some(workspace)) => {
                if let Some(stacked) = self.stacked_target(workspace, focused, direction) {
                    return Some(FocusDestination::Window(stacked));
                }
                self.spatial_destination(focused, direction, outputs)
            }
            // Focus is on a floating window, dialog or popup, or nowhere: the
            // key brings it back onto the tiles or reaches an adjacent display.
            _ => self.rescue_destination(origin, direction, outputs),
        }
    }

    fn spatial_destination(
        &mut self,
        focused: &crate::PhysicalWindowId,
        direction: Direction,
        outputs: &macos::DisplayOutputs,
    ) -> Option<FocusDestination> {
        let tiles = self.navigation_tiles(outputs);
        let mut candidates = self.empty_display_targets(outputs, &tiles);
        candidates.extend(tiles);
        let frames = self.backend.window_server_frames().unwrap_or_default();
        let eligible =
            crate::navigation::bordering_accepted(&candidates, focused, direction, |window| {
                frames.get(&window.window_id).copied()
            });
        let engine = self
            .workspaces
            .workspace_of(focused)
            .map(|workspace| self.workspaces.engine(workspace));
        let target = crate::navigation::target_by_recency(&candidates, focused, direction, |w| {
            engine
                .filter(|_| eligible.contains(w))
                .and_then(|engine| engine.focus_recency(w))
        })?
        .clone();
        self.resolve_navigation_tile(&target, outputs)
    }

    fn resolve_navigation_tile(
        &mut self,
        target: &NavigationTile,
        outputs: &macos::DisplayOutputs,
    ) -> Option<FocusDestination> {
        if target.window.app.pid != -1 {
            return Some(FocusDestination::Window(target.window.clone()));
        }
        let resolved = self
            .visible_workspaces(outputs)
            .into_iter()
            .find(|entry| entry.workspace == target.workspace)?;
        let candidates = self.shown_focus_candidates(resolved.workspace);
        if let Some(window) = self
            .workspaces
            .preferred_float_focus(resolved.workspace)
            .filter(|window| candidates.contains(window))
            .or_else(|| candidates.first().cloned())
        {
            return Some(FocusDestination::Window(window));
        }
        Some(FocusDestination::EmptyDisplay(resolved))
    }

    fn rescue_destination(
        &mut self,
        origin: Option<&crate::PhysicalWindowId>,
        direction: Direction,
        outputs: &macos::DisplayOutputs,
    ) -> Option<FocusDestination> {
        let tiles = self.navigation_tiles(outputs);
        let mut candidates = self.empty_display_targets(outputs, &tiles);
        candidates.extend(tiles.iter().cloned());
        // A parked or guarded window left behind after switching to an empty
        // workspace sits off a display corner (possibly another display's), so
        // never navigate from its off-screen frame (#355).
        let on_screen_origin = origin.filter(|window| {
            !self.parked.contains_key(window)
                && self.focus.guarded_window() != Some(*window)
                && self
                    .workspaces
                    .workspace_of_any(window)
                    .is_none_or(|workspace| self.is_visible(workspace, outputs))
        });
        if let Some(frame) = on_screen_origin.and_then(|window| {
            self.backend
                .window_server_frame(window)
                .or_else(|| self.backend.frame(window).ok())
        }) {
            let from_display = outputs
                .display_at(rect_center(frame))
                .map(|display| display.frame);
            let directional = crate::navigation::directional_from_display(
                &candidates,
                frame,
                from_display,
                None,
                direction,
            )
            .cloned();
            if let Some(target) = directional {
                return self.resolve_navigation_tile(&target, outputs);
            }
            return crate::navigation::rescue_from_display(&tiles, frame, from_display, direction)
                .map(|tile| FocusDestination::Window(tile.window.clone()));
        }
        // When focus sits on an empty workspace (or nowhere), navigate from the
        // display the user is currently on in the requested direction (#355).
        let current_workspace = self
            .focus
            .history()
            .current
            .filter(|workspace| self.is_visible(*workspace, outputs));
        let current_display = current_workspace
            .map(|workspace| output_for(&self.workspaces, workspace, outputs))
            .or_else(|| {
                self.backend
                    .pointer_location()
                    .and_then(|point| outputs.display_at(point))
                    .map(|display| display.frame)
            })
            .or_else(|| {
                origin
                    .and_then(|window| self.workspaces.workspace_of_any(window))
                    .map(|workspace| output_for(&self.workspaces, workspace, outputs))
            });
        if let Some(display_frame) = current_display {
            let exclude = current_workspace.or_else(|| {
                self.visible_workspaces(outputs)
                    .into_iter()
                    .find(|resolved| resolved.output == display_frame)
                    .map(|resolved| resolved.workspace)
            });
            let directional = crate::navigation::directional_from_display(
                &candidates,
                display_frame,
                Some(display_frame),
                exclude,
                direction,
            )
            .cloned();
            if let Some(target) = directional {
                return self.resolve_navigation_tile(&target, outputs);
            }
            if self
                .focus
                .empty_choice()
                .is_some_and(|choice| choice.always_on)
            {
                return None;
            }
            return crate::navigation::rescue_from_display(
                &tiles,
                display_frame,
                Some(display_frame),
                direction,
            )
            .map(|tile| FocusDestination::Window(tile.window.clone()));
        }
        self.visible_workspaces(outputs)
            .iter()
            .find_map(|resolved| {
                self.workspaces
                    .preferred_focus(resolved.workspace)
                    .filter(|window| tiles.iter().any(|tile| &tile.window == window))
                    .or_else(|| {
                        tiles
                            .iter()
                            .find(|tile| tile.workspace == resolved.workspace)
                            .map(|tile| tile.window.clone())
                    })
            })
            .map(FocusDestination::Window)
    }

    fn focus_empty_display(
        &mut self,
        origin: Option<crate::PhysicalWindowId>,
        left: Option<crate::PhysicalWindowId>,
        resolved: &ResolvedWorkspace,
        outputs: &macos::DisplayOutputs,
    ) -> Result<CycleStatus, String> {
        let workspace = resolved.workspace;
        let in_flight = self.focus.in_flight_stale();
        self.remember_departing_visible_focus(
            origin.clone().or(left),
            workspace,
            workspace,
            outputs,
        );
        let reported = self.backend.focused_window();
        let frontmost = self.backend.frontmost_application();
        if let Some(origin_ws) = origin
            .as_ref()
            .and_then(|window| self.workspaces.workspace_of_any(window))
            .filter(|&ws| ws != workspace && self.is_visible(ws, outputs))
        {
            self.record_focused_workspace(origin_ws);
        }
        let _: super::super::commands::WorkspaceFocusOutcome =
            self.focus_workspace_entry(workspace, &[], reported.clone(), frontmost, false);
        self.record_focused_workspace(workspace);
        self.note_directional_empty_choice(workspace, reported, origin, in_flight);
        self.follow_pointer_to(
            CommandOrigin::Explicit,
            &resolved.display_id,
            resolved.output,
            None,
            outputs,
        );
        self.persist_workspace_state_if_changed()?;
        let mut status = self.status(0, outputs);
        status.hud = Some(self.hud_for(workspace, UiHudKind::Workspace, None, outputs));
        Ok(status)
    }

    /// Fullscreen Layout tiles share one frame, and Scrolling Layout columns
    /// scrolled away pile up at the edges, so spatial navigation cannot tell
    /// them apart. Left/up and right/down instead step backward and
    /// forward through the stable tile order, without wrapping, so the ends of
    /// the stack still lead to the adjacent display.
    fn stacked_target(
        &self,
        workspace: WorkspaceId,
        focused: &crate::PhysicalWindowId,
        direction: Direction,
    ) -> Option<crate::PhysicalWindowId> {
        let deck = self.workspaces.deck(workspace);
        let across = matches!(direction, Direction::Left | Direction::Right);
        if !deck.is_monocle() && !(deck.is_strip() && across) {
            return None;
        }
        let windows = self.workspaces.engine(workspace).bound_windows();
        let index = windows.iter().position(|window| window == focused)?;
        let target = match direction {
            Direction::Left | Direction::Up => index.checked_sub(1)?,
            Direction::Right | Direction::Down => index + 1,
        };
        windows.get(target).cloned()
    }

    /// Focuses target for a focus command issued from origin and lets the
    /// pointer follow it.
    pub(in crate::app) fn focus_tile(
        &mut self,
        origin: Option<crate::PhysicalWindowId>,
        target: &crate::PhysicalWindowId,
        outputs: &macos::DisplayOutputs,
        command: CommandOrigin,
    ) -> Result<(), String> {
        self.focus_tile_from([origin], target, outputs, command)
    }

    fn focus_tile_from(
        &mut self,
        left: impl IntoIterator<Item = Option<crate::PhysicalWindowId>>,
        target: &crate::PhysicalWindowId,
        outputs: &macos::DisplayOutputs,
        command: CommandOrigin,
    ) -> Result<(), String> {
        if !self.request_focus(target, left) {
            return Err("Target window could not be focused".into());
        }
        if let Some(workspace) = self.workspaces.workspace_of(target) {
            self.remember_fullscreen_focus(workspace, target)?;
        }
        if let Some(workspace) = self.workspaces.workspace_of_any(target) {
            self.record_focused_workspace(workspace);
            let display = outputs.resolve(self.workspaces.assignment(workspace));
            let output = display.frame;
            let frame = self.focus_window_frame(target, workspace, output);
            self.follow_pointer_to(command, &display.id, output, frame, outputs);
        }
        Ok(())
    }
}
