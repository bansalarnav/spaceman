//! #878: when returning to a departed macOS desktop where every original tiled
//! window is still present alongside newly arrived window(s), Spaceman restores
//! the saved layout first and places the new window(s) using the normal rules —
//! matching the arrangement produced when the extra window opens right after
//! the restore, and preserving the original split once the extra window closes.
//! Reported by @coygeek.

use super::*;

mod early;

struct PairRig {
    rt: WorkspaceRuntime<FakeBackend>,
    a1: crate::PhysicalWindowId,
    b1: crate::PhysicalWindowId,
    c1: crate::PhysicalWindowId,
}

fn setup_pair(focus_right: bool, custom_left_width: Option<i32>) -> PairRig {
    setup_pair_with_config(focus_right, custom_left_width, Config::default())
}

fn setup_pair_with_config(
    focus_right: bool,
    custom_left_width: Option<i32>,
    config: Config,
) -> PairRig {
    let displays = builtin_display();
    let cancelled = AtomicBool::new(false);
    let a1 = app_win(1, 101);
    let b1 = app_win(2, 201);
    let c1 = app_win(3, 301);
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
            "com.example.AppA",
            &a1.app,
            Some(&a1),
            &[(&a1, spawn)],
        )])),
        ..FakeBackend::default()
    };
    let mut rt = runtime_with_config(backend, config);
    rt.cycle(displays.clone(), &cancelled).unwrap();

    rt.backend.frames.insert(b1.clone(), spawn);
    rt.backend.focused = Some(b1.clone());
    rt.backend.frontmost = Some(b1.app.clone());
    let a1_f = rt.backend.frames[&a1];
    rt.backend.observation = Some(observe(vec![
        app_obs("com.example.AppA", &a1.app, None, &[(&a1, a1_f)]),
        app_obs("com.example.AppB", &b1.app, Some(&b1), &[(&b1, spawn)]),
    ]));
    rt.cycle(displays.clone(), &cancelled).unwrap();

    if let Some(width) = custom_left_width {
        let resized = run_action(
            &mut rt,
            WorkerAction::ResizeTo(crate::Axis::Horizontal, width),
        );
        assert_eq!(resized.failed, 0);
    }

    let focused = if focus_right { &b1 } else { &a1 };
    let (a1_f, b1_f) = (rt.backend.frames[&a1], rt.backend.frames[&b1]);
    rt.backend.focused = Some(focused.clone());
    rt.backend.frontmost = Some(focused.app.clone());
    rt.workspaces.remember_focus(WorkspaceId::ONE, focused);
    rt.backend.observation = Some(observe(vec![
        app_obs(
            "com.example.AppA",
            &a1.app,
            (!focus_right).then_some(&a1),
            &[(&a1, a1_f)],
        ),
        app_obs(
            "com.example.AppB",
            &b1.app,
            focus_right.then_some(&b1),
            &[(&b1, b1_f)],
        ),
    ]));
    rt.cycle(displays, &cancelled).unwrap();

    assert_eq!(
        rt.workspaces.engine(WorkspaceId::ONE).bound_windows(),
        vec![a1.clone(), b1.clone()]
    );
    PairRig { rt, a1, b1, c1 }
}

fn swipe_pair_to_c1(rig: &mut PairRig, trackpad: bool) {
    let c1_frame = rig.rt.backend.frames[&rig.c1];
    transition_to_desktop(
        &mut rig.rt,
        &[rig.a1.clone(), rig.b1.clone()],
        Some(&rig.c1),
        vec![app_obs(
            "com.example.AppC",
            &rig.c1.app,
            Some(&rig.c1),
            &[(&rig.c1, c1_frame)],
        )],
        std::slice::from_ref(&rig.c1),
        trackpad,
    );
}

#[test]
fn extra_window_before_vs_after_restore_matches_and_closing_it_restores_original_pair() {
    for focus_right in [false, true] {
        for same_browser in [true, false] {
            for custom_left_width in [None, Some(1300)] {
                for trackpad in [true, false] {
                    check_before_vs_after_restore(
                        focus_right,
                        same_browser,
                        custom_left_width,
                        trackpad,
                    );
                }
            }
        }
    }
}

fn check_before_vs_after_restore(
    focus_right: bool,
    same_browser: bool,
    custom_left_width: Option<i32>,
    trackpad: bool,
) {
    let displays = builtin_display();
    let cancelled = AtomicBool::new(false);
    let spawn = crate::Rect {
        x: 320,
        y: 180,
        width: 760,
        height: 540,
    };
    let case = format!(
        "focus_right={focus_right}, same_browser={same_browser}, width={custom_left_width:?}, trackpad={trackpad}"
    );

    // Run 1: extra window opens BEFORE the Space return settles (AppB / AppD
    // listed ahead of AppA in the observation, matching #878's incident).
    let mut before = setup_pair(focus_right, custom_left_width);
    let initial_a1 = before.rt.backend.frames[&before.a1];
    let initial_b1 = before.rt.backend.frames[&before.b1];
    let extra = if same_browser {
        app_win(before.b1.app.pid, 202)
    } else {
        app_win(4, 401)
    };
    swipe_pair_to_c1(&mut before, trackpad);

    before.rt.backend.frames.insert(extra.clone(), spawn);
    let (a1_f, b1_f) = (
        before.rt.backend.frames[&before.a1],
        before.rt.backend.frames[&before.b1],
    );
    let before_apps = if same_browser {
        vec![
            app_obs(
                "com.example.AppB",
                &before.b1.app,
                Some(&extra),
                &[(&before.b1, b1_f), (&extra, spawn)],
            ),
            app_obs(
                "com.example.AppA",
                &before.a1.app,
                None,
                &[(&before.a1, a1_f)],
            ),
        ]
    } else {
        vec![
            app_obs(
                "com.example.AppD",
                &extra.app,
                Some(&extra),
                &[(&extra, spawn)],
            ),
            app_obs(
                "com.example.AppB",
                &before.b1.app,
                None,
                &[(&before.b1, b1_f)],
            ),
            app_obs(
                "com.example.AppA",
                &before.a1.app,
                None,
                &[(&before.a1, a1_f)],
            ),
        ]
    };
    transition_to_desktop(
        &mut before.rt,
        std::slice::from_ref(&before.c1),
        Some(&extra),
        before_apps,
        &[before.a1.clone(), before.b1.clone(), extra.clone()],
        trackpad,
    );

    // Run 2: return settles with [a1, b1] first, then `extra` opens right after.
    let mut after = setup_pair(focus_right, custom_left_width);
    swipe_pair_to_c1(&mut after, trackpad);
    let return_focused = if focus_right { &after.b1 } else { &after.a1 };
    let (a1_f, b1_f) = (
        after.rt.backend.frames[&after.a1],
        after.rt.backend.frames[&after.b1],
    );
    transition_to_desktop(
        &mut after.rt,
        std::slice::from_ref(&after.c1),
        Some(return_focused),
        vec![
            app_obs(
                "com.example.AppB",
                &after.b1.app,
                focus_right.then_some(&after.b1),
                &[(&after.b1, b1_f)],
            ),
            app_obs(
                "com.example.AppA",
                &after.a1.app,
                (!focus_right).then_some(&after.a1),
                &[(&after.a1, a1_f)],
            ),
        ],
        &[after.a1.clone(), after.b1.clone()],
        trackpad,
    );

    after.rt.backend.advance(Duration::from_millis(50));
    after.rt.backend.frames.insert(extra.clone(), spawn);
    after.rt.backend.focused = Some(extra.clone());
    after.rt.backend.frontmost = Some(extra.app.clone());
    let (a1_f, b1_f) = (
        after.rt.backend.frames[&after.a1],
        after.rt.backend.frames[&after.b1],
    );
    after.rt.backend.observation = Some(observe(if same_browser {
        vec![
            app_obs(
                "com.example.AppB",
                &after.b1.app,
                Some(&extra),
                &[(&after.b1, b1_f), (&extra, spawn)],
            ),
            app_obs(
                "com.example.AppA",
                &after.a1.app,
                None,
                &[(&after.a1, a1_f)],
            ),
        ]
    } else {
        vec![
            app_obs(
                "com.example.AppD",
                &extra.app,
                Some(&extra),
                &[(&extra, spawn)],
            ),
            app_obs(
                "com.example.AppB",
                &after.b1.app,
                None,
                &[(&after.b1, b1_f)],
            ),
            app_obs(
                "com.example.AppA",
                &after.a1.app,
                None,
                &[(&after.a1, a1_f)],
            ),
        ]
    }));
    after.rt.cycle(displays.clone(), &cancelled).unwrap();

    for win in [&before.a1, &before.b1, &extra] {
        assert_eq!(
            before.rt.backend.frames[win], after.rt.backend.frames[win],
            "{case}: frame mismatch for {win:?}"
        );
    }
    let before_engine = before.rt.workspaces.engine(WorkspaceId::ONE);
    let after_engine = after.rt.workspaces.engine(WorkspaceId::ONE);
    assert_eq!(
        before_engine.bound_windows(),
        after_engine.bound_windows(),
        "{case}"
    );
    assert_eq!(before_engine.layout(), after_engine.layout(), "{case}");
    assert_eq!(
        before_engine.insertion_focus(),
        after_engine.insertion_focus(),
        "{case}"
    );

    // Closing `extra` in Run 1 brings back the exact original [a1, b1] split.
    before.rt.backend.advance(Duration::from_millis(200));
    before.rt.backend.frames.remove(&extra);
    let (a1_f, b1_f) = (
        before.rt.backend.frames[&before.a1],
        before.rt.backend.frames[&before.b1],
    );
    before.rt.backend.focused = Some(before.b1.clone());
    before.rt.backend.frontmost = Some(before.b1.app.clone());
    before.rt.backend.observation = Some(observe(vec![
        app_obs(
            "com.example.AppB",
            &before.b1.app,
            Some(&before.b1),
            &[(&before.b1, b1_f)],
        ),
        app_obs(
            "com.example.AppA",
            &before.a1.app,
            None,
            &[(&before.a1, a1_f)],
        ),
    ]));
    before.rt.cycle(displays, &cancelled).unwrap();

    assert_eq!(
        before
            .rt
            .workspaces
            .engine(WorkspaceId::ONE)
            .bound_windows(),
        vec![before.a1.clone(), before.b1.clone()],
        "{case}"
    );
    assert_eq!(before.rt.backend.frames[&before.a1], initial_a1, "{case}");
    assert_eq!(before.rt.backend.frames[&before.b1], initial_b1, "{case}");
}

#[test]
fn nested_dwindle_and_fullscreen_layout_keep_saved_structure_when_new_window_arrives() {
    let displays = builtin_display();
    let cancelled = AtomicBool::new(false);
    let d1 = app_win(4, 401);
    let d1_spawn = crate::Rect {
        x: 300,
        y: 200,
        width: 700,
        height: 500,
    };

    // 1. Nested Dwindle `(a1 / a2) | b1` with `a1` focused splits `a1` when `d1` arrives
    //    and restores `(a1 / a2) | b1` once `d1` closes.
    let mut rig = setup_826();
    swipe_to_c1(&mut rig, true);
    rig.rt.backend.frames.insert(d1.clone(), d1_spawn);
    let (a1_f, a2_f, b1_f) = (
        rig.rt.backend.frames[&rig.a1],
        rig.rt.backend.frames[&rig.a2],
        rig.rt.backend.frames[&rig.b1],
    );
    transition_to_desktop(
        &mut rig.rt,
        std::slice::from_ref(&rig.c1),
        Some(&d1),
        vec![
            app_obs("com.example.AppD", &d1.app, Some(&d1), &[(&d1, d1_spawn)]),
            app_obs("com.example.AppB", &rig.b1.app, None, &[(&rig.b1, b1_f)]),
            app_obs(
                "com.example.AppA",
                &rig.a1.app,
                None,
                &[(&rig.a1, a1_f), (&rig.a2, a2_f)],
            ),
        ],
        &[rig.a1.clone(), rig.a2.clone(), rig.b1.clone(), d1.clone()],
        true,
    );
    assert_eq!(
        rig.rt.backend.frames[&rig.a1],
        crate::Rect {
            x: 0,
            y: 39,
            width: 514,
            height: 645,
        }
    );
    assert_eq!(
        rig.rt.backend.frames[&d1],
        crate::Rect {
            x: 514,
            y: 39,
            width: 514,
            height: 645,
        }
    );
    assert_eq!(rig.rt.backend.frames[&rig.a2], LOWER_LEFT);
    assert_eq!(rig.rt.backend.frames[&rig.b1], FULL_RIGHT);

    rig.rt.backend.advance(Duration::from_millis(200));
    rig.rt.backend.frames.remove(&d1);
    let (a1_f, a2_f, b1_f) = (
        rig.rt.backend.frames[&rig.a1],
        rig.rt.backend.frames[&rig.a2],
        rig.rt.backend.frames[&rig.b1],
    );
    rig.rt.backend.focused = Some(rig.a1.clone());
    rig.rt.backend.frontmost = Some(rig.a1.app.clone());
    rig.rt.backend.observation = Some(observe(vec![
        app_obs(
            "com.example.AppA",
            &rig.a1.app,
            Some(&rig.a1),
            &[(&rig.a1, a1_f), (&rig.a2, a2_f)],
        ),
        app_obs("com.example.AppB", &rig.b1.app, None, &[(&rig.b1, b1_f)]),
    ]));
    rig.rt.cycle(displays.clone(), &cancelled).unwrap();
    assert_eq!(rig.rt.backend.frames[&rig.a1], UPPER_LEFT);
    assert_eq!(rig.rt.backend.frames[&rig.a2], LOWER_LEFT);
    assert_eq!(rig.rt.backend.frames[&rig.b1], FULL_RIGHT);

    // 2. Fullscreen Layout (`Monocle`) stays in Monocle when `d1` arrives on return,
    //    surfaces the Fullscreen HUD for the newly joined tile, and preserves the split.
    let mut rig = setup_826();
    assert_eq!(
        run_action(&mut rig.rt, WorkerAction::ToggleFullscreenLayout).failed,
        0
    );
    swipe_to_c1(&mut rig, true);
    assert_eq!(
        run_action(&mut rig.rt, WorkerAction::ToggleFullscreenLayout).failed,
        0
    );
    assert!(!rig.rt.workspaces.deck(WorkspaceId::ONE).is_monocle());

    rig.rt.backend.frames.insert(d1.clone(), d1_spawn);
    let (a1_f, a2_f, b1_f) = (
        rig.rt.backend.frames[&rig.a1],
        rig.rt.backend.frames[&rig.a2],
        rig.rt.backend.frames[&rig.b1],
    );
    let status = transition_to_desktop(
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
            app_obs("com.example.AppB", &rig.b1.app, None, &[(&rig.b1, b1_f)]),
        ],
        &[rig.a1.clone(), rig.a2.clone(), rig.b1.clone(), d1.clone()],
        true,
    );
    assert!(rig.rt.workspaces.deck(WorkspaceId::ONE).is_monocle());
    assert!(matches!(
        status.hud.map(|hud| hud.kind),
        Some(UiHudKind::Fullscreen { enabled: true })
    ));
    assert_stacked(rig.rt.backend.frames[&d1], BUILTIN);

    assert_eq!(
        run_action(&mut rig.rt, WorkerAction::ToggleFullscreenLayout).failed,
        0
    );
    rig.rt.backend.frames.remove(&d1);
    let (a1_f, a2_f, b1_f) = (
        rig.rt.backend.frames[&rig.a1],
        rig.rt.backend.frames[&rig.a2],
        rig.rt.backend.frames[&rig.b1],
    );
    rig.rt.backend.focused = Some(rig.a1.clone());
    rig.rt.backend.frontmost = Some(rig.a1.app.clone());
    rig.rt.backend.observation = Some(observe(vec![
        app_obs(
            "com.example.AppA",
            &rig.a1.app,
            Some(&rig.a1),
            &[(&rig.a1, a1_f), (&rig.a2, a2_f)],
        ),
        app_obs("com.example.AppB", &rig.b1.app, None, &[(&rig.b1, b1_f)]),
    ]));
    rig.rt.cycle(displays, &cancelled).unwrap();
    assert_eq!(rig.rt.backend.frames[&rig.a1], UPPER_LEFT);
    assert_eq!(rig.rt.backend.frames[&rig.a2], LOWER_LEFT);
    assert_eq!(rig.rt.backend.frames[&rig.b1], FULL_RIGHT);
}
