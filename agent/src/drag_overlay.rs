//! Non-activating click-through drop-slot outline overlay shown while dragging a tile.
//!
//! Renders a single rounded rectangle over the landing slot on the target display, with zero
//! text, zero window titles, and `OverlayInput::None` so every pointer event passes straight
//! through.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use rune::{
    Color, Cx, DisplayTarget, El, KeyPolicy, NativeDisplayId, OverlayHandle, OverlayInput,
    OverlayOptions, OverlayPlacement, OverlaySpec, Spring, SpringPair, Transition, Tx, el,
};
use spaceman::app::UiDragOutline;

use crate::hud;

/// Matches macOS window corners (`window_overlay::dim::RADIUS`).
pub const RADIUS: f32 = 12.0;
pub const BORDER_WIDTH: f32 = 1.5;
pub const FILL_ALPHA: f32 = 0.07;
pub const BORDER_ALPHA: f32 = 0.42;
/// Travel spring between drop zones on the same display.
pub const TRAVEL: Spring = Spring::new(0.16, 0.0);

const ENTER: Spring = Spring::new(0.10, 0.0);
const EXIT: Spring = Spring::new(0.09, 0.0);
const DISPLAY_CHECK: Duration = Duration::from_millis(250);
const REVEAL_FADE: Duration = Duration::from_millis(33);
const LEAVE_FADE: Duration = Duration::from_millis(90);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PanelAction {
    Noop,
    Show {
        display: u32,
        retarget: bool,
        instant: bool,
    },
    Update {
        display: u32,
        retarget: bool,
        instant: bool,
    },
    Hide {
        instant: bool,
    },
}

#[derive(Default)]
struct OverlayState {
    handle: Option<OverlayHandle<OverlayState>>,
    outline: Option<UiDragOutline>,
    display: Option<u32>,
    visible: bool,
    reduce_motion: bool,
}

impl OverlayState {
    fn apply(&mut self, next: Option<(UiDragOutline, u32)>, reduce_motion: bool) -> PanelAction {
        match next {
            Some((outline, display)) => {
                let retarget = self.display != Some(display);
                let was_visible = self.visible;
                if was_visible
                    && !retarget
                    && self.outline.as_ref() == Some(&outline)
                    && self.reduce_motion == reduce_motion
                {
                    return PanelAction::Noop;
                }
                self.display = Some(display);
                self.visible = true;
                self.outline = Some(outline);
                self.reduce_motion = reduce_motion;
                let instant = !was_visible || retarget || reduce_motion;
                if was_visible {
                    PanelAction::Update {
                        display,
                        retarget,
                        instant,
                    }
                } else {
                    PanelAction::Show {
                        display,
                        retarget,
                        instant,
                    }
                }
            }
            None => {
                if !self.visible {
                    return PanelAction::Noop;
                }
                self.visible = false;
                self.outline = None;
                self.display = None;
                self.reduce_motion = reduce_motion;
                PanelAction::Hide {
                    instant: reduce_motion,
                }
            }
        }
    }

    /// Dismisses the overlay if its display is no longer among `connected_ids`.
    fn dismiss_if_disconnected(&mut self, connected_ids: impl IntoIterator<Item = u32>) -> bool {
        if !self.visible {
            return false;
        }
        let Some(display) = self.display else {
            return false;
        };
        if connected_ids.into_iter().any(|id| id == display) {
            return false;
        }
        self.visible = false;
        self.outline = None;
        self.display = None;
        true
    }
}

/// Converts a global `UiDragOutline` into display-local `(x, y, width, height)` points.
#[must_use]
pub fn local_rect(outline: &UiDragOutline) -> (f32, f32, f32, f32) {
    (
        (outline.frame.x - outline.screen.x) as f32,
        (outline.frame.y - outline.screen.y) as f32,
        outline.frame.width as f32,
        outline.frame.height as f32,
    )
}

#[must_use]
pub fn outline_el(outline: &UiDragOutline) -> El {
    let (x, y, width, height) = local_rect(outline);
    el().key(format!("outline-{}", outline.display_id))
        .absolute(x, y)
        .size(width, height)
        .radius(RADIUS)
        .continuous_corners()
        .fill(Color::WHITE.alpha(FILL_ALPHA))
        .border(BORDER_WIDTH, Color::WHITE.alpha(BORDER_ALPHA))
        .motion(TRAVEL)
        .transition(Transition::opacity().springs(SpringPair::new(ENTER, EXIT)))
        .a11y_hidden()
}

#[derive(Clone)]
pub struct DragOverlayDriver {
    handle: OverlayHandle<OverlayState>,
    active: Arc<AtomicBool>,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn install<S: 'static>(app: &mut rune::App<S>) -> DragOverlayDriver {
    let spec = OverlaySpec::new("Spaceman Drag Outline", (800.0, 600.0), overlay_view)
        .options(OverlayOptions {
            placement: Some(OverlayPlacement::FullScreen),
            input: OverlayInput::None,
            keys: KeyPolicy::None,
            prewarm: false,
            ..Default::default()
        })
        .animate_reveal()
        .release_gpu_when_hidden()
        .poll(overlay_poll);
    let handle = app.overlay(spec, OverlayState::default());
    let inner = handle.clone();
    handle.update(move |state, _| {
        state.handle = Some(inner);
    });
    DragOverlayDriver {
        handle,
        active: Arc::new(AtomicBool::new(false)),
    }
}

impl DragOverlayDriver {
    /// Whether the drag drop-zone outline is currently shown.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    /// Call on the main thread, where connected displays and Reduce Motion are read.
    pub fn apply(&self, outline: Option<UiDragOutline>) {
        let connected = hud::display_ids();
        let next = outline.and_then(|outline| {
            let native = *connected.get(&outline.display_id)?;
            Some((outline, native))
        });
        self.active.store(next.is_some(), Ordering::Release);
        let reduce_motion = hud::reduce_motion();
        let handle = self.handle.clone();
        self.handle
            .update_if(move |state, tx| match state.apply(next, reduce_motion) {
                PanelAction::Noop => false,
                PanelAction::Show {
                    display,
                    retarget,
                    instant,
                } => {
                    if retarget {
                        let target = NativeDisplayId::MacOS(display);
                        handle.set_display(DisplayTarget::Native(target));
                    }
                    if instant {
                        tx.instant();
                    }
                    handle.fade_in(REVEAL_FADE);
                    tx.wake_after(DISPLAY_CHECK);
                    true
                }
                PanelAction::Update {
                    display,
                    retarget,
                    instant,
                } => {
                    if retarget {
                        let target = NativeDisplayId::MacOS(display);
                        handle.set_display(DisplayTarget::Native(target));
                    }
                    if instant {
                        tx.instant();
                    }
                    tx.wake_after(DISPLAY_CHECK);
                    true
                }
                PanelAction::Hide { instant } => {
                    if instant {
                        tx.instant();
                    }
                    handle.fade_out(LEAVE_FADE);
                    true
                }
            });
    }
}

fn overlay_poll(state: &mut OverlayState, _clock: f64, tx: &mut Tx) -> bool {
    if state.dismiss_if_disconnected(hud::display_ids().into_values()) {
        if let Some(handle) = &state.handle {
            handle.hide();
        }
        return false;
    }
    if state.visible && state.display.is_some() {
        tx.wake_after(DISPLAY_CHECK);
    }
    false
}

fn overlay_view(state: &OverlayState, cx: &mut Cx<OverlayState>) -> El {
    if state.reduce_motion {
        cx.reduced_motion(true);
    }
    let content = state.outline.as_ref().map(outline_el);
    el().key("drag-outline-overlay")
        .w_full()
        .h_full()
        .a11y_hidden()
        .children(content)
}

#[cfg(test)]
mod tests {
    use super::*;
    use spaceman::Rect;

    fn sample(display_id: &str, screen: Rect, frame: Rect) -> UiDragOutline {
        UiDragOutline {
            display_id: display_id.into(),
            screen,
            frame,
        }
    }

    #[test]
    fn local_rect_translates_from_positive_and_negative_display_screens() {
        let main = sample(
            "main",
            Rect {
                x: 0,
                y: 0,
                width: 2560,
                height: 1440,
            },
            Rect {
                x: 1280,
                y: 30,
                width: 1280,
                height: 1410,
            },
        );
        assert_eq!(local_rect(&main), (1280.0, 30.0, 1280.0, 1410.0));

        let left_portrait = sample(
            "left",
            Rect {
                x: -1440,
                y: -613,
                width: 1440,
                height: 2560,
            },
            Rect {
                x: -720,
                y: -583,
                width: 720,
                height: 2530,
            },
        );
        assert_eq!(local_rect(&left_portrait), (720.0, 30.0, 720.0, 2530.0));
    }

    #[test]
    fn state_springs_on_same_display_and_resets_without_cross_screen_travel_across_displays() {
        let screen_a = Rect {
            x: 0,
            y: 0,
            width: 2560,
            height: 1440,
        };
        let screen_b = Rect {
            x: 2560,
            y: 0,
            width: 2560,
            height: 1440,
        };
        let left_slot = sample(
            "a",
            screen_a,
            Rect {
                x: 0,
                y: 30,
                width: 1280,
                height: 1410,
            },
        );
        let right_slot = sample(
            "a",
            screen_a,
            Rect {
                x: 1280,
                y: 30,
                width: 1280,
                height: 1410,
            },
        );
        let other_display = sample(
            "b",
            screen_b,
            Rect {
                x: 2560,
                y: 30,
                width: 1280,
                height: 1410,
            },
        );

        let mut state = OverlayState::default();
        assert_eq!(state.apply(None, false), PanelAction::Noop);

        // Initial reveal settles at the landing rect (`instant: true`) rather than flying in.
        assert_eq!(
            state.apply(Some((left_slot.clone(), 1)), false),
            PanelAction::Show {
                display: 1,
                retarget: true,
                instant: true,
            }
        );
        // Repeating the identical outline is a no-op.
        assert_eq!(state.apply(Some((left_slot, 1)), false), PanelAction::Noop);
        // Moving to another drop zone on the same display glides via the travel spring (`instant: false`).
        assert_eq!(
            state.apply(Some((right_slot.clone(), 1)), false),
            PanelAction::Update {
                display: 1,
                retarget: false,
                instant: false,
            }
        );
        // Under Reduce Motion, same-display updates snap immediately too.
        assert_eq!(
            state.apply(Some((right_slot, 1)), true),
            PanelAction::Update {
                display: 1,
                retarget: false,
                instant: true,
            }
        );
        // Crossing onto another display retargets with `instant: true` so it never travels across screens.
        assert_eq!(
            state.apply(Some((other_display.clone(), 2)), false),
            PanelAction::Update {
                display: 2,
                retarget: true,
                instant: true,
            }
        );
        // Hiding fades out once, clears `self.display`, and ignores redundant hides.
        assert_eq!(
            state.apply(None, false),
            PanelAction::Hide { instant: false }
        );
        assert_eq!(state.display, None);
        assert_eq!(state.apply(None, false), PanelAction::Noop);

        // Showing again on the SAME display ID after `Hide` re-applies `set_display` (`retarget: true`).
        assert_eq!(
            state.apply(Some((other_display.clone(), 2)), false),
            PanelAction::Show {
                display: 2,
                retarget: true,
                instant: true,
            }
        );

        // Display disconnect poll: stays up while connected, dismisses and clears state once unplugged.
        assert!(!state.dismiss_if_disconnected([1, 2]));
        assert!(state.visible);
        assert!(state.dismiss_if_disconnected([1]));
        assert!(!state.visible);
        assert_eq!(state.outline, None);
        assert_eq!(state.display, None);
        assert!(!state.dismiss_if_disconnected([1]));

        // Re-showing on display 2 after disconnect also retargets cleanly.
        assert_eq!(
            state.apply(Some((other_display, 2)), false),
            PanelAction::Show {
                display: 2,
                retarget: true,
                instant: true,
            }
        );
    }
}
