//! On-demand Rune UI child process (`spaceman-agent --ui-host --ui-socket <path>`).
//!
//! Renders Settings, Setup Tour, Workspace HUD, Drag Outline, Desk Switcher, and Window Overlay
//! in a separate process that exits automatically after idle so the always-on headless daemon
//! holds zero `wgpu`/Metal/`IOSurface` memory.

#![allow(unsafe_code)]

use std::{
    cell::{Cell, RefCell},
    io::{BufReader, Read},
    os::unix::net::UnixStream,
    ptr::NonNull,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2_foundation::{NSRunLoop, NSRunLoopCommonModes, NSTimer};
use spaceman::app::{
    UiAction, UiBridge,
    ui_ipc::{DaemonToUi, UI_HOST_FLAG, UI_SOCKET_FLAG, UiToDaemon, read_frame, write_frame},
};

use crate::{
    Ui, apps, deep_link, drag_overlay, hud, onboarding, rules::Doc, switcher, window_overlay,
};

/// Keep `--ui-host` warm for 60 s after the last HUD/overlay hides so bursts of workspace
/// switches stay < 4 ms, then exit cleanly to return 100% of GPU/Metal memory to macOS.
const OVERLAY_IDLE_EXIT: Duration = Duration::from_secs(60);
/// Exit quickly (5 s) after closing Settings when no overlay was recently used.
const SETTINGS_CLOSE_IDLE_EXIT: Duration = Duration::from_secs(5);
/// How often `--ui-host` checks whether it can exit on idle or sync shortcut-practice focus.
const IDLE_CHECK_INTERVAL_SECS: f64 = 1.0;

struct IdleState {
    window: rune::AppHandle<Ui>,
    timer: Retained<NSTimer>,
    last_practice_sent: bool,
}

impl Drop for IdleState {
    fn drop(&mut self) {
        self.timer.invalidate();
    }
}

thread_local! {
    static UI_WRITER: RefCell<Option<Arc<Mutex<UnixStream>>>> = const { RefCell::new(None) };
    static IDLE_STATE: RefCell<Option<IdleState>> = const { RefCell::new(None) };
    /// Earliest instant `--ui-host` is allowed to exit once Settings and all overlays are closed.
    static IDLE_DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) };
    static PRACTICING_LOCAL: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn send_ui_event(event: UiToDaemon) {
    UI_WRITER.with(|slot| {
        if let Ok(guard) = slot.try_borrow()
            && let Some(writer) = guard.as_ref()
            && let Ok(mut stream) = writer.lock()
        {
            drop(write_frame(&mut *stream, &event));
        }
    });
}

pub(super) fn set_shortcut_practice_local(practicing: bool) {
    PRACTICING_LOCAL.with(|slot| slot.set(practicing));
    let active = practicing && super::setup_window_is_key();
    send_ui_event(UiToDaemon::ShortcutPractice(active));
}

pub(super) fn note_settings_closed() {
    let target = Instant::now() + SETTINGS_CLOSE_IDLE_EXIT;
    IDLE_DEADLINE.with(|slot| {
        let next = match slot.get() {
            Some(existing) if existing > target => existing,
            _ => target,
        };
        slot.set(Some(next));
    });
}

fn note_overlay_activity() {
    let target = Instant::now() + OVERLAY_IDLE_EXIT;
    IDLE_DEADLINE.with(|slot| {
        let next = match slot.get() {
            Some(existing) if existing > target => existing,
            _ => target,
        };
        slot.set(Some(next));
    });
}

pub fn maybe_run() -> bool {
    if std::env::args().nth(1).as_deref() != Some(UI_HOST_FLAG) {
        return false;
    }
    let mut args = std::env::args().skip(2);
    let socket = args
        .next()
        .filter(|flag| flag == UI_SOCKET_FLAG)
        .and_then(|_| args.next());
    let Some(socket) = socket else {
        std::process::exit(2);
    };
    if let Err(error) = run(&socket) {
        drop(std::io::Write::write_all(
            &mut std::io::stderr(),
            format!("Spaceman UI host failed: {error}\n").as_bytes(),
        ));
        std::process::exit(1);
    }
    true
}

fn live_app(
    bridge: UiBridge,
    initial_tour: Option<onboarding::Step>,
    accessibility: bool,
    initial_target: Option<spaceman::deep_link::OpenTarget>,
    open_at_launch: bool,
) -> rune::App<Ui> {
    let doc = Doc::load();
    let initial_hud = doc.hud();
    let initial_style = doc.hud_style();
    let initial_position = doc.hud_position();
    let hud_bridge = bridge.clone();
    let mut app = crate::base_app()
        .init(move || {
            Ui::load_live(
                doc,
                bridge,
                initial_tour,
                accessibility,
                initial_target,
                open_at_launch,
            )
        })
        .on_reopen(crate::on_reopen)
        .on_open_url(deep_link::on_open_url);
    let overlay_apps = apps::SharedCatalog::default();
    let overlay_bridge = hud_bridge.clone();
    let send: window_overlay::CommandSink = Arc::new(move |command| {
        overlay_bridge.send(UiAction::WindowOverlay(command));
    });
    let overlay = window_overlay::install(&mut app, overlay_apps.clone(), &send);
    let drag_overlay = drag_overlay::install(&mut app);
    let switcher_bridge = hud_bridge.clone();
    let switcher_send: switcher::CommandSink = Arc::new(move |action| match action {
        switcher::SwitcherAction::Hover(selection) => {
            switcher_bridge.send(UiAction::SwitcherHover(selection));
        }
        switcher::SwitcherAction::Commit(selection) => {
            switcher_bridge.send(UiAction::SwitcherCommit(selection));
        }
        switcher::SwitcherAction::Drop(drop) => {
            switcher_bridge.send(UiAction::SwitcherDrop(drop));
        }
    });
    let switcher_driver = switcher::install(&mut app, overlay_apps.clone(), &switcher_send);
    let hud_sink = Arc::new(hud::LiveHudSink::new(hud_bridge, app.handle()));
    let hud_driver = hud::install(
        &mut app,
        initial_hud,
        initial_style,
        initial_position,
        overlay_apps,
        hud_sink,
    );
    app.handle().update_if(move |ui, _| {
        ui.attach_drivers(hud_driver, overlay, drag_overlay, switcher_driver);
        false
    });
    app
}

pub fn run(socket_path: &str) -> Result<(), String> {
    let stream = UnixStream::connect(socket_path)
        .map_err(|error| format!("could not connect to daemon UI socket {socket_path}: {error}"))?;
    let reader_stream = stream
        .try_clone()
        .map_err(|error| format!("could not clone UI socket stream: {error}"))?;
    let writer = Arc::new(Mutex::new(stream));
    UI_WRITER.with(|slot| *slot.borrow_mut() = Some(Arc::clone(&writer)));

    let writer_for_bridge = Arc::clone(&writer);
    let bridge = UiBridge::detached(Arc::new(move |action| {
        if let Ok(mut stream) = writer_for_bridge.lock() {
            drop(write_frame(&mut *stream, &UiToDaemon::Action(action)));
        }
    }));

    let accessibility = spaceman::macos::accessibility_trusted();
    let initial_tour = crate::onboarding::launch_step(accessibility);
    let open_at_launch = initial_tour.is_some() || !accessibility;

    let mut app = live_app(
        bridge.clone(),
        initial_tour,
        accessibility,
        None,
        open_at_launch,
    )
    .args(Vec::new())
    .accessory();
    app = if open_at_launch {
        app.keep_running()
    } else {
        app.windowless()
    };
    let window = app.handle();
    if open_at_launch {
        window.set_dock_icon(true);
    }

    // Start with a grace deadline in case the daemon spawned us for a quick HUD event.
    note_overlay_activity();

    let window_for_init = window.clone();
    window.update_if(move |_, _| {
        install_idle_timer(window_for_init);
        false
    });

    spawn_parent_death_watcher(window.clone());
    spawn_daemon_reader(reader_stream, bridge, window);

    let result = app.try_run();
    drop(IDLE_STATE.with(|slot| slot.borrow_mut().take()));
    UI_WRITER.with(|slot| *slot.borrow_mut() = None);
    result
}

fn spawn_parent_death_watcher(window: rune::AppHandle<Ui>) {
    drop(
        thread::Builder::new()
            .name("spaceman-ui-parent-watch".into())
            .spawn(move || {
                let mut stdin = std::io::stdin().lock();
                let mut buf = [0u8; 16];
                loop {
                    match stdin.read(&mut buf) {
                        Ok(0) | Err(_) => {
                            window.quit();
                            break;
                        }
                        Ok(_) => {}
                    }
                }
            }),
    );
}

fn spawn_daemon_reader(stream: UnixStream, bridge: UiBridge, window: rune::AppHandle<Ui>) {
    drop(
        thread::Builder::new()
            .name("spaceman-ui-daemon-reader".into())
            .spawn(move || {
                let mut reader = BufReader::new(stream);
                while let Ok(Some(msg)) = read_frame::<_, DaemonToUi>(&mut reader) {
                    match msg {
                        DaemonToUi::News(news) => {
                            let news = *news;
                            let wakes_overlay = news.requires_ui_launch();
                            bridge.push_news(news);
                            if wakes_overlay {
                                window.update_if(|_, _| {
                                    note_overlay_activity();
                                    false
                                });
                            }
                        }
                        DaemonToUi::OpenSettings => {
                            let win = window.clone();
                            window.update_if(move |_, _| {
                                super::bring_window_forward(&win);
                                false
                            });
                        }
                        DaemonToUi::OpenTarget(target) => {
                            let win = window.clone();
                            window.update_if(move |ui, tx| {
                                tx.instant();
                                ui.open_target(target);
                                super::bring_window_forward(&win);
                                true
                            });
                        }
                        DaemonToUi::OpenSetup => {
                            let win = window.clone();
                            window.update_if(move |ui, _| {
                                ui.start_tour();
                                super::bring_window_forward(&win);
                                true
                            });
                        }
                        DaemonToUi::OpenArrange => {
                            let win = window.clone();
                            window.update_if(move |ui, _| {
                                ui.open_arrange_preview();
                                super::bring_window_forward(&win);
                                true
                            });
                        }
                        DaemonToUi::Quit => {
                            window.quit();
                            return;
                        }
                    }
                }
                window.quit();
            }),
    );
}

fn install_idle_timer(window: rune::AppHandle<Ui>) {
    let block = RcBlock::new(|_: NonNull<NSTimer>| {
        autoreleasepool(|_| check_idle_and_practice());
    });
    // SAFETY: Scheduled on the main thread's run loop; the block touches only main-thread state.
    let timer = unsafe {
        NSTimer::scheduledTimerWithTimeInterval_repeats_block(
            IDLE_CHECK_INTERVAL_SECS,
            true,
            &block,
        )
    };
    timer.setTolerance(0.2);
    // SAFETY: `mainRunLoop` and `NSRunLoopCommonModes` are valid on the main thread.
    unsafe {
        NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
    }
    IDLE_STATE.with(|slot| {
        *slot.borrow_mut() = Some(IdleState {
            window,
            timer,
            last_practice_sent: false,
        });
    });
}

fn check_idle_and_practice() {
    let window = IDLE_STATE.with(|slot| {
        let mut guard = slot.borrow_mut();
        let state = guard.as_mut()?;
        let practicing = PRACTICING_LOCAL.with(Cell::get) && super::setup_window_is_key();
        if practicing != state.last_practice_sent {
            state.last_practice_sent = practicing;
            send_ui_event(UiToDaemon::ShortcutPractice(practicing));
        }
        Some(state.window.clone())
    });
    let Some(window) = window else {
        return;
    };
    let win_for_quit = window.clone();
    window.update_if(move |ui, _| {
        if ui.is_window_open() {
            // Keep alive indefinitely while Settings or Setup Tour is open.
            IDLE_DEADLINE.with(|slot| slot.set(None));
            return false;
        }
        if ui.overlays_active() {
            note_overlay_activity();
            return false;
        }
        let now = Instant::now();
        let due = IDLE_DEADLINE.with(|slot| match slot.get() {
            Some(deadline) => now >= deadline,
            None => {
                slot.set(Some(now + SETTINGS_CLOSE_IDLE_EXIT));
                false
            }
        });
        if due {
            win_for_quit.quit();
        }
        false
    });
}
