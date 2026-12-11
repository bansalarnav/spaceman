//! Scrolling Layout (`ctl scrolling`): a workspace's tiles as columns on a
//! horizontal strip that scrolls to the focused one, like niri. Focus left and
//! right steps through the columns, move left and right reorders them, and
//! grow and shrink step the workspace's column width.

use super::*;
use crate::workspace::DeckMode;

impl<B: WorkspaceBackend> WorkspaceRuntime<B> {
    pub(in crate::app) fn toggle_scrolling_layout(
        &mut self,
        outputs: macos::DisplayOutputs,
        cancelled: &AtomicBool,
    ) -> Result<CycleStatus, String> {
        let (window, workspace) = self.focused_owner_workspace(&outputs, cancelled)?;
        self.workspaces.remember_focus(workspace, &window);
        let was_monocle = self.workspaces.deck(workspace).is_monocle();
        let deck = self.workspaces.deck(workspace).toggled_strip();
        self.workspaces.set_deck(workspace, deck);
        if was_monocle {
            self.fullscreen_set_aside.remove(&workspace);
            self.fullscreen_left_at
                .insert(workspace, self.backend.now());
            self.focus.settle_fullscreen(workspace);
        }
        log_event!(
            "scrolling layout: workspace {} {}",
            workspace,
            if deck.is_strip() { "on" } else { "off" }
        );
        let mut status = self.relayout_persist(workspace, &outputs, cancelled)?;
        status.hud = Some(self.hud_for(workspace, UiHudKind::Workspace, None, &outputs));
        Ok(status)
    }

    /// Lay out every visible Scrolling Layout workspace split, keeping its
    /// mode, so pausing or quitting leaves no column off screen.
    pub(in crate::app) fn unscroll_visible(
        &mut self,
        outputs: &macos::DisplayOutputs,
        cancelled: &AtomicBool,
    ) {
        for resolved in self.visible_workspaces(outputs) {
            let workspace = resolved.workspace;
            if !self.workspaces.deck(workspace).is_strip()
                || !self.scope.manages_selector(&resolved.selector)
            {
                continue;
            }
            self.workspaces.set_deck(workspace, DeckMode::Split);
            let _ = self.layout_workspace(workspace, resolved.output, cancelled);
            self.workspaces.set_deck(workspace, DeckMode::Strip);
            // The next layout must write the strip again.
            self.deck_anchor[workspace.index()] = None;
        }
    }

    /// Grow or shrink the focused Scrolling Layout workspace's column width
    /// one preset (1/3, 1/2, 2/3, full). `None` when the focused workspace is
    /// not in Scrolling Layout.
    pub(in crate::app) fn resize_strip_columns(
        &mut self,
        direction: ResizeDirection,
        outputs: &macos::DisplayOutputs,
        cancelled: &AtomicBool,
    ) -> Option<Result<CycleStatus, String>> {
        let (_, workspace) = self.focused_owner_workspace(outputs, cancelled).ok()?;
        if !self.workspaces.deck(workspace).is_strip() {
            return None;
        }
        let grow = matches!(direction, ResizeDirection::Grow);
        let width = self.workspaces.strip_width(workspace);
        let Some(next) = width.step(grow) else {
            return Some(Ok(self.status(0, outputs)));
        };
        self.workspaces.set_strip_width(workspace, next);
        log_event!(
            "scrolling layout: workspace {} columns {}",
            workspace,
            next.label()
        );
        Some(self.relayout_persist(workspace, outputs, cancelled))
    }

    /// Swap the focused column with its neighbor toward `direction`, keeping
    /// focus on it. Up and down, and past either end, reach the display there.
    pub(super) fn reorder_column(
        &mut self,
        window: crate::PhysicalWindowId,
        workspace: WorkspaceId,
        direction: Direction,
        outputs: macos::DisplayOutputs,
        cancelled: &AtomicBool,
    ) -> Result<CycleStatus, String> {
        let windows = self.workspaces.engine(workspace).bound_windows();
        let neighbor = windows
            .iter()
            .position(|candidate| *candidate == window)
            .and_then(|index| match direction {
                Direction::Left => index.checked_sub(1),
                Direction::Right => Some(index + 1),
                Direction::Up | Direction::Down => None,
            })
            .and_then(|index| windows.get(index))
            .cloned();
        let Some(neighbor) = neighbor else {
            return Err("No column that way in Scrolling Layout".into());
        };
        if !self
            .workspaces
            .engine_mut(workspace)
            .swap_windows(&window, &neighbor)
        {
            return Ok(self.status(0, &outputs));
        }
        self.workspaces.remember_focus(workspace, &window);
        debug_assert!(self.workspaces.deck(workspace) == DeckMode::Strip);
        self.relayout_persist(workspace, &outputs, cancelled)
    }
}
