//! Headless macOS AppKit daemon host + on-demand `--ui-host` Rune UI child coordinator.
//!
//! The always-on `spaceman-agent` process runs a pure AppKit/CoreFoundation event loop (status
//! item, global hotkeys, AX observer, worker thread, updater, `control.sock`) with zero Rune,
//! `wgpu`, or Metal initialization. Whenever Settings, Setup Tour, HUD, Drag Outline, Desk
//! Switcher, or Window Overlay is needed, [`ui_process::UiProcessManager`] lazily spawns
//! `spaceman-agent --ui-host` over a `0600` Unix socket; that child exits automatically on idle.

#![allow(unsafe_code)]

mod ui_child;
mod ui_process;

use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    ptr::{self, NonNull},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use block2::RcBlock;
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::{Retained, autoreleasepool},
    runtime::{AnyObject, Bool, NSObject, NSObjectProtocol},
};
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
use objc2_core_foundation::{
    CFRetained, CFRunLoop, CFRunLoopSource, CFRunLoopSourceContext, kCFRunLoopCommonModes,
};
use objc2_foundation::{NSRunLoop, NSRunLoopCommonModes, NSTimer};
use spaceman::app::{
    HostCallbacks, MainThreadAgent, TICK_INTERVAL, TickOutcome, UiBridge,
    ui_ipc::{DaemonToUi, UiToDaemon},
};

use crate::Ui;
use ui_process::UiProcessManager;

pub use ui_child::maybe_run as maybe_run_ui_child;

unsafe extern "C" {
    fn malloc_zone_pressure_relief(zone: *mut c_void, goal: usize) -> usize;
}

/// How often the main loop asks `libmalloc` to purge empty magazines back to macOS.
const PERIODIC_TRIM_INTERVAL: Duration = Duration::from_secs(30);
/// Delay after closing Settings so Rune finishes shrinking/releasing before trimming.
const CLOSE_TRIM_DELAY: Duration = Duration::from_millis(250);
/// Timer coalescing tolerance (5 ms on a 25 ms timer) for lower idle energy impact.
const TIMER_TOLERANCE_SECS: f64 = 0.005;

/// Thread-safe handle to signal the main `CFRunLoopSource` from any thread.
struct SharedWake {
    run_loop: CFRetained<CFRunLoop>,
    source: CFRetained<CFRunLoopSource>,
}

// SAFETY: `CFRunLoopSourceSignal` and `CFRunLoopWakeUp` are documented by Apple as thread-safe.
unsafe impl Send for SharedWake {}
// SAFETY: `CFRunLoopSourceSignal` and `CFRunLoopWakeUp` are documented by Apple as thread-safe.
unsafe impl Sync for SharedWake {}

impl SharedWake {
    fn signal(&self) {
        self.source.signal();
        self.run_loop.wake_up();
    }
}

static SHARED_WAKE: Mutex<Option<SharedWake>> = Mutex::new(None);
static DAEMON_RECORDING: AtomicBool = AtomicBool::new(false);
static DAEMON_PRACTICING: AtomicBool = AtomicBool::new(false);
static DAEMON_SAVED_SHORTCUTS: Mutex<Option<spaceman::shortcuts::Shortcuts>> = Mutex::new(None);

/// Version-0 `CFRunLoopSource` installed on a run loop so hotkeys, worker completions, and UI IPC
/// wake the loop immediately without waiting for the 25 ms `NSTimer`.
struct WakeSource {
    run_loop: CFRetained<CFRunLoop>,
    source: CFRetained<CFRunLoopSource>,
}

impl WakeSource {
    fn install_on(
        run_loop: CFRetained<CFRunLoop>,
        perform: unsafe extern "C-unwind" fn(*mut c_void),
    ) -> Result<Self, String> {
        let mut context = CFRunLoopSourceContext {
            version: 0,
            info: ptr::null_mut(),
            retain: None,
            release: None,
            copyDescription: None,
            equal: None,
            hash: None,
            schedule: None,
            cancel: None,
            perform: Some(perform),
        };
        // SAFETY: `context` is a valid version-0 `CFRunLoopSourceContext` with null `info` and
        // `perform` pointing to a static C-unwind function. `CFRunLoopSourceCreate` copies the
        // context struct during creation.
        let source = unsafe { CFRunLoopSource::new(None, 0, &raw mut context) }
            .ok_or_else(|| "could not create fast-path run loop source".to_owned())?;
        // SAFETY: `kCFRunLoopCommonModes` is a static Core Foundation mode constant.
        run_loop.add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
        Ok(Self { run_loop, source })
    }

    #[cfg(test)]
    fn signal(&self) {
        self.source.signal();
        self.run_loop.wake_up();
    }
}

impl Drop for WakeSource {
    fn drop(&mut self) {
        // SAFETY: `kCFRunLoopCommonModes` is a static Core Foundation mode constant.
        self.run_loop
            .remove_source(Some(&self.source), unsafe { kCFRunLoopCommonModes });
        self.source.invalidate();
    }
}

/// Owns the main run loop's fast-path `WakeSource` and clears global wake state on drop.
struct MainWake {
    _source: WakeSource,
}

impl MainWake {
    fn install() -> Result<Self, String> {
        let main =
            CFRunLoop::main().ok_or_else(|| "the main run loop is unavailable".to_owned())?;
        let wake = WakeSource::install_on(main.clone(), wake_perform)?;
        if let Ok(mut slot) = SHARED_WAKE.lock() {
            *slot = Some(SharedWake {
                run_loop: main,
                source: wake.source.clone(),
            });
        }
        Ok(Self { _source: wake })
    }
}

impl Drop for MainWake {
    fn drop(&mut self) {
        if let Ok(mut slot) = SHARED_WAKE.lock() {
            *slot = None;
        }
        FAST_WAKE_DEFERRED.with(|deferred| deferred.set(false));
    }
}

struct DelegateIvars {
    ui: UiProcessManager,
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "SpacemanDaemonDelegate"]
    #[ivars = DelegateIvars]
    struct DaemonDelegate;

    unsafe impl NSObjectProtocol for DaemonDelegate {}

    impl DaemonDelegate {
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn should_handle_reopen(
            &self,
            _app: *mut AnyObject,
            _has_visible_windows: Bool,
        ) -> Bool {
            drop(self.ivars().ui.send(DaemonToUi::OpenSettings, true));
            Bool::YES
        }
    }
);

impl DaemonDelegate {
    fn new(mtm: MainThreadMarker, ui: UiProcessManager) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DelegateIvars { ui });
        // SAFETY: `init` on `NSObject` subclass with initialized ivars on the main thread.
        unsafe { msg_send![super(this), init] }
    }
}

struct PumpState {
    agent: MainThreadAgent,
    bridge: UiBridge,
    ui: UiProcessManager,
    timer: Retained<NSTimer>,
    _wake: MainWake,
}

impl Drop for PumpState {
    fn drop(&mut self) {
        self.timer.invalidate();
        self.ui.shutdown();
    }
}

thread_local! {
    static PUMP: RefCell<Option<PumpState>> = const { RefCell::new(None) };
    /// Set if the fast-path `CFRunLoopSource` fires while `PUMP` is already mutably borrowed
    /// (for example inside a nested AppKit run loop). Re-signaled once the outer borrow ends.
    static FAST_WAKE_DEFERRED: Cell<bool> = const { Cell::new(false) };
    /// Scheduled one-shot `malloc_zone_pressure_relief` deadline.
    static MEMORY_TRIM_AT: Cell<Option<Instant>> = const { Cell::new(None) };
    /// Last periodic `malloc_zone_pressure_relief` timestamp.
    static LAST_MEMORY_TRIM: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Schedules a `malloc_zone_pressure_relief` pass once the current UI teardown settles.
pub fn schedule_memory_trim() {
    MEMORY_TRIM_AT.with(|slot| slot.set(Some(Instant::now() + CLOSE_TRIM_DELAY)));
}

/// Records that the Settings window closed so `--ui-host` can exit after its short grace period.
pub fn note_settings_closed() {
    ui_child::note_settings_closed();
}

fn maybe_trim_malloc_zones() {
    let now = Instant::now();
    let scheduled_due = MEMORY_TRIM_AT.with(|slot| {
        if slot.get().is_some_and(|deadline| now >= deadline) {
            slot.set(None);
            true
        } else {
            false
        }
    });
    let periodic_due = LAST_MEMORY_TRIM.with(|slot| {
        slot.get()
            .is_none_or(|last| now.duration_since(last) >= PERIODIC_TRIM_INTERVAL)
    });
    if scheduled_due || periodic_due {
        // SAFETY: Passing NULL trims all default macOS malloc zones with goal=0 (purge as much
        // unused memory as possible), as documented in `<malloc/malloc.h>`.
        unsafe {
            malloc_zone_pressure_relief(ptr::null_mut(), 0);
        }
        LAST_MEMORY_TRIM.with(|slot| slot.set(Some(now)));
    }
}

/// Holds the global hotkeys off while Settings › Shortcuts records a chord, so pressing one
/// reaches the recorder instead of moving windows.
pub fn set_shortcut_recording(recording: bool) {
    ui_child::send_ui_event(UiToDaemon::ShortcutRecording(recording));
}

/// Holds the global hotkeys off while the setup tour's Try it step is showing and its window has
/// the keyboard.
pub fn set_shortcut_practice(practicing: bool) {
    ui_child::set_shortcut_practice_local(practicing);
}

/// Whether the Settings window, which the setup tour draws in, is the key window.
pub(super) fn setup_window_is_key() -> bool {
    MainThreadMarker::new().is_some_and(|mtm| {
        NSApplication::sharedApplication(mtm)
            .keyWindow()
            .is_some_and(|window| window.title().to_string() == "Spaceman")
    })
}

/// Registers a `[shortcuts]` table Settings saved, without waiting for the config probe.
pub fn shortcuts_saved(shortcuts: spaceman::shortcuts::Shortcuts) {
    ui_child::send_ui_event(UiToDaemon::ShortcutsSaved(shortcuts));
}

pub fn bring_window_forward(window: &rune::AppHandle<Ui>) {
    window.update_if(|ui, _| {
        ui.on_open();
        false
    });
    window.set_dock_icon(true);
    if let Some(mtm) = MainThreadMarker::new() {
        move_settings_to_active_space(mtm);
        NSApplication::sharedApplication(mtm).activate();
    }
    window.open();
}

/// Lets an already-open Settings window come to the desktop (Space) in use when Spaceman
/// activates, instead of macOS switching to the desktop it was left on.
fn move_settings_to_active_space(mtm: MainThreadMarker) {
    use objc2_app_kit::NSWindowCollectionBehavior;
    for window in NSApplication::sharedApplication(mtm).windows().iter() {
        if window.title().to_string() != "Spaceman" {
            continue;
        }
        let behavior = window.collectionBehavior();
        if !behavior.contains(NSWindowCollectionBehavior::MoveToActiveSpace) {
            window.setCollectionBehavior(behavior | NSWindowCollectionBehavior::MoveToActiveSpace);
        }
    }
}

/// Keeps the setup window above other apps' windows without activating it, so the Try it
/// step stays in view while its shortcuts bring real windows forward. Off puts it back.
pub fn float_setup_window(floating: bool) {
    use objc2_app_kit::{NSFloatingWindowLevel, NSNormalWindowLevel};
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let level = if floating {
        NSFloatingWindowLevel
    } else {
        NSNormalWindowLevel
    };
    for window in NSApplication::sharedApplication(mtm).windows().iter() {
        let ours = window.title().to_string() == "Spaceman";
        if ours && window.level() != level && (floating || window.level() == NSFloatingWindowLevel)
        {
            window.setLevel(level);
        }
    }
}

fn launch_links() -> Vec<spaceman::deep_link::DeepLink> {
    std::env::args()
        .skip(1)
        .filter(|arg| arg.contains("://"))
        .filter_map(|arg| match spaceman::deep_link::parse_url(&arg) {
            Ok(link) => Some(link),
            Err(error) => {
                let line = format!("spaceman: ignored launch deep link ({error})\n");
                drop(std::io::Write::write_all(
                    &mut std::io::stderr().lock(),
                    line.as_bytes(),
                ));
                None
            }
        })
        .collect()
}

pub fn run() -> Result<(), String> {
    let links = launch_links();
    let (prepared, bridge) = match spaceman::app::prepare() {
        Ok(ready) => ready,
        Err(error) => {
            if !links.is_empty() {
                let mut forwarded = false;
                for link in &links {
                    if spaceman::control::send(&["open".into(), link.canonical_url()]).is_ok() {
                        forwarded = true;
                    }
                }
                if forwarded {
                    return Ok(());
                }
            }
            return Err(error);
        }
    };
    let mtm = MainThreadMarker::new().ok_or("Spaceman daemon must run on the main thread")?;
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

    let bridge_for_ipc = bridge.clone();
    let ui = UiProcessManager::start(Arc::new(move |event| match event {
        UiToDaemon::Action(action) => {
            bridge_for_ipc.send(action);
            signal_fast_wake();
        }
        UiToDaemon::ShortcutRecording(recording) => {
            DAEMON_RECORDING.store(recording, Ordering::Release);
            signal_fast_wake();
        }
        UiToDaemon::ShortcutPractice(practicing) => {
            DAEMON_PRACTICING.store(practicing, Ordering::Release);
            signal_fast_wake();
        }
        UiToDaemon::ShortcutsSaved(shortcuts) => {
            if let Ok(mut slot) = DAEMON_SAVED_SHORTCUTS.lock() {
                *slot = Some(shortcuts);
            }
            signal_fast_wake();
        }
        UiToDaemon::OpenUrl(url) => {
            if let Ok(link) = spaceman::deep_link::parse_url(&url) {
                drop(spaceman::control::send(&[
                    "open".into(),
                    link.canonical_url(),
                ]));
            }
        }
    }))?;

    let delegate = DaemonDelegate::new(mtm, ui.clone());
    // SAFETY: `delegate` is kept alive for the entire duration of `app.run()` below.
    unsafe {
        let _: () = msg_send![&app, setDelegate: &*delegate];
    }

    let wake = MainWake::install()?;
    let ui_settings = ui.clone();
    let ui_target = ui.clone();
    let ui_setup = ui.clone();
    let ui_arrange = ui.clone();
    let callbacks = HostCallbacks {
        open_settings: Box::new(move || ui_settings.send(DaemonToUi::OpenSettings, true)),
        open_target: Box::new(move |target| ui_target.send(DaemonToUi::OpenTarget(target), true)),
        open_setup: Box::new(move || ui_setup.send(DaemonToUi::OpenSetup, true)),
        open_arrange: Box::new(move || ui_arrange.send(DaemonToUi::OpenArrange, true)),
        save_hud: Box::new(|enabled| {
            let mut doc = crate::rules::Doc::load();
            doc.set_hud(enabled);
            doc.save()
        }),
        wake_main_loop: Arc::new(signal_fast_wake),
    };

    let initial_target = links.last().map(spaceman::deep_link::DeepLink::resolve);
    let accessibility = spaceman::macos::accessibility_trusted();
    let initial_tour = crate::onboarding::launch_step(accessibility);
    let open_at_launch = initial_tour.is_some() || !accessibility || initial_target.is_some();

    let agent = prepared.start_main_thread(callbacks, initial_tour.is_some())?;
    bridge.set_waker(Arc::new(signal_fast_wake));

    if let Some(target) = initial_target {
        drop(ui.send(DaemonToUi::OpenTarget(target), true));
    } else if open_at_launch {
        drop(ui.send(DaemonToUi::OpenSettings, true));
    }

    let block = RcBlock::new(|_: NonNull<NSTimer>| {
        autoreleasepool(|_| run_pump(false));
    });
    // SAFETY: Scheduled on the main thread's run loop; the block touches only main-thread state.
    let timer = unsafe {
        NSTimer::scheduledTimerWithTimeInterval_repeats_block(
            TICK_INTERVAL.as_secs_f64(),
            true,
            &block,
        )
    };
    timer.setTolerance(TIMER_TOLERANCE_SECS);
    // SAFETY: `mainRunLoop` and `NSRunLoopCommonModes` are valid on the main thread.
    unsafe {
        NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
    }
    PUMP.with(|slot| {
        *slot.borrow_mut() = Some(PumpState {
            agent,
            bridge,
            ui,
            timer,
            _wake: wake,
        });
    });

    // Pure AppKit run loop — zero Rune/wgpu/Metal initialized in the daemon process.
    app.run();
    drop(PUMP.with(|slot| slot.borrow_mut().take()));
    drop(delegate);
    Ok(())
}

fn signal_fast_wake() {
    if let Ok(guard) = SHARED_WAKE.lock()
        && let Some(wake) = guard.as_ref()
    {
        wake.signal();
    }
}

unsafe extern "C-unwind" fn wake_perform(_info: *mut c_void) {
    autoreleasepool(|_| run_pump(true));
}

enum PumpAttempt {
    Reentered,
    Ran(Option<TickOutcome>),
}

fn run_pump(fast_only: bool) {
    let attempt = PUMP.with(|slot| {
        let Ok(mut guard) = slot.try_borrow_mut() else {
            if fast_only {
                FAST_WAKE_DEFERRED.with(|deferred| deferred.set(true));
            }
            return PumpAttempt::Reentered;
        };
        let Some(state) = guard.as_mut() else {
            return PumpAttempt::Ran(None);
        };
        let recording = DAEMON_RECORDING.load(Ordering::Acquire);
        let practicing = DAEMON_PRACTICING.load(Ordering::Acquire);
        let saved = DAEMON_SAVED_SHORTCUTS
            .lock()
            .ok()
            .and_then(|mut slot| slot.take());
        if let Some(shortcuts) = saved {
            state.agent.apply_shortcuts(shortcuts);
        }
        state.agent.hold_hotkeys(recording, practicing);
        let outcome = if fast_only {
            state.agent.drain_fast_actions()
        } else {
            state.agent.tick()
        };
        let news = state.bridge.take_news();
        if !news.is_empty() {
            let spawn = news.requires_ui_launch();
            drop(state.ui.send(DaemonToUi::News(Box::new(news)), spawn));
        }
        if !fast_only {
            state.ui.reap_exited();
        }
        PumpAttempt::Ran(Some(outcome))
    });
    let PumpAttempt::Ran(outcome) = attempt else {
        return;
    };
    if handle_outcome(outcome) {
        return;
    }
    if FAST_WAKE_DEFERRED.with(|deferred| deferred.replace(false)) {
        signal_fast_wake();
    }
    if !fast_only {
        maybe_trim_malloc_zones();
    }
}

fn handle_outcome(outcome: Option<TickOutcome>) -> bool {
    match outcome {
        Some(TickOutcome::Continue) | None => false,
        Some(TickOutcome::Quit) => {
            if let Some(state) = PUMP.with(|slot| slot.borrow_mut().take()) {
                drop(state);
            }
            spaceman::app::allow_immediate_termination();
            if let Some(mtm) = MainThreadMarker::new() {
                NSApplication::sharedApplication(mtm).terminate(None);
            }
            true
        }
        Some(TickOutcome::TerminateAppKit) => {
            if let Some(state) = PUMP.with(|slot| slot.borrow_mut().take()) {
                drop(state);
            }
            spaceman::app::finish_appkit_termination();
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        time::{Duration, Instant},
    };

    use objc2_core_foundation::kCFRunLoopDefaultMode;

    use super::*;

    static TEST_PERFORM_COUNT: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C-unwind" fn test_perform(_info: *mut c_void) {
        TEST_PERFORM_COUNT.fetch_add(1, Ordering::SeqCst);
    }

    #[test]
    fn wake_source_wakes_run_loop_without_waiting_for_timer() {
        let run_loop = CFRunLoop::current().expect("current thread has a CFRunLoop");
        let wake = WakeSource::install_on(run_loop, test_perform).expect("wake source installs");
        let before = TEST_PERFORM_COUNT.load(Ordering::SeqCst);

        let started = Instant::now();
        wake.signal();
        // SAFETY: `kCFRunLoopDefaultMode` is a static Core Foundation mode constant.
        CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, 0.25, true);
        let elapsed = started.elapsed();

        assert_eq!(TEST_PERFORM_COUNT.load(Ordering::SeqCst), before + 1);
        assert!(
            elapsed < Duration::from_millis(25),
            "expected fast-path wake well under the 25 ms timer, took {elapsed:?}"
        );

        let source = wake.source.clone();
        drop(wake);
        assert!(
            !source.is_valid(),
            "dropping WakeSource must invalidate the CFRunLoopSource"
        );
    }

    #[test]
    fn reentrant_fast_pump_defers_instead_of_panicking() {
        FAST_WAKE_DEFERRED.with(|deferred| deferred.set(false));
        PUMP.with(|slot| {
            let _held = slot.borrow_mut();
            run_pump(true);
        });
        assert!(FAST_WAKE_DEFERRED.with(|deferred| deferred.replace(false)));
    }
}
