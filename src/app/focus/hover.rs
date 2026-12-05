//! Focus follows mouse (`[labs] focus_follows_mouse`), the worker's half. The
//! main thread only times how long the pointer rests and asks the window server
//! which window is in front there; this side decides whether that window is a
//! visible tile and focuses it. Floats, the Scratchpad and unmanaged windows
//! never take focus by hover, and the pointer is never moved.

use super::super::commands::CommandOrigin;
use super::super::*;

impl<B: WorkspaceBackend> WorkspaceRuntime<B> {
    /// Focuses the visible tile `window_id` the pointer rests on at `point`,
    /// unless the Lab is off, the pointer has moved on, a button is held, a
    /// drag or a Space slide is under way, Spaceman put the pointer there, or
    /// another window is in front of the point by the time the hover runs.
    pub(in crate::app) fn focus_hovered(
        &mut self,
        window_id: u32,
        point: (i32, i32),
        outputs: macos::DisplayOutputs,
    ) -> Result<CycleStatus, String> {
        if !self.config.labs().focus_follows_mouse {
            return Ok(self.status(0, &outputs));
        }
        // Check in-memory tile ownership first so hovering unmanaged windows,
        // floats, or the desktop avoids WindowServer/Accessibility IPCs.
        let Some(target) = self.visible_tile(window_id, &outputs) else {
            return Ok(self.status(0, &outputs));
        };
        let pointer = self.backend.pointer_location();
        self.focus.note_pointer(pointer);
        self.probe_mission_control(&outputs);
        if self.focus.take_warp(point)
            || self.gesture.is_some()
            || self.backend.any_mouse_button_down()
            || pointer != Some(point)
            || self.space_transition_until().is_some()
            // Outside every display's usable frame (menu bar or pinned Dock strip, #729).
            || !outputs
                .frames()
                .any(|frame| frame.contains(point.0, point.1))
            // The pointer stayed put but what is in front of it changed while
            // the hover waited in the queue: a workspace switch showed a float
            // over the tile (#539). Hovering never raises a tile over it.
            || self.backend.hover_window_at(point, &outputs) != Some(window_id)
        {
            return Ok(self.status(0, &outputs));
        }
        let focused = self.current_focus();
        if focused.as_ref() == Some(&target) {
            return Ok(self.status(0, &outputs));
        }
        // Best effort: a window that refuses focus (an unresponsive app) keeps
        // focus where it is, without an error every time the pointer rests on it.
        self.focus_tile(focused, &target, &outputs, CommandOrigin::Passive)
            .unwrap_or(());
        Ok(self.status(0, &outputs))
    }

    /// The tile bound to window-server window `window_id` on a visible,
    /// managed workspace.
    fn visible_tile(
        &self,
        window_id: u32,
        outputs: &macos::DisplayOutputs,
    ) -> Option<crate::PhysicalWindowId> {
        for resolved in self.visible_workspaces(outputs) {
            if !self.scope.manages_selector(&resolved.selector) {
                continue;
            }
            for slot in &self
                .workspaces
                .engine(resolved.workspace)
                .model()
                .workspace
                .slots
            {
                if let Some(window) = slot.bound_window()
                    && window.window_id == window_id
                {
                    return Some(window.clone());
                }
            }
        }
        None
    }
}
