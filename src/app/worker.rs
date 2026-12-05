use super::*;

const CONFIG_STAT_INTERVAL: Duration = Duration::from_millis(250);

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_worker(
    commands: Receiver<WorkerCommand>,
    results: Sender<WorkerResult>,
    cancelled: Arc<AtomicBool>,
    worker_wake: Arc<std::sync::OnceLock<HotkeyWake>>,
    scope: ManagementScope,
    parked: HashMap<crate::PhysicalWindowId, crate::Rect>,
    config: Config,
    workspace_state: Option<crate::workspace::WorkspaceState>,
    bridge: UiBridge,
) {
    thread::spawn(move || {
        let mut config_stamp = crate::config::modified();
        let mut last_config_check = Instant::now();
        let restore_on_start = workspace_state.is_none();
        let mut runtime = objc2::rc::autoreleasepool(|_| {
            let mut runtime = WorkspaceRuntime::new(scope, parked, config, workspace_state);
            runtime.restore_window_memory(load_window_memory());
            runtime.journal_start(!restore_on_start);
            // Windows still parked afterwards are retried by the paused loop's
            // restore or, while tiling, by each cycle's unowned-window recovery.
            if restore_on_start {
                let requested = runtime.parked.len();
                let failed = runtime.restore_all();
                if requested > 0 {
                    runtime.journal_restore("startup without saved workspaces", requested, failed);
                }
            }
            runtime
        });
        while let Ok(command) = commands.recv() {
            // Do not clear `cancelled` here: the main thread resets it when
            // draining the previous result before dispatching the next command.
            // Clearing it on dequeue would race with a preemption or pause
            // requested between `send()` and `recv()`.
            let now = Instant::now();
            if now.saturating_duration_since(last_config_check) >= CONFIG_STAT_INTERVAL {
                last_config_check = now;
                let stamp = crate::config::modified();
                if stamp != config_stamp {
                    config_stamp = stamp;
                    match Config::load() {
                        Ok(config) => {
                            runtime.replace_config(config);
                            log_event!("reloaded config");
                        }
                        Err(error) => log_event!("kept the previous config: {error}"),
                    }
                }
            }
            let label = command.label();
            let started = Instant::now();
            let Some(result) = objc2::rc::autoreleasepool(|_| runtime.execute(command, &cancelled))
            else {
                return;
            };
            if let Some(kept) = runtime.take_undo_kept()
                && let Some(message) = arrange::undo_partial_restore_message(kept)
            {
                bridge.publish_toast(UiHudToast::paused(message));
                bridge.publish_undo_kept(kept);
            }
            let elapsed = started.elapsed();
            if elapsed >= SLOW_WORKER_COMMAND {
                log_event!(
                    "slow worker command: {label} took {}ms",
                    elapsed.as_millis()
                );
            }
            if results.send(result).is_err() {
                return;
            }
            // Wake the main run loop immediately so chained or preempted
            // hotkeys/hover actions dispatch without waiting for the 25 ms timer.
            if let Some(wake) = worker_wake.get() {
                wake();
            }
        }
    });
}
