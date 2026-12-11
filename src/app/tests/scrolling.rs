//! Scrolling Layout and Fullscreen Layout peeks: frames that follow focus.
use super::*;
use crate::workspace::{DeckMode, PEEK};

fn columns(count: u32) -> (WorkspaceRuntime<FakeBackend>, Vec<crate::PhysicalWindowId>) {
    let windows: Vec<_> = (1..=count).map(|id| window(id * 10)).collect();
    let backend = FakeBackend {
        focused: Some(windows[0].clone()),
        ..FakeBackend::default()
    };
    let mut runtime = runtime(backend);
    for window in &windows {
        bind(&mut runtime, WorkspaceId::ONE, window);
    }
    runtime
        .workspaces
        .remember_focus(WorkspaceId::ONE, &windows[0]);
    (runtime, windows)
}

fn run(runtime: &mut WorkspaceRuntime<FakeBackend>, action: WorkerAction) {
    let result = runtime.execute(
        WorkerCommand::Action(action, outputs()),
        &AtomicBool::new(false),
    );
    let Some(WorkerResult::Status { result, .. }) = result else {
        panic!("no status");
    };
    result.unwrap();
}

/// Where `window` is now.
fn written(
    runtime: &WorkspaceRuntime<FakeBackend>,
    window: &crate::PhysicalWindowId,
) -> crate::Rect {
    runtime.backend.frames[window]
}

/// Every window's frame, for assertion messages.
fn all(runtime: &WorkspaceRuntime<FakeBackend>, windows: &[crate::PhysicalWindowId]) -> String {
    format!(
        "{:?}",
        windows
            .iter()
            .map(|window| runtime.backend.frames.get(window).copied())
            .collect::<Vec<_>>()
    )
}

fn on_screen(frame: crate::Rect) -> bool {
    frame.x >= 0 && frame.x + frame.width <= 1000
}

#[test]
fn scrolling_layout_scrolls_to_each_focused_column_and_peeks_the_rest() {
    let (mut runtime, windows) = columns(4);
    run(&mut runtime, WorkerAction::ToggleScrollingLayout);
    assert_eq!(runtime.workspaces.deck(WorkspaceId::ONE), DeckMode::Strip);
    assert!(on_screen(written(&runtime, &windows[0])));
    assert!(on_screen(written(&runtime, &windows[1])));
    // The secondary display sits beyond the right edge, so columns scrolled
    // that way stay on the main display, under the last one shown.
    assert!(on_screen(written(&runtime, &windows[3])));

    for target in windows.iter().skip(1) {
        run(&mut runtime, WorkerAction::Focus(Direction::Right));
        assert_eq!(runtime.backend.focused.as_ref(), Some(target));
        let frame = written(&runtime, target);
        assert!(on_screen(frame), "{target:?} at {frame:?}");
    }
    let first = written(&runtime, &windows[0]);
    assert_eq!(first.x + first.width, PEEK, "{}", all(&runtime, &windows));
}

#[test]
fn scrolling_layout_width_steps_and_reorder_swaps_columns() {
    let (mut runtime, windows) = columns(3);
    run(&mut runtime, WorkerAction::ToggleScrollingLayout);
    let half = written(&runtime, &windows[0]).width;
    run(&mut runtime, WorkerAction::Resize(ResizeDirection::Grow));
    assert!(written(&runtime, &windows[0]).width > half);
    run(&mut runtime, WorkerAction::Reorder(Direction::Right));
    assert_eq!(
        runtime.workspaces.engine(WorkspaceId::ONE).bound_windows()[1],
        windows[0]
    );
}

#[test]
fn quitting_lays_a_scrolling_workspace_out_split_on_screen() {
    let (mut runtime, windows) = columns(4);
    run(&mut runtime, WorkerAction::ToggleScrollingLayout);
    let _ = runtime.execute(
        WorkerCommand::RestoreAll(Some(outputs())),
        &AtomicBool::new(false),
    );
    for window in &windows {
        assert!(on_screen(written(&runtime, window)), "{window:?}");
    }
    assert_eq!(runtime.workspaces.deck(WorkspaceId::ONE), DeckMode::Strip);
}

#[test]
fn fullscreen_layout_peeks_the_tiles_on_either_side_of_focus() {
    let (mut runtime, windows) = columns(3);
    run(&mut runtime, WorkerAction::ToggleFullscreenLayout);
    let front = written(&runtime, &windows[0]);
    assert_eq!(front.x, 0);
    assert_eq!(written(&runtime, &windows[2]).x, PEEK);
    run(&mut runtime, WorkerAction::Focus(Direction::Right));
    let middle = written(&runtime, &windows[1]);
    assert_eq!(middle.x, PEEK);
    assert_eq!(middle.width, front.width - PEEK);
}
