use std::time::Instant;

use spaceman::{
    AppInstanceId, AppObservation, Engine, NativeObservation, ObservedApplication, ObservedWindow,
    PhysicalWindowId, Rect, Settings, WorkspaceId, Workspaces,
};

fn build_observation(cycle: u64, app_count: usize, windows_per_app: usize) -> NativeObservation {
    let mut applications = Vec::with_capacity(app_count);
    for a in 0..app_count {
        let app = AppInstanceId {
            pid: (1000 + a) as i32,
            launched_at: 100 + a as u64,
        };
        let mut windows = Vec::with_capacity(windows_per_app);
        for w in 0..windows_per_app {
            let wid = (a * 1000 + w + 1) as u32;
            windows.push(ObservedWindow {
                id: PhysicalWindowId {
                    app: app.clone(),
                    window_id: wid,
                },
                frame: Rect {
                    x: (w as i32) * 10,
                    y: 0,
                    width: 100,
                    height: 1000,
                },
                resizable: true,
                title: None,
                document: None,
            });
        }
        let focused = windows.first().map(|w| w.id.clone());
        applications.push(AppObservation::Complete {
            app: ObservedApplication {
                id: app,
                bundle_id: format!("com.example.app{a}"),
            },
            focused,
            windows,
        });
    }
    NativeObservation {
        cycle,
        applications,
        mouse_down: false,
    }
}

fn measure_median_us(iterations: usize, mut f: impl FnMut()) -> f64 {
    for _ in 0..5 {
        f();
    }
    let mut samples = Vec::with_capacity(9);
    for _ in 0..9 {
        let start = Instant::now();
        for _ in 0..iterations {
            f();
        }
        samples.push(start.elapsed().as_secs_f64() * 1_000_000.0 / iterations as f64);
    }
    samples.sort_by(f64::total_cmp);
    samples[samples.len() / 2]
}

#[test]
#[ignore = "performance benchmark"]
fn benchmark_core_engine_and_workspaces() {
    println!(
        "METRIC sizeof_workspaces_bytes={}",
        std::mem::size_of::<Workspaces>()
    );
    println!(
        "METRIC sizeof_engine_bytes={}",
        std::mem::size_of::<Engine>()
    );

    // 1. Engine::accept steady state with 64 windows (8 apps x 8 windows)
    let settings = Settings::for_output(Rect {
        x: 0,
        y: 0,
        width: 2560,
        height: 1440,
    });
    let mut engine64 = Engine::default();
    let mut obs64 = build_observation(0, 8, 8);
    let ticket = engine64.begin_cycle();
    obs64.cycle = ticket.cycle;
    engine64.accept(ticket, &obs64, &settings).unwrap();

    let engine64_us = measure_median_us(200, || {
        let ticket = engine64.begin_cycle();
        obs64.cycle = ticket.cycle;
        std::hint::black_box(engine64.accept(ticket, &obs64, &settings).unwrap());
    });
    println!("METRIC engine_accept_64_steady_us={engine64_us:.3}");

    // 2. Engine::accept steady state with 256 windows (16 apps x 16 windows)
    let mut engine256 = Engine::default();
    let mut obs256 = build_observation(0, 16, 16);
    let ticket = engine256.begin_cycle();
    obs256.cycle = ticket.cycle;
    engine256.accept(ticket, &obs256, &settings).unwrap();

    let engine256_us = measure_median_us(50, || {
        let ticket = engine256.begin_cycle();
        obs256.cycle = ticket.cycle;
        std::hint::black_box(engine256.accept(ticket, &obs256, &settings).unwrap());
    });
    println!("METRIC engine_accept_256_steady_us={engine256_us:.3}");

    // 3. Workspaces::workspace_of across 256 windows distributed over workspaces 1..=10
    let mut workspaces = Workspaces::default();
    let mut all_windows = Vec::with_capacity(256);
    for ws_idx in 0..8 {
        let ws = WorkspaceId::new((ws_idx + 1) as u8).unwrap();
        let mut obs = build_observation(0, 4, 8);
        // Make PIDs unique per workspace
        for app_obs in &mut obs.applications {
            if let AppObservation::Complete {
                app,
                focused,
                windows,
            } = app_obs
            {
                app.id.pid += (ws_idx as i32) * 100;
                if let Some(f) = focused {
                    f.app.pid = app.id.pid;
                }
                for w in windows {
                    w.id.app.pid = app.id.pid;
                    all_windows.push(w.id.clone());
                }
            }
        }
        let engine = workspaces.engine_mut(ws);
        let ticket = engine.begin_cycle();
        obs.cycle = ticket.cycle;
        engine.accept(ticket, &obs, &settings).unwrap();
    }

    let lookup_256_us = measure_median_us(200, || {
        let mut found = 0usize;
        for w in &all_windows {
            if workspaces.workspace_of(w).is_some() {
                found += 1;
            }
        }
        std::hint::black_box(found);
    });
    println!("METRIC workspaces_lookup_256_us={lookup_256_us:.3}");

    // 4. Engine::placements (64 windows)
    let placements_64_us = measure_median_us(500, || {
        std::hint::black_box(engine64.placements(&settings));
    });
    println!("METRIC engine_placements_64_us={placements_64_us:.3}");
}
