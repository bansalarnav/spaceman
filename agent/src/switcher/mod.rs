//! Non-activating `⌘Tab` Desk Switcher overlay: a prewarmed `KeyPolicy::None` Rune `NSPanel`
//! drawn in clear Liquid Glass (`NSGlassEffectView`), Dark or Light with the system: a
//! native-speed `⌘Tab` app pill at macOS's own proportions (one big icon per app, MRU order,
//! window dots, one neutral springing selection square) and, below it, one row of separate glass
//! desk capsules (miniature windows straight on the glass via `hud::grow::scale_tile_in`, a
//! concentric corner badge on each occupied desk) and one round glass orb per floating window,
//! under a springing focus ring. Hover selects, a click commits, and any window or app icon drags
//! onto another desk or onto the orbs to float while the switcher stays open. Never shows window
//! titles or steals keyboard focus.

mod backdrop;
mod cards;
mod drag;
mod layout;
mod look;
mod pill;
mod stage;
#[cfg(test)]
mod tests;
mod tiles;

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use rune::{
    Align, Cx, DisplayTarget, El, KeyPolicy, NativeDisplayId, OverlayHandle, OverlayInput,
    OverlayLevel, OverlayOptions, OverlayPlacement, OverlaySpec, ScreenEdge, Tx, row,
};
use spaceman::app::{UiSwitcherDrop, UiSwitcherSelection, UiSwitcherSnapshot, UiSwitcherState};

pub(crate) use stage::{SCENES, SwitcherPreview, stage};

use crate::{
    apps,
    hud::{self, Icons},
};

/// Generous fixed panel size, centred on the active display (still below a 1440 × 900 laptop
/// screen so hidden prewarming never affects Mission Control Space thumbnails, while keeping the
/// GPU swapchain warm for < 4 ms reveals). Wide enough for ten full 128 pt apps (1,382 pt) or the
/// widest desk row and its orbs with their shadows, and tall enough that the pill sits at its
/// exact centre with the desks and their shadows below.
const PANEL_SIZE: (f32, f32) = (1440.0, 760.0);
/// Native Liquid Glass views the panel may host: the pill, every desk capsule, every float orb
/// and the drag ghost.
const MAX_GLASS: usize = 32;
/// What each glass surface's Core Animation shadow needs past its edge (14 pt drop, 32 pt blur).
const SHADOW_REACH: f32 = 48.0;
/// Brief fade (>= 33 ms) so AppKit marks the panel visible before Rune's occlusion check runs
/// (avoiding its 250 ms retry), while the stage's own entrance spring carries the motion.
const REVEAL_FADE: Duration = Duration::from_millis(33);
/// Fast exit fade long enough for the collapse spring to settle before ordering out.
const LEAVE_FADE: Duration = Duration::from_millis(110);
/// First frame after opening settles the focus ring in place; the next frame enables spring travel.
const FRESH_MS: u64 = 16;

/// Pointer interaction sent from the live Desk Switcher panel to the agent loop.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SwitcherAction {
    Hover(UiSwitcherSelection),
    Commit(UiSwitcherSelection),
    /// A window dropped on a desk or the float orbs; the switcher stays open.
    Drop(UiSwitcherDrop),
}

/// Routes pointer hover/click actions from the overlay panel back to `UiBridge`.
pub type CommandSink = Arc<dyn Fn(SwitcherAction) + Send + Sync>;

/// Live panel state held inside Rune's overlay host.
pub(super) struct SwitcherOverlay {
    state: UiSwitcherState,
    shown: bool,
    fresh: bool,
    hovered: Option<UiSwitcherSelection>,
    /// The pointer is over the desk row, which wakes it.
    dock_hovered: bool,
    drag: Option<drag::DragState>,
    icons: Icons,
    names: HashMap<String, String>,
    reduce_motion: bool,
    handle: Option<OverlayHandle<SwitcherOverlay>>,
    send: CommandSink,
}

impl SwitcherOverlay {
    fn new(send: CommandSink) -> Self {
        Self {
            state: UiSwitcherState::default(),
            shown: false,
            fresh: true,
            hovered: None,
            dock_hovered: false,
            drag: None,
            icons: Icons::new(),
            names: HashMap::new(),
            reduce_motion: false,
            handle: None,
            send,
        }
    }

    fn dragging(&self) -> bool {
        self.drag.as_ref().is_some_and(|drag| drag.moved)
    }

    pub(super) fn on_hover(&mut self, selection: UiSwitcherSelection, inside: bool) {
        if !self.shown || self.dragging() {
            return;
        }
        if inside {
            if self.hovered != Some(selection) {
                self.hovered = Some(selection);
                (self.send)(SwitcherAction::Hover(selection));
            }
        } else if self.hovered == Some(selection) {
            self.hovered = None;
        }
    }

    /// The pointer entered app `index` in the pill: it selects that app's most recent window,
    /// unless one of its windows is already selected (`\`` may have picked another).
    pub(super) fn on_app_hover(&mut self, index: usize, inside: bool) {
        let Some(app) = self.state.apps.get(index) else {
            return;
        };
        let selected = self.hovered.or(self.state.selected);
        if inside && selected.is_some_and(|selected| app.windows.contains(&selected)) {
            return;
        }
        if let Some(&first) = app.windows.first() {
            self.on_hover(first, inside);
        }
    }

    pub(super) fn on_dock_hover(&mut self, inside: bool) {
        self.dock_hovered = inside && self.shown;
    }

    pub(super) fn on_click(&mut self, selection: UiSwitcherSelection) {
        if !self.shown {
            return;
        }
        self.shown = false;
        self.hovered = None;
        self.dock_hovered = false;
        self.drag = None;
        if let Some(handle) = &self.handle {
            handle.fade_out(LEAVE_FADE);
        }
        (self.send)(SwitcherAction::Commit(selection));
    }
}

struct DriverInner {
    handle: OverlayHandle<SwitcherOverlay>,
    apps: apps::SharedCatalog,
    display: Option<String>,
}

/// Main-thread handle to the Desk Switcher overlay panel.
#[derive(Clone)]
pub struct SwitcherDriver {
    inner: Arc<Mutex<DriverInner>>,
    open: Arc<AtomicBool>,
}

/// Installs the `KeyPolicy::None` Desk Switcher panel on `app`, releasing its GPU surface
/// whenever hidden so the large Retina swapchain is not held resident while idle.
pub fn install<S: 'static>(
    app: &mut rune::App<S>,
    apps: apps::SharedCatalog,
    send: &CommandSink,
) -> SwitcherDriver {
    let spec = OverlaySpec {
        name: "Spaceman Desk Switcher",
        size: PANEL_SIZE,
        edge: ScreenEdge::Top,
        margin: 140.0,
        align: Align::Center,
        inset: 0.0,
        interactive: false,
        view: overlay_view,
    }
    .options(OverlayOptions {
        input: OverlayInput::Regions,
        keys: KeyPolicy::None,
        level: OverlayLevel::AboveStatus,
        prewarm: false,
        ..Default::default()
    })
    // Blend in sRGB, as Core Animation does, so the frost over Liquid Glass reads as a CALayer's.
    .srgb_blend(true)
    // Every desk and float orb is its own NSGlassEffectView: lift Rune's default cap of 4, past
    // which desks would silently fall back to flat fills.
    .max_native_materials(MAX_GLASS)
    .animate_reveal()
    .release_gpu_when_hidden()
    .poll(overlay_poll);

    let handle = app.overlay(spec, SwitcherOverlay::new(Arc::clone(send)));
    let inner_handle = handle.clone();
    handle.update(move |overlay, _| {
        overlay.handle = Some(inner_handle);
    });

    SwitcherDriver {
        inner: Arc::new(Mutex::new(DriverInner {
            handle,
            apps,
            display: None,
        })),
        open: Arc::new(AtomicBool::new(false)),
    }
}

impl SwitcherDriver {
    /// Whether the Desk Switcher panel is currently open on screen.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.open.load(Ordering::Acquire)
    }

    /// Applies the latest `UiSwitcherState` from `UiNews::switcher`. Must be called on the main
    /// thread where display bounds, app icons and Reduce Motion are read.
    pub fn apply(&self, state: UiSwitcherState) {
        let was_open = self.open.swap(state.open, Ordering::AcqRel);
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        if !state.open {
            if !was_open {
                return;
            }
            inner.handle.update(move |overlay, _| {
                overlay.shown = false;
                overlay.hovered = None;
                overlay.dock_hovered = false;
                overlay.drag = None;
                if let Some(handle) = &overlay.handle {
                    handle.fade_out(LEAVE_FADE);
                }
            });
            return;
        }

        let reduce_motion = hud::reduce_motion();
        let (icons, names) = inner.apps.icons_and_names(bundles(&state.snapshot));
        let sizes = display_sizes();
        let placement = target_display(&state.snapshot, &sizes);
        let retarget = inner.display != placement.id;
        inner.display = placement.id;

        let handle = inner.handle.clone();
        inner.handle.update(move |overlay, tx| {
            if retarget {
                handle.set_display(placement.target);
                handle.set_placement(Some(OverlayPlacement::Edge {
                    edge: ScreenEdge::Top,
                    margin: placement.top_margin,
                    align: Align::Center,
                    inset: 0.0,
                }));
            }
            let opening = !overlay.shown;
            overlay.state = state;
            overlay.icons = icons;
            overlay.names = names;
            overlay.reduce_motion = reduce_motion;
            // Keyboard/session state updates take precedence over stale pointer hover.
            if overlay.hovered != overlay.state.selected {
                overlay.hovered = None;
            }
            if opening {
                overlay.shown = true;
                overlay.fresh = true;
                handle.fade_in(REVEAL_FADE);
                tx.wake_after(Duration::from_millis(FRESH_MS));
            }
        });
    }
}

struct TargetPlacement {
    id: Option<String>,
    target: DisplayTarget,
    top_margin: f32,
}

/// Chooses the display holding the active window (falling back to the first display or primary)
/// and computes the vertical top margin that centers `PANEL_SIZE` on that display, so the pill,
/// centred in the panel, lands at the display's centre as macOS's `⌘Tab` does.
fn target_display(
    snapshot: &UiSwitcherSnapshot,
    sizes: &HashMap<String, (u32, (f32, f32))>,
) -> TargetPlacement {
    let active_ws = snapshot.active.as_ref().map(|window| window.workspace);
    let preferred = active_ws
        .and_then(|ws| {
            snapshot.displays.iter().find(|display| {
                display.visible == Some(ws)
                    || display.workspaces.iter().any(|entry| entry.workspace == ws)
            })
        })
        .or_else(|| snapshot.displays.first());

    if let Some(display) = preferred
        && let Some(&(native_id, (_, height))) = sizes.get(&display.id)
    {
        return TargetPlacement {
            id: Some(display.id.clone()),
            target: DisplayTarget::Native(NativeDisplayId::MacOS(native_id)),
            top_margin: ((height - PANEL_SIZE.1) / 2.0).max(0.0),
        };
    }

    TargetPlacement {
        id: None,
        target: DisplayTarget::Primary,
        top_margin: 140.0,
    }
}

/// Every bundle ID referenced anywhere in `snapshot` (tiles, floats, history and the rest).
pub(super) fn bundles(snapshot: &UiSwitcherSnapshot) -> impl Iterator<Item = &String> {
    let from_displays = snapshot
        .displays
        .iter()
        .flat_map(|display| &display.workspaces)
        .flat_map(|ws| {
            let tiles = ws.tiles.iter().filter_map(|t| t.tile.bundle.as_ref());
            let floats = ws.floating.iter().filter_map(|f| f.bundle.as_ref());
            tiles.chain(floats)
        });
    let from_recent = snapshot
        .recent
        .iter()
        .chain(&snapshot.unvisited)
        .filter_map(|w| w.bundle.as_ref());
    from_displays.chain(from_recent)
}

#[cfg(target_os = "macos")]
fn display_sizes() -> HashMap<String, (u32, (f32, f32))> {
    spaceman::macos::display_sizes()
}

#[cfg(not(target_os = "macos"))]
fn display_sizes() -> HashMap<String, (u32, (f32, f32))> {
    HashMap::new()
}

fn overlay_poll(overlay: &mut SwitcherOverlay, _clock: f64, _tx: &mut Tx) -> bool {
    if overlay.shown && overlay.fresh {
        overlay.fresh = false;
        return true;
    }
    false
}

fn overlay_view(overlay: &SwitcherOverlay, cx: &mut Cx<SwitcherOverlay>) -> El {
    if overlay.reduce_motion {
        cx.reduced_motion(true);
    }
    let still = cx.is_reduced_motion();
    let hair = 1.0 / cx.env().scale;
    let selected = overlay.hovered.or(overlay.state.selected);
    let view = cards::StageView {
        state: &overlay.state,
        selected,
        shown: overlay.shown,
        fresh: overlay.fresh,
        still,
        icons: &overlay.icons,
        names: &overlay.names,
        hair,
        pal: look::Palette::new(cx.system_dark()),
        live: true,
        dock_hovered: overlay.dock_hovered,
        drag: overlay.drag.as_ref(),
        room: PANEL_SIZE.1 - 2.0 * SHADOW_REACH,
    };
    let content = (overlay.shown || !overlay.state.snapshot.displays.is_empty())
        .then(|| cards::render_stage(&view));
    // While dragging, the whole panel takes the pointer, so crossing the air between the pill,
    // the desks and the orbs (or their shadows) never drops the drag to the window below.
    let capture = overlay.dragging().then(|| {
        rune::el()
            .key("switcher-drag-capture")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .hit()
            .cursor(rune::Cursor::Grabbing)
    });
    rune::el()
        .key("switcher-root")
        .w_full()
        .h_full()
        .children(capture)
        .child(
            row()
                .key("switcher-center")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .center()
                .children(content),
        )
}
