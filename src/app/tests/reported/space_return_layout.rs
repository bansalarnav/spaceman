//! #826 / #878: returning to a macOS desktop by trackpad or keyboard keeps the
//! workspace's existing tile order, nested Dwindle splits, split weights, and
//! Fullscreen Layout mode whenever every saved window returns (placing any
//! newly arrived windows afterward), and falls back to normal tiling when a
//! saved window closed, moved to another Space, or stopped tiling.
//! Reported by @coygeek.

use super::super::*;

mod added_window;
mod departing_split;
mod first_visit;
mod keyboard_pre_report;
mod moved_out;
mod slow_observation;

const BUILTIN: crate::Rect = crate::Rect {
    x: 0,
    y: 39,
    width: 2056,
    height: 1290,
};

const UPPER_LEFT: crate::Rect = crate::Rect {
    x: 0,
    y: 39,
    width: 1028,
    height: 645,
};

const LOWER_LEFT: crate::Rect = crate::Rect {
    x: 0,
    y: 684,
    width: 1028,
    height: 645,
};

const FULL_LEFT: crate::Rect = crate::Rect {
    x: 0,
    y: 39,
    width: 1028,
    height: 1290,
};

const FULL_RIGHT: crate::Rect = crate::Rect {
    x: 1028,
    y: 39,
    width: 1028,
    height: 1290,
};

fn builtin_display() -> macos::DisplayOutputs {
    macos::DisplayOutputs::new(vec![macos::DisplayOutput {
        id: "builtin".into(),
        name: "Built-in".into(),
        frame: BUILTIN,
        is_main: true,
    }])
    .unwrap()
}

fn app_win(pid: i32, window_id: u32) -> crate::PhysicalWindowId {
    crate::PhysicalWindowId {
        app: AppInstanceId {
            pid,
            launched_at: 1,
        },
        window_id,
    }
}

fn app_obs(
    bundle: &str,
    app: &AppInstanceId,
    focused: Option<&crate::PhysicalWindowId>,
    windows: &[(&crate::PhysicalWindowId, crate::Rect)],
) -> crate::AppObservation {
    crate::AppObservation::Complete {
        app: crate::ObservedApplication {
            id: app.clone(),
            bundle_id: bundle.into(),
        },
        focused: focused.cloned(),
        windows: windows
            .iter()
            .map(|(window, rect)| crate::ObservedWindow {
                id: (*window).clone(),
                frame: *rect,
                resizable: true,
                title: None,
                document: None,
            })
            .collect(),
    }
}

fn observe(applications: Vec<crate::AppObservation>) -> crate::NativeObservation {
    crate::NativeObservation {
        cycle: 0,
        mouse_down: false,
        applications,
    }
}

fn run_action(rt: &mut WorkspaceRuntime<FakeBackend>, action: WorkerAction) -> CycleStatus {
    let Some(WorkerResult::Status { result, .. }) = rt.execute(
        WorkerCommand::Action(action, builtin_display()),
        &AtomicBool::new(false),
    ) else {
        panic!("expected status");
    };
    result.unwrap()
}

fn applied_writes(
    rt: &WorkspaceRuntime<FakeBackend>,
    window: &crate::PhysicalWindowId,
) -> Vec<crate::Rect> {
    rt.backend
        .calls
        .iter()
        .filter_map(|call| match call {
            BackendCall::Apply(target, rect) if target == window => Some(*rect),
            _ => None,
        })
        .collect()
}

struct Rig826 {
    rt: WorkspaceRuntime<FakeBackend>,
    a1: crate::PhysicalWindowId,
    a2: crate::PhysicalWindowId,
    b1: crate::PhysicalWindowId,
    c1: crate::PhysicalWindowId,
}

/// Builds the #826 initial state with configurable App A bundle and `c1` PID:
/// Desktop 2 holds `c1` (ordered out), while Desktop 1 opens `a1`, `b1`, focuses
/// `a1`, opens `a2`, and focuses `a1` again, yielding `(a1 / a2) | b1`.
fn setup_with_app(bundle_a: &str, c1_pid: i32) -> Rig826 {
    let displays = builtin_display();
    let cancelled = AtomicBool::new(false);
    let a1 = app_win(1, 101);
    let a2 = app_win(1, 102);
    let b1 = app_win(2, 201);
    let c1 = app_win(c1_pid, 301);
    let spawn = crate::Rect {
        x: 200,
        y: 120,
        width: 800,
        height: 600,
    };

    let backend = FakeBackend {
        frames: [(a1.clone(), spawn), (c1.clone(), BUILTIN)].into(),
        ordered_out: [c1.window_id].into(),
        focused: Some(a1.clone()),
        frontmost: Some(a1.app.clone()),
        observation: Some(observe(vec![app_obs(
            bundle_a,
            &a1.app,
            Some(&a1),
            &[(&a1, spawn)],
        )])),
        ..FakeBackend::default()
    };
    let mut rt = runtime(backend);
    rt.cycle(displays.clone(), &cancelled).unwrap();

    rt.backend.frames.insert(b1.clone(), spawn);
    rt.backend.focused = Some(b1.clone());
    rt.backend.frontmost = Some(b1.app.clone());
    let a1_f = rt.backend.frames[&a1];
    rt.backend.observation = Some(observe(vec![
        app_obs(bundle_a, &a1.app, None, &[(&a1, a1_f)]),
        app_obs("com.example.AppB", &b1.app, Some(&b1), &[(&b1, spawn)]),
    ]));
    rt.cycle(displays.clone(), &cancelled).unwrap();

    rt.backend.focused = Some(a1.clone());
    rt.backend.frontmost = Some(a1.app.clone());
    let (a1_f, b1_f) = (rt.backend.frames[&a1], rt.backend.frames[&b1]);
    rt.backend.observation = Some(observe(vec![
        app_obs(bundle_a, &a1.app, Some(&a1), &[(&a1, a1_f)]),
        app_obs("com.example.AppB", &b1.app, None, &[(&b1, b1_f)]),
    ]));
    rt.cycle(displays.clone(), &cancelled).unwrap();

    rt.backend.frames.insert(a2.clone(), spawn);
    rt.backend.focused = Some(a2.clone());
    rt.backend.observation = Some(observe(vec![
        app_obs(bundle_a, &a1.app, Some(&a2), &[(&a1, a1_f), (&a2, spawn)]),
        app_obs("com.example.AppB", &b1.app, None, &[(&b1, b1_f)]),
    ]));
    rt.cycle(displays.clone(), &cancelled).unwrap();

    let (a1_f, a2_f, b1_f) = (
        rt.backend.frames[&a1],
        rt.backend.frames[&a2],
        rt.backend.frames[&b1],
    );
    rt.backend.focused = Some(a1.clone());
    rt.backend.frontmost = Some(a1.app.clone());
    rt.workspaces.remember_focus(WorkspaceId::ONE, &a1);
    rt.backend.observation = Some(observe(vec![
        app_obs(bundle_a, &a1.app, Some(&a1), &[(&a1, a1_f), (&a2, a2_f)]),
        app_obs("com.example.AppB", &b1.app, None, &[(&b1, b1_f)]),
    ]));
    rt.cycle(displays, &cancelled).unwrap();

    assert_eq!(rt.backend.frames[&a1], UPPER_LEFT);
    assert_eq!(rt.backend.frames[&a2], LOWER_LEFT);
    assert_eq!(rt.backend.frames[&b1], FULL_RIGHT);
    assert_eq!(
        rt.workspaces.engine(WorkspaceId::ONE).bound_windows(),
        vec![a1.clone(), a2.clone(), b1.clone()]
    );
    Rig826 { rt, a1, a2, b1, c1 }
}

fn setup_826() -> Rig826 {
    setup_with_app("com.example.AppA", 3)
}

fn transition_to_desktop(
    rt: &mut WorkspaceRuntime<FakeBackend>,
    leaving: &[crate::PhysicalWindowId],
    arriving_focused: Option<&crate::PhysicalWindowId>,
    arriving_apps: Vec<crate::AppObservation>,
    arriving_ids: &[crate::PhysicalWindowId],
    trackpad: bool,
) -> CycleStatus {
    let displays = builtin_display();
    let cancelled = AtomicBool::new(false);
    rt.backend.calls.clear();

    if trackpad {
        rt.backend.space_gesture_at = Some(rt.backend.now());
        for win in arriving_ids {
            rt.backend.ordered_out.remove(&win.window_id);
        }
        let held = rt.cycle(displays.clone(), &cancelled).unwrap();
        assert!(held.space_hold_until.is_some());
        rt.backend.advance(Duration::from_millis(900));
    }

    rt.backend.space_changed_at = Some(rt.backend.now());
    for win in leaving {
        rt.backend.ordered_out.insert(win.window_id);
    }
    for win in arriving_ids {
        rt.backend.ordered_out.remove(&win.window_id);
    }
    rt.backend.focused = arriving_focused.cloned();
    rt.backend.frontmost = arriving_focused.map(|win| win.app.clone());
    rt.backend.observation = Some(observe(arriving_apps));

    let settle = if trackpad {
        SPACE_GESTURE_SETTLE
    } else {
        SPACE_TRANSITION_SETTLE
    };
    rt.backend.advance(settle + Duration::from_millis(20));
    rt.backend.calls.clear();
    let status = rt.cycle(displays, &cancelled).unwrap();
    assert!(status.space_hold_until.is_none());
    status
}

fn swipe_to_c1(rig: &mut Rig826, trackpad: bool) -> CycleStatus {
    let c1_frame = rig.rt.backend.frames[&rig.c1];
    transition_to_desktop(
        &mut rig.rt,
        &[rig.a1.clone(), rig.a2.clone(), rig.b1.clone()],
        Some(&rig.c1),
        vec![app_obs(
            "com.example.AppC",
            &rig.c1.app,
            Some(&rig.c1),
            &[(&rig.c1, c1_frame)],
        )],
        std::slice::from_ref(&rig.c1),
        trackpad,
    )
}

fn swipe_back_all(rig: &mut Rig826, trackpad: bool) -> CycleStatus {
    let (a1_f, a2_f, b1_f) = (
        rig.rt.backend.frames[&rig.a1],
        rig.rt.backend.frames[&rig.a2],
        rig.rt.backend.frames[&rig.b1],
    );
    transition_to_desktop(
        &mut rig.rt,
        std::slice::from_ref(&rig.c1),
        Some(&rig.a1),
        vec![
            app_obs(
                "com.example.AppA",
                &rig.a1.app,
                Some(&rig.a1),
                &[(&rig.a1, a1_f), (&rig.a2, a2_f)],
            ),
            app_obs("com.example.AppB", &rig.b1.app, None, &[(&rig.b1, b1_f)]),
        ],
        &[rig.a1.clone(), rig.a2.clone(), rig.b1.clone()],
        trackpad,
    )
}

#[test]
fn trackpad_and_keyboard_round_trips_to_populated_desktop_keep_dwindle_layout_and_frames() {
    let mut rig = setup_826();
    let displays = builtin_display();
    let cancelled = AtomicBool::new(false);
    let initial_layout = rig.rt.workspaces.engine(WorkspaceId::ONE).layout().clone();
    let initial_slots: Vec<_> = rig
        .rt
        .workspaces
        .engine(WorkspaceId::ONE)
        .model()
        .workspace
        .slots
        .iter()
        .map(|slot| (slot.id, slot.bound_window().cloned().unwrap()))
        .collect();

    for trackpad in [true, false, false, false] {
        swipe_to_c1(&mut rig, trackpad);
        assert_eq!(
            rig.rt.workspaces.workspace_of(&rig.c1),
            Some(WorkspaceId::ONE)
        );
        assert_eq!(rig.rt.workspaces.workspace_of(&rig.a1), None);
        assert_eq!(rig.rt.workspaces.workspace_of(&rig.a2), None);
        assert_eq!(rig.rt.workspaces.workspace_of(&rig.b1), None);
        assert_eq!(rig.rt.backend.frames[&rig.c1], BUILTIN);

        for _ in 0..3 {
            rig.rt.backend.advance(Duration::from_secs(1));
            rig.rt.cycle(displays.clone(), &cancelled).unwrap();
        }

        swipe_back_all(&mut rig, trackpad);
        assert!(applied_writes(&rig.rt, &rig.a1).is_empty());
        assert!(applied_writes(&rig.rt, &rig.a2).is_empty());
        assert!(applied_writes(&rig.rt, &rig.b1).is_empty());

        for _ in 0..5 {
            rig.rt.backend.advance(Duration::from_secs(1));
            rig.rt.cycle(displays.clone(), &cancelled).unwrap();
        }

        assert_eq!(rig.rt.backend.frames[&rig.a1], UPPER_LEFT);
        assert_eq!(rig.rt.backend.frames[&rig.a2], LOWER_LEFT);
        assert_eq!(rig.rt.backend.frames[&rig.b1], FULL_RIGHT);
        assert_eq!(
            rig.rt.workspaces.engine(WorkspaceId::ONE).layout(),
            &initial_layout
        );
        let restored_slots: Vec<_> = rig
            .rt
            .workspaces
            .engine(WorkspaceId::ONE)
            .model()
            .workspace
            .slots
            .iter()
            .map(|slot| (slot.id, slot.bound_window().cloned().unwrap()))
            .collect();
        assert_eq!(restored_slots, initial_slots);
    }

    assert_eq!(
        run_action(&mut rig.rt, WorkerAction::Reorder(Direction::Right)).failed,
        0
    );
    assert_eq!(rig.rt.backend.frames[&rig.b1], UPPER_LEFT);
    assert_eq!(rig.rt.backend.frames[&rig.a2], LOWER_LEFT);
    assert_eq!(rig.rt.backend.frames[&rig.a1], FULL_RIGHT);
}

#[test]
fn custom_split_weights_survive_desktop_round_trip() {
    let mut rig = setup_826();
    for (axis, points) in [
        (crate::Axis::Horizontal, 1300),
        (crate::Axis::Vertical, 450),
    ] {
        assert_eq!(
            run_action(&mut rig.rt, WorkerAction::ResizeTo(axis, points)).failed,
            0
        );
    }
    let expected_a1 = rig.rt.backend.frames[&rig.a1];
    let expected_a2 = rig.rt.backend.frames[&rig.a2];
    let expected_b1 = rig.rt.backend.frames[&rig.b1];
    assert_eq!((expected_a1.width, expected_a1.height), (1300, 450));
    assert_eq!((expected_a2.width, expected_a2.height), (1300, 840));
    assert_eq!((expected_b1.width, expected_b1.height), (756, 1290));

    swipe_to_c1(&mut rig, true);

    let nudged_a1 = crate::Rect {
        x: expected_a1.x + 20,
        ..expected_a1
    };
    rig.rt.backend.frames.insert(rig.a1.clone(), nudged_a1);
    transition_to_desktop(
        &mut rig.rt,
        std::slice::from_ref(&rig.c1),
        Some(&rig.b1),
        vec![
            app_obs(
                "com.example.AppA",
                &rig.a1.app,
                None,
                &[(&rig.a1, nudged_a1), (&rig.a2, expected_a2)],
            ),
            app_obs(
                "com.example.AppB",
                &rig.b1.app,
                Some(&rig.b1),
                &[(&rig.b1, expected_b1)],
            ),
        ],
        &[rig.a1.clone(), rig.a2.clone(), rig.b1.clone()],
        true,
    );

    assert_eq!(rig.rt.backend.frames[&rig.a1], expected_a1);
    assert_eq!(rig.rt.backend.frames[&rig.a2], expected_a2);
    assert_eq!(rig.rt.backend.frames[&rig.b1], expected_b1);
}

#[test]
fn window_closed_while_away_discards_snapshot_and_falls_back_to_normal_tiling() {
    for ordered_out_close in [false, true] {
        let mut rig = setup_826();
        swipe_to_c1(&mut rig, true);

        if ordered_out_close {
            rig.rt.backend.ordered_out.insert(rig.a2.window_id);
        } else {
            rig.rt.backend.frames.remove(&rig.a2);
            rig.rt.backend.ordered_out.remove(&rig.a2.window_id);
        }

        let (a1_f, b1_f) = (
            rig.rt.backend.frames[&rig.a1],
            rig.rt.backend.frames[&rig.b1],
        );
        transition_to_desktop(
            &mut rig.rt,
            std::slice::from_ref(&rig.c1),
            Some(&rig.a1),
            vec![
                app_obs(
                    "com.example.AppA",
                    &rig.a1.app,
                    Some(&rig.a1),
                    &[(&rig.a1, a1_f)],
                ),
                app_obs("com.example.AppB", &rig.b1.app, None, &[(&rig.b1, b1_f)]),
            ],
            &[rig.a1.clone(), rig.b1.clone()],
            true,
        );

        assert_eq!(rig.rt.workspaces.workspace_of(&rig.a2), None);
        assert_eq!(rig.rt.backend.frames[&rig.a1], FULL_LEFT);
        assert_eq!(rig.rt.backend.frames[&rig.b1], FULL_RIGHT);
    }
}

#[test]
fn moved_or_replaced_saved_window_discards_snapshot_and_tiles_normally() {
    // Case 1: B1 moved to another Space while away, so only A1 and A2 return.
    let mut rig = setup_826();
    swipe_to_c1(&mut rig, true);
    let (a1_f, a2_f) = (
        rig.rt.backend.frames[&rig.a1],
        rig.rt.backend.frames[&rig.a2],
    );
    transition_to_desktop(
        &mut rig.rt,
        std::slice::from_ref(&rig.c1),
        Some(&rig.a1),
        vec![app_obs(
            "com.example.AppA",
            &rig.a1.app,
            Some(&rig.a1),
            &[(&rig.a1, a1_f), (&rig.a2, a2_f)],
        )],
        &[rig.a1.clone(), rig.a2.clone()],
        true,
    );
    assert_eq!(
        rig.rt.workspaces.engine(WorkspaceId::ONE).bound_windows(),
        vec![rig.a1.clone(), rig.a2.clone()]
    );
    assert_eq!(rig.rt.backend.frames[&rig.a1], FULL_LEFT);
    assert_eq!(rig.rt.backend.frames[&rig.a2], FULL_RIGHT);

    // Case 2: B1 moved to another Space while away AND brand-new D1 appeared
    // (`!saved.windows.is_subset(&returning)` despite matching tile count 3).
    let mut rig = setup_826();
    let d1 = app_win(4, 401);
    swipe_to_c1(&mut rig, true);
    let d1_spawn = crate::Rect {
        x: 300,
        y: 200,
        width: 700,
        height: 500,
    };
    rig.rt.backend.frames.insert(d1.clone(), d1_spawn);
    let (a1_f, a2_f) = (
        rig.rt.backend.frames[&rig.a1],
        rig.rt.backend.frames[&rig.a2],
    );
    transition_to_desktop(
        &mut rig.rt,
        std::slice::from_ref(&rig.c1),
        Some(&d1),
        vec![
            app_obs("com.example.AppD", &d1.app, Some(&d1), &[(&d1, d1_spawn)]),
            app_obs(
                "com.example.AppA",
                &rig.a1.app,
                None,
                &[(&rig.a1, a1_f), (&rig.a2, a2_f)],
            ),
        ],
        &[rig.a1.clone(), rig.a2.clone(), d1.clone()],
        true,
    );
    assert_eq!(rig.rt.backend.frames[&d1], FULL_LEFT);
    assert_eq!(rig.rt.workspaces.workspace_of(&rig.b1), None);
}

#[test]
fn three_desktops_and_workspace_scoping_preserve_only_matching_workspace() {
    let mut rig = setup_826();
    let c2 = app_win(4, 402);
    let d1 = app_win(5, 501);
    rig.rt.backend.frames.insert(c2.clone(), FULL_RIGHT);
    rig.rt.backend.ordered_out.insert(c2.window_id);
    rig.rt.backend.frames.insert(d1.clone(), BUILTIN);
    rig.rt.backend.ordered_out.insert(d1.window_id);

    // Desktop 1 -> Desktop 2 (C1, C2), then resize C1 to 1400 px wide.
    let (c1_f, c2_f) = (rig.rt.backend.frames[&rig.c1], rig.rt.backend.frames[&c2]);
    transition_to_desktop(
        &mut rig.rt,
        &[rig.a1.clone(), rig.a2.clone(), rig.b1.clone()],
        Some(&rig.c1),
        vec![
            app_obs(
                "com.example.AppC",
                &rig.c1.app,
                Some(&rig.c1),
                &[(&rig.c1, c1_f)],
            ),
            app_obs("com.example.AppC2", &c2.app, None, &[(&c2, c2_f)]),
        ],
        &[rig.c1.clone(), c2.clone()],
        true,
    );
    assert_eq!(
        run_action(
            &mut rig.rt,
            WorkerAction::ResizeTo(crate::Axis::Horizontal, 1400)
        )
        .failed,
        0
    );
    assert_eq!(rig.rt.backend.frames[&rig.c1].width, 1400);

    // Desktop 2 -> Desktop 3 (D1) -> Desktop 2 -> Desktop 1.
    let d1_f = rig.rt.backend.frames[&d1];
    transition_to_desktop(
        &mut rig.rt,
        &[rig.c1.clone(), c2.clone()],
        Some(&d1),
        vec![app_obs(
            "com.example.AppD",
            &d1.app,
            Some(&d1),
            &[(&d1, d1_f)],
        )],
        std::slice::from_ref(&d1),
        true,
    );
    let (c1_f, c2_f) = (rig.rt.backend.frames[&rig.c1], rig.rt.backend.frames[&c2]);
    transition_to_desktop(
        &mut rig.rt,
        std::slice::from_ref(&d1),
        Some(&rig.c1),
        vec![
            app_obs(
                "com.example.AppC",
                &rig.c1.app,
                Some(&rig.c1),
                &[(&rig.c1, c1_f)],
            ),
            app_obs("com.example.AppC2", &c2.app, None, &[(&c2, c2_f)]),
        ],
        &[rig.c1.clone(), c2.clone()],
        true,
    );
    assert_eq!(
        (
            rig.rt.backend.frames[&rig.c1].width,
            rig.rt.backend.frames[&c2].width
        ),
        (1400, 656)
    );

    let (a1_f, a2_f, b1_f) = (
        rig.rt.backend.frames[&rig.a1],
        rig.rt.backend.frames[&rig.a2],
        rig.rt.backend.frames[&rig.b1],
    );
    transition_to_desktop(
        &mut rig.rt,
        &[rig.c1.clone(), c2.clone()],
        Some(&rig.a1),
        vec![
            app_obs(
                "com.example.AppA",
                &rig.a1.app,
                Some(&rig.a1),
                &[(&rig.a1, a1_f), (&rig.a2, a2_f)],
            ),
            app_obs("com.example.AppB", &rig.b1.app, None, &[(&rig.b1, b1_f)]),
        ],
        &[rig.a1.clone(), rig.a2.clone(), rig.b1.clone()],
        true,
    );
    assert_eq!(rig.rt.backend.frames[&rig.a1], UPPER_LEFT);
    assert_eq!(rig.rt.backend.frames[&rig.a2], LOWER_LEFT);
    assert_eq!(rig.rt.backend.frames[&rig.b1], FULL_RIGHT);

    // Swipe to Desktop 3, switch Spaceman to Workspace 2, and swipe back to Desktop 1:
    // Workspace 1's snapshot does NOT apply to Workspace 2.
    let d1_f = rig.rt.backend.frames[&d1];
    transition_to_desktop(
        &mut rig.rt,
        &[rig.a1.clone(), rig.a2.clone(), rig.b1.clone()],
        Some(&d1),
        vec![app_obs(
            "com.example.AppD",
            &d1.app,
            Some(&d1),
            &[(&d1, d1_f)],
        )],
        std::slice::from_ref(&d1),
        true,
    );
    let two = WorkspaceId::new(2).unwrap();
    rig.rt
        .switch(two, builtin_display(), &AtomicBool::new(false))
        .unwrap();
    transition_to_desktop(
        &mut rig.rt,
        std::slice::from_ref(&d1),
        Some(&rig.a1),
        vec![
            app_obs(
                "com.example.AppA",
                &rig.a1.app,
                Some(&rig.a1),
                &[(&rig.a1, a1_f), (&rig.a2, a2_f)],
            ),
            app_obs("com.example.AppB", &rig.b1.app, None, &[(&rig.b1, b1_f)]),
        ],
        &[rig.a1.clone(), rig.a2.clone(), rig.b1.clone()],
        true,
    );
    assert_eq!(rig.rt.workspaces.workspace_of(&rig.a1), Some(two));
    assert_eq!(rig.rt.backend.frames[&rig.a1], FULL_LEFT);
}

#[test]
fn active_tile_intent_ghostty_same_app_and_transient_unavailable_survive_return() {
    let Rig826 {
        mut rt,
        a1: g1,
        a2: g2,
        b1,
        c1: g3,
    } = setup_with_app("com.mitchellh.ghostty", 1);
    let displays = builtin_display();
    let cancelled = AtomicBool::new(false);

    let g3_f = rt.backend.frames[&g3];
    transition_to_desktop(
        &mut rt,
        &[g1.clone(), g2.clone(), b1.clone()],
        Some(&g3),
        vec![app_obs(
            "com.mitchellh.ghostty",
            &g3.app,
            Some(&g3),
            &[(&g3, g3_f)],
        )],
        std::slice::from_ref(&g3),
        true,
    );
    for _ in 0..4 {
        rt.backend.advance(Duration::from_millis(800));
        rt.cycle(displays.clone(), &cancelled).unwrap();
    }
    assert_eq!(
        rt.workspaces.engine(WorkspaceId::ONE).bound_windows(),
        vec![g3.clone()]
    );

    // Return to Desktop 1: first cycle hits a transient AX timeout on AppB,
    // which must NOT discard Desktop 1's saved snapshot.
    rt.backend.space_changed_at = Some(rt.backend.now());
    rt.backend.ordered_out.insert(g3.window_id);
    for win in [&g1, &g2, &b1] {
        rt.backend.ordered_out.remove(&win.window_id);
    }
    rt.backend.focused = None;
    rt.backend.frontmost = None;
    rt.backend.observation = Some(observe(vec![
        app_obs(
            "com.mitchellh.ghostty",
            &g1.app,
            None,
            &[(&g1, UPPER_LEFT), (&g2, LOWER_LEFT)],
        ),
        crate::AppObservation::Unavailable {
            app: b1.app.clone(),
            error: "AXWindows timed out".into(),
        },
    ]));
    rt.backend
        .advance(SPACE_TRANSITION_SETTLE + Duration::from_millis(20));
    rt.cycle(displays.clone(), &cancelled).unwrap();

    // 100 ms later AppB answers; layout and G1's active-tile intent both restore.
    rt.backend.advance(Duration::from_millis(100));
    rt.backend.observation = Some(observe(vec![
        app_obs(
            "com.mitchellh.ghostty",
            &g1.app,
            None,
            &[(&g1, UPPER_LEFT), (&g2, LOWER_LEFT)],
        ),
        app_obs("com.example.AppB", &b1.app, None, &[(&b1, FULL_RIGHT)]),
    ]));
    rt.cycle(displays, &cancelled).unwrap();

    assert_eq!(rt.backend.frames[&g1], UPPER_LEFT);
    assert_eq!(rt.backend.frames[&g2], LOWER_LEFT);
    assert_eq!(rt.backend.frames[&b1], FULL_RIGHT);
    assert_eq!(
        rt.workspaces.preferred_focus(WorkspaceId::ONE),
        Some(g1.clone())
    );
    assert_eq!(
        rt.workspaces.engine(WorkspaceId::ONE).insertion_focus(),
        rt.workspaces.engine(WorkspaceId::ONE).slot_for_window(&g1)
    );
}

#[test]
fn fullscreen_layout_mode_survives_round_trip_without_spurious_hud() {
    // Direction A: Desktop 1 in Fullscreen Layout -> Desktop 2 toggled to Split -> return.
    let mut rig = setup_826();
    assert_eq!(
        run_action(&mut rig.rt, WorkerAction::ToggleFullscreenLayout).failed,
        0
    );
    assert!(rig.rt.workspaces.deck(WorkspaceId::ONE).is_monocle());
    assert_stacked(rig.rt.backend.frames[&rig.a1], BUILTIN);
    assert_stacked(rig.rt.backend.frames[&rig.a2], BUILTIN);
    assert_stacked(rig.rt.backend.frames[&rig.b1], BUILTIN);

    swipe_to_c1(&mut rig, true);
    assert_eq!(
        run_action(&mut rig.rt, WorkerAction::ToggleFullscreenLayout).failed,
        0
    );
    assert!(!rig.rt.workspaces.deck(WorkspaceId::ONE).is_monocle());

    let status = swipe_back_all(&mut rig, true);
    assert!(rig.rt.workspaces.deck(WorkspaceId::ONE).is_monocle());
    assert!(status.hud.is_none(), "return must not flash Fullscreen HUD");
    assert!(!rig.rt.fullscreen_set_aside.contains_key(&WorkspaceId::ONE));
    assert_eq!(
        rig.rt.workspaces.preferred_focus(WorkspaceId::ONE),
        Some(rig.a1.clone())
    );

    // Exiting Fullscreen Layout reveals the preserved nested Dwindle splits underneath.
    assert_eq!(
        run_action(&mut rig.rt, WorkerAction::ToggleFullscreenLayout).failed,
        0
    );
    assert_eq!(rig.rt.backend.frames[&rig.a1], UPPER_LEFT);
    assert_eq!(rig.rt.backend.frames[&rig.a2], LOWER_LEFT);
    assert_eq!(rig.rt.backend.frames[&rig.b1], FULL_RIGHT);

    // Direction B: Desktop 1 in Split -> Desktop 2 toggled to Fullscreen -> return restores Split.
    swipe_to_c1(&mut rig, true);
    assert_eq!(
        run_action(&mut rig.rt, WorkerAction::ToggleFullscreenLayout).failed,
        0
    );
    assert!(rig.rt.workspaces.deck(WorkspaceId::ONE).is_monocle());

    let status = swipe_back_all(&mut rig, true);
    assert!(!rig.rt.workspaces.deck(WorkspaceId::ONE).is_monocle());
    assert!(status.hud.is_none());
    assert!(!rig.rt.fullscreen_set_aside.contains_key(&WorkspaceId::ONE));
    assert_eq!(rig.rt.backend.frames[&rig.a1], UPPER_LEFT);
    assert_eq!(rig.rt.backend.frames[&rig.a2], LOWER_LEFT);
    assert_eq!(rig.rt.backend.frames[&rig.b1], FULL_RIGHT);
}

#[test]
fn parked_slot_on_workspace_blocks_space_restore_from_retiring_it() {
    let mut rig = setup_826();
    swipe_to_c1(&mut rig, true);

    // A parked window bound to Workspace 1 sits on another Space: listed by
    // WindowServer off screen, unreachable through Accessibility (#328).
    let parked_win = app_win(9, 901);
    let recovery = frame(80);
    let parked_pos = main_parked_frame(recovery);
    rig.rt
        .backend
        .server_frames
        .insert(parked_win.clone(), parked_pos);
    rig.rt.backend.ordered_out.insert(parked_win.window_id);
    rig.rt.parked.insert(parked_win.clone(), recovery, None);
    bind(&mut rig.rt, WorkspaceId::ONE, &parked_win);

    swipe_back_all(&mut rig, true);

    // The parked window must keep both its slot and its recovery frame; the
    // conflicting Space snapshot is discarded instead of retiring parked_win.
    assert_eq!(
        rig.rt.workspaces.workspace_of(&parked_win),
        Some(WorkspaceId::ONE)
    );
    assert_eq!(rig.rt.parked.get(&parked_win), Some(&recovery));
}

#[test]
fn undo_arrangement_and_hand_slot_to_clear_departed_snapshots() {
    // 1. UndoArrangement clears departed Space snapshots.
    let mut rig = setup_826();
    swipe_to_c1(&mut rig, true);
    let _ = rig.rt.execute(
        WorkerCommand::UndoArrangement(Some(builtin_display())),
        &AtomicBool::new(false),
    );
    swipe_back_all(&mut rig, true);
    assert_eq!(rig.rt.backend.frames[&rig.a1], FULL_LEFT);

    // 2. hand_slot_to (forget_window_state) drops any snapshot containing the outgoing window.
    let mut rig = setup_826();
    swipe_to_c1(&mut rig, true);
    let two = WorkspaceId::new(2).unwrap();
    let replacement = app_win(1, 199);
    bind(&mut rig.rt, two, &rig.a1);
    assert!(rig.rt.hand_slot_to(&rig.a1, &replacement));
    rig.rt.forget_window(two, &replacement);

    swipe_back_all(&mut rig, true);
    assert_eq!(rig.rt.backend.frames[&rig.a1], FULL_LEFT);
}

#[test]
fn returning_windows_seen_mid_swipe_beside_departing_tile_keep_saved_layout() {
    // #842: a cycle runs before the return swipe's hold starts, while the
    // returning windows are already on screen and the departing desktop's
    // tile is still there. The saved layout must survive to the settled pass.
    let mut rig = setup_826();
    let displays = builtin_display();
    let cancelled = AtomicBool::new(false);
    let initial_layout = rig.rt.workspaces.engine(WorkspaceId::ONE).layout().clone();
    let initial_slots = rig
        .rt
        .workspaces
        .engine(WorkspaceId::ONE)
        .model()
        .workspace
        .slots
        .clone();

    swipe_to_c1(&mut rig, true);
    for _ in 0..3 {
        rig.rt.backend.advance(Duration::from_secs(1));
        rig.rt.cycle(displays.clone(), &cancelled).unwrap();
    }

    let (a1_f, a2_f, b1_f, c1_f) = (
        rig.rt.backend.frames[&rig.a1],
        rig.rt.backend.frames[&rig.a2],
        rig.rt.backend.frames[&rig.b1],
        rig.rt.backend.frames[&rig.c1],
    );
    for win in [&rig.a1, &rig.a2, &rig.b1] {
        rig.rt.backend.ordered_out.remove(&win.window_id);
    }
    rig.rt.backend.observation = Some(observe(vec![
        app_obs("com.example.AppB", &rig.b1.app, None, &[(&rig.b1, b1_f)]),
        app_obs(
            "com.example.AppA",
            &rig.a1.app,
            None,
            &[(&rig.a2, a2_f), (&rig.a1, a1_f)],
        ),
        app_obs(
            "com.example.AppC",
            &rig.c1.app,
            Some(&rig.c1),
            &[(&rig.c1, c1_f)],
        ),
    ]));
    let mid_swipe = rig.rt.cycle(displays.clone(), &cancelled).unwrap();
    assert!(mid_swipe.space_hold_until.is_none());

    swipe_back_all(&mut rig, true);
    for _ in 0..5 {
        rig.rt.backend.advance(Duration::from_secs(1));
        rig.rt.cycle(displays.clone(), &cancelled).unwrap();
    }

    assert_eq!(rig.rt.backend.frames[&rig.a1], UPPER_LEFT);
    assert_eq!(rig.rt.backend.frames[&rig.a2], LOWER_LEFT);
    assert_eq!(rig.rt.backend.frames[&rig.b1], FULL_RIGHT);
    let engine = rig.rt.workspaces.engine(WorkspaceId::ONE);
    assert_eq!(engine.layout(), &initial_layout);
    assert_eq!(engine.model().workspace.slots, initial_slots);
}
