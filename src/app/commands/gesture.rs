//! A pointer gesture in progress. Drag and resize previews are evaluated over
//! the workspace's saved layout and written to the sibling tiles only; the
//! engine's layout changes once, on mouse-up. A gesture that ends any other way
//! (pause, a lost mouse-up sample, another command) puts the saved layout back.

use super::super::input::PointerBounds;
use super::super::*;
use super::drag::DropTarget;

/// The pointer location a drag preview was shown at, and the target it showed.
pub(in crate::app) type ShownDrop = ((i32, i32), DropTarget);

/// Snapshot of a cross-display destination workspace when `shown` was recorded.
pub(in crate::app) type TargetSnapshot = (
    WorkspaceId,
    crate::workspace::DeckMode,
    crate::layout_tree::LayoutTree,
);

#[derive(Clone, Debug)]
pub(in crate::app) struct GestureOverlay {
    pub(in crate::app) window: crate::PhysicalWindowId,
    pub(in crate::app) workspace: WorkspaceId,
    pub(in crate::app) kind: OverlayKind,
}

impl GestureOverlay {
    pub(in crate::app) fn active_drag_outline(
        &self,
        visible: &[ResolvedWorkspace],
        workspaces: &Workspaces,
    ) -> Option<UiDragOutline> {
        let OverlayKind::Drag {
            layout,
            target_snapshot,
            drop_outline: Some(outline),
            started_in_fullscreen,
            ..
        } = &self.kind
        else {
            return None;
        };
        if workspaces.workspace_of(&self.window) != Some(self.workspace) {
            return None;
        }
        let source_is_monocle = workspaces.deck(self.workspace).is_monocle();
        if !source_is_monocle && *started_in_fullscreen {
            return None;
        }
        let source_resolved = visible
            .iter()
            .find(|resolved| resolved.workspace == self.workspace)?;
        let outline_resolved = visible
            .iter()
            .find(|resolved| resolved.display_id == outline.display_id)?;
        if outline.display_id == source_resolved.display_id {
            if source_is_monocle || workspaces.engine(self.workspace).layout() != layout {
                return None;
            }
        } else {
            let Some((target_ws, target_deck, target_layout)) = target_snapshot else {
                return None;
            };
            if outline_resolved.workspace != *target_ws
                || workspaces.deck(*target_ws) != *target_deck
                || workspaces.engine(*target_ws).layout() != target_layout
            {
                return None;
            }
        }
        Some(outline.clone())
    }
}

#[derive(Clone, Debug)]
pub(in crate::app) enum OverlayKind {
    /// A title-bar drag: the layout when it began, where the pointer has been,
    /// the drop target its last preview showed, any destination workspace
    /// whose sibling tiles are previewed, and the drop-slot outline.
    Drag {
        layout: crate::layout_tree::LayoutTree,
        pointer_bounds: Option<PointerBounds>,
        shown: Option<ShownDrop>,
        target_snapshot: Option<TargetSnapshot>,
        previewed_target: Option<WorkspaceId>,
        drop_outline: Option<UiDragOutline>,
        started_in_fullscreen: bool,
    },
    /// A border drag, previewed by resizing a copy of the engine.
    Resize,
}

impl<B: WorkspaceBackend> WorkspaceRuntime<B> {
    /// End a gesture that will get no mouse-up commit: write the workspace's
    /// saved layout back over its previewed siblings. With the button still
    /// held (pause mid-drag) the dragged window is left to the user.
    pub(in crate::app) fn abandon_gesture(
        &mut self,
        outputs: Option<&macos::DisplayOutputs>,
        cancelled: &AtomicBool,
    ) {
        let Some(overlay) = self.gesture.take() else {
            return;
        };
        let Some(outputs) = outputs else {
            return;
        };
        let mouse_down = self.backend.mouse_down();
        if self.is_visible(overlay.workspace, outputs) {
            let output = output_for(&self.workspaces, overlay.workspace, outputs);
            if mouse_down {
                let settings = self.layout_settings(output);
                let mut placements = self
                    .workspaces
                    .engine(overlay.workspace)
                    .placements(&settings);
                self.place_deck(overlay.workspace, &mut placements, &settings);
                let _ = self.backend.apply_managed_during_drag(
                    &placements,
                    &settings,
                    &overlay.window,
                    cancelled,
                );
            } else {
                log_event!(
                    "gesture: abandoned {:?} on workspace {}; restoring its layout",
                    overlay.window,
                    overlay.workspace
                );
                self.forget_readback(overlay.workspace, &overlay.window);
                let _ = self.layout_workspace(overlay.workspace, output, cancelled);
            }
        }
        if let OverlayKind::Drag {
            previewed_target: Some(target),
            ..
        } = overlay.kind
            && target != overlay.workspace
        {
            let _ = self.restore_previewed_workspace(
                target,
                &overlay.window,
                mouse_down,
                outputs,
                cancelled,
            );
        }
    }

    /// Restore any sibling frames shifted by an in-progress drag or resize
    /// preview before an explicit `WorkerAction` runs with the mouse button
    /// still held, so workspace switches never snapshot temporary preview
    /// frames into `parked-windows.json` while keeping the gesture's release
    /// context (`window`, `workspace`, `layout`, `pointer_bounds`, `shown`,
    /// `started_in_fullscreen`) intact.
    pub(in crate::app) fn suspend_gesture_preview(
        &mut self,
        outputs: &macos::DisplayOutputs,
        cancelled: &AtomicBool,
    ) {
        let Some((source, window, prev_target)) = self.gesture.as_mut().map(|overlay| {
            let prev_target = match &mut overlay.kind {
                OverlayKind::Drag {
                    previewed_target,
                    drop_outline,
                    ..
                } => {
                    *drop_outline = None;
                    previewed_target.take()
                }
                OverlayKind::Resize => None,
            };
            (overlay.workspace, overlay.window.clone(), prev_target)
        }) else {
            return;
        };
        let _ = self.restore_previewed_workspace(source, &window, true, outputs, cancelled);
        if let Some(prev) = prev_target.filter(|&prev| prev != source) {
            let _ = self.restore_previewed_workspace(prev, &window, true, outputs, cancelled);
        }
    }

    /// Tear down a superseded `GestureOverlay`, restoring `other.workspace`
    /// whenever `Some(other.workspace) != current_source` as well as any
    /// cross-display `previewed_target`.
    pub(in crate::app) fn restore_superseded_overlay(
        &mut self,
        other: GestureOverlay,
        current_source: Option<WorkspaceId>,
        preview: bool,
        outputs: &macos::DisplayOutputs,
        cancelled: &AtomicBool,
    ) -> usize {
        let mut failed = 0;
        if Some(other.workspace) != current_source {
            failed += self.restore_previewed_workspace(
                other.workspace,
                &other.window,
                preview,
                outputs,
                cancelled,
            );
        }
        if let OverlayKind::Drag {
            previewed_target: Some(prev),
            ..
        } = other.kind
            && prev != other.workspace
        {
            failed +=
                self.restore_previewed_workspace(prev, &other.window, preview, outputs, cancelled);
        }
        failed
    }

    pub(in crate::app) fn take_and_restore_superseded_gesture(
        &mut self,
        current_source: Option<WorkspaceId>,
        preview: bool,
        outputs: &macos::DisplayOutputs,
        cancelled: &AtomicBool,
    ) -> usize {
        let Some(other) = self.gesture.take() else {
            return 0;
        };
        self.restore_superseded_overlay(other, current_source, preview, outputs, cancelled)
    }

    /// Put `workspace`'s tiles back to its saved layout after a cross-display
    /// drag preview left `workspace`. While `preview` or `mouse_down()` is
    /// true, writes through `apply_managed_during_drag` so macOS does not
    /// defer the write while the mouse button is still held.
    pub(in crate::app) fn restore_previewed_workspace(
        &mut self,
        workspace: WorkspaceId,
        dragged: &crate::PhysicalWindowId,
        preview: bool,
        outputs: &macos::DisplayOutputs,
        cancelled: &AtomicBool,
    ) -> usize {
        if !self.is_visible(workspace, outputs) {
            return 0;
        }
        let while_dragging = preview || self.backend.mouse_down();
        let output = output_for(&self.workspaces, workspace, outputs);
        if while_dragging {
            let settings = self.layout_settings(output);
            self.preview_saved_layout(workspace, &settings, dragged, cancelled)
        } else {
            self.layout_workspace(workspace, output, cancelled).failed
        }
    }

    /// The window's own frame is the user's now, not a refused write.
    pub(in crate::app) fn forget_readback(
        &mut self,
        workspace: WorkspaceId,
        window: &crate::PhysicalWindowId,
    ) {
        self.constrained[workspace.index()].remove(window);
        self.applied[workspace.index()].remove(window);
    }

    /// Write `placements` to every tile but the one under the pointer, without
    /// recording them as targets: a preview must not read back as a bounce.
    pub(in crate::app) fn apply_gesture_preview(
        &mut self,
        mut placements: Vec<crate::Placement>,
        workspace: WorkspaceId,
        settings: &Settings,
        dragged: &crate::PhysicalWindowId,
        cancelled: &AtomicBool,
    ) -> usize {
        self.place_deck(workspace, &mut placements, &settings);
        let results =
            self.backend
                .apply_managed_during_drag(&placements, settings, dragged, cancelled);
        failed_results(&results)
    }

    pub(in crate::app) fn resize_window(
        &mut self,
        window: crate::PhysicalWindowId,
        frame: crate::Rect,
        preview: bool,
        outputs: macos::DisplayOutputs,
        cancelled: &AtomicBool,
    ) -> Result<CycleStatus, String> {
        let Some(workspace) = self.workspaces.workspace_of(&window) else {
            let _ = self.take_and_restore_superseded_gesture(None, preview, &outputs, cancelled);
            return self.cycle(outputs, cancelled);
        };
        if !self.is_visible(workspace, &outputs)
            || !self
                .scope
                .manages_selector(self.workspaces.assignment(workspace))
            || self.parked.contains_key(&window)
        {
            let failed =
                self.take_and_restore_superseded_gesture(None, preview, &outputs, cancelled);
            return Ok(self.status(failed, &outputs));
        }
        let output = output_for(&self.workspaces, workspace, &outputs);
        let settings = self.layout_settings(output);
        if self.workspaces.deck(workspace).is_monocle() {
            // Fullscreen Layout has no split to resize: the tile keeps its
            // display-sized frame once the button is released.
            let prev_failed = self.take_and_restore_superseded_gesture(
                (!preview).then_some(workspace),
                preview,
                &outputs,
                cancelled,
            );
            if preview {
                return Ok(self.status(prev_failed, &outputs));
            }
            self.forget_readback(workspace, &window);
            self.exact_spacing_workspaces.insert(workspace);
            let layout = self.layout_workspace(workspace, output, cancelled);
            return Ok(self.status(prev_failed + layout.failed, &outputs));
        }
        let prev_failed =
            self.take_and_restore_superseded_gesture(Some(workspace), preview, &outputs, cancelled);
        if preview {
            self.gesture = Some(GestureOverlay {
                window: window.clone(),
                workspace,
                kind: OverlayKind::Resize,
            });
            // Every preview reads the frame against the saved layout, so
            // siblings follow the edge without the split moving under it.
            let mut engine = self.workspaces.engine(workspace).clone();
            let _: bool = engine.resize_window(&window, frame, &settings, &self.minimum_sizes);
            engine.fit_minimums(&settings, &self.minimum_sizes);
            let placements = engine.placements(&settings);
            let failed =
                self.apply_gesture_preview(placements, workspace, &settings, &window, cancelled);
            return Ok(self.status(prev_failed + failed, &outputs));
        }
        // Mouse-up: one edit against the saved layout, however the previews went (#387).
        self.forget_readback(workspace, &window);
        // The user sized this window by hand, so it may sit a point or two off
        // its tile; the next retile writes the workspace exactly (#506).
        self.exact_spacing_workspaces.insert(workspace);
        let changed = self.workspaces.engine_mut(workspace).resize_window(
            &window,
            frame,
            &settings,
            &self.minimum_sizes,
        );
        let failed = if changed {
            self.layout_workspace_during_drag(workspace, output, Some(&window), cancelled)
                .failed
        } else {
            0
        };
        self.persist_workspace_state_if_changed()?;
        Ok(self.status(prev_failed + failed, &outputs))
    }
}
