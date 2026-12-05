//! Three- and four-finger horizontal trackpad swipes, as workspace steps, plus pure
//! scroll/momentum suppression state for recognized workspace swipes.

mod scrub;
mod suppress;

pub use scrub::{SCRUB_ENGAGE_DISTANCE, SCRUB_HOLD_STALE_SECONDS, ScrubEvent, ScrubTracker};
pub use suppress::{MomentumPhase, ScrollEvent, ScrollPhase, ScrollSuppressor};

/// The most fingers a swipe may have; a fifth finger spends the gesture.
pub(super) const MAX_FINGERS: usize = 4;

/// How far three or four fingers must travel horizontally (as a whole percentage
/// of the trackpad's width, `3..=40`) before [`SwipeTracker`] fires a workspace
/// step: `settings.trackpad_swipe_threshold`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct SwipeThreshold(u8);

impl SwipeThreshold {
    /// Smallest accepted travel percentage (`3%`).
    pub const MIN: Self = Self(3);
    /// Settings › Shortcuts `Short` preset (`6%`).
    pub const SHORT: Self = Self(6);
    /// Default travel percentage and Settings › Shortcuts `Normal` preset (`15%`).
    pub const NORMAL: Self = Self(15);
    /// Settings › Shortcuts `Long` preset (`25%`).
    pub const LONG: Self = Self(25);
    /// Largest accepted travel percentage (`40%`).
    pub const MAX: Self = Self(40);

    /// Validates a `settings.trackpad_swipe_threshold` percentage (`3..=40`).
    pub fn check(value: i64) -> Result<Self, String> {
        let min = i64::from(Self::MIN.0);
        let max = i64::from(Self::MAX.0);
        if (min..=max).contains(&value) {
            Ok(Self(value as u8))
        } else {
            Err(format!(
                "settings.trackpad_swipe_threshold must be between {min} and {max}%, got {value}"
            ))
        }
    }

    /// The travel threshold as a whole percentage (`3..=40`).
    #[must_use]
    pub const fn percent(self) -> u8 {
        self.0
    }

    /// The travel threshold as a fraction of the trackpad's width (`0.03..=0.40`).
    #[must_use]
    pub fn fraction(self) -> f64 {
        f64::from(self.0) / 100.0
    }
}

impl Default for SwipeThreshold {
    fn default() -> Self {
        Self::NORMAL
    }
}

/// Horizontal travel must beat vertical travel by this much, so Mission Control's
/// upward swipe never switches.
pub(super) const DOMINANCE: f64 = 2.0;
/// How far three or four fingers must move horizontally (as a fraction of the
/// trackpad's width) before Spaceman treats the touch as a macOS Space slide,
/// ignoring stationary taps and resting palms.
pub const SPACE_SLIDE_DISTANCE: f64 = 0.015;
/// A gap this long between frames means the swipe's end was missed.
pub(super) const STALE_SECONDS: f64 = 0.5;
/// How long reports with fewer contacts than the gesture had (or none), and no
/// contact ending, are taken as partial reports and skipped before the lower
/// count is believed (a lift whose end was lost).
const PARTIAL_HOLD_SECONDS: f64 = 0.15;

pub(super) fn centroid(touches: &[(f64, f64)]) -> (f64, f64) {
    let count = touches.len() as f64;
    let x = touches.iter().map(|touch| touch.0).sum::<f64>() / count;
    let y = touches.iter().map(|touch| touch.1).sum::<f64>() / count;
    (x, y)
}

/// How many fingers made a swipe. Spaceman steps workspaces on the count
/// `Config::swipe_fingers` picks (`settings.trackpad_swipe_fingers`, default 3)
/// and leaves the other to macOS.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub enum Fingers {
    #[default]
    Three,
    Four,
}

impl Fingers {
    /// Validates a `settings.trackpad_swipe_fingers` count (`3` or `4`).
    pub fn check(value: i64) -> Result<Self, String> {
        match value {
            3 => Ok(Self::Three),
            4 => Ok(Self::Four),
            _ => Err(format!(
                "settings.trackpad_swipe_fingers must be 3 or 4, got {value}"
            )),
        }
    }

    /// The finger count as `3` or `4`.
    #[must_use]
    pub const fn count(self) -> u8 {
        match self {
            Self::Three => 3,
            Self::Four => 4,
        }
    }

    pub(super) const fn of(count: usize) -> Option<Self> {
        match count {
            3 => Some(Self::Three),
            4 => Some(Self::Four),
            _ => None,
        }
    }
}

/// Which way a swipe steps: `Left` goes to the next workspace and `Right` to the
/// previous one. The tracker reports the fingers' direction; see
/// [`Swipe::for_scroll_direction`] for how that becomes a step.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Swipe {
    Left,
    Right,
}

impl Swipe {
    /// Maps the fingers' direction to a workspace step the way macOS Spaces does.
    /// With Natural scrolling on the fingers drag the desktop strip, so swiping
    /// left goes to the next workspace; with it off they move the view, so
    /// swiping right does.
    #[must_use]
    pub const fn for_scroll_direction(self, natural: bool) -> Self {
        match (self, natural) {
            (swipe, true) => swipe,
            (Self::Left, false) => Self::Right,
            (Self::Right, false) => Self::Left,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum State {
    #[default]
    Ready,
    Tracking {
        fingers: Fingers,
        x: f64,
        y: f64,
    },
    /// Fired, a fifth finger landed, or a finger lifted from four: nothing more
    /// until every finger lifts.
    Spent,
}

/// Fires at most once per swipe, from the touching fingers' normalized positions.
#[derive(Debug, Default)]
pub struct SwipeTracker {
    state: State,
    last_frame: Option<f64>,
    threshold: SwipeThreshold,
}

impl SwipeTracker {
    /// Creates a tracker that fires once horizontal travel reaches `threshold`.
    #[must_use]
    pub const fn new(threshold: SwipeThreshold) -> Self {
        Self {
            state: State::Ready,
            last_frame: None,
            threshold,
        }
    }

    /// Updates the horizontal travel threshold for subsequent frames.
    pub fn set_threshold(&mut self, threshold: SwipeThreshold) {
        self.threshold = threshold;
    }

    /// The active horizontal travel threshold.
    #[must_use]
    pub const fn threshold(&self) -> SwipeThreshold {
        self.threshold
    }

    /// Ends any active or spent gesture while keeping the configured threshold.
    pub fn reset(&mut self) {
        self.state = State::Ready;
        self.last_frame = None;
    }

    /// Notes an event at `at` whose touches were skipped as a partial report,
    /// so the gap before the next frame is not mistaken for a missed lift.
    pub fn hold(&mut self, at: f64) {
        self.last_frame = Some(at);
    }

    /// `at` is the frame's timestamp in seconds; `touches` are the fingers on the
    /// trackpad, each `(x, y)` from 0 to 1. Three fingers joined by a fourth
    /// start over as a four-finger swipe; four dropping to three never fires.
    pub fn frame(&mut self, at: f64, touches: &[(f64, f64)]) -> Option<(Swipe, Fingers)> {
        if self
            .last_frame
            .is_some_and(|last| at - last > STALE_SECONDS)
        {
            self.state = State::Ready;
        }
        self.last_frame = Some(at);
        if touches.is_empty() {
            self.state = State::Ready;
            return None;
        }
        if touches.len() > MAX_FINGERS {
            self.state = State::Spent;
            return None;
        }
        if self.state == State::Spent {
            return None;
        }
        let Some(fingers) = Fingers::of(touches.len()) else {
            self.state = State::Ready;
            return None;
        };
        let (x, y) = centroid(touches);
        let (start_x, start_y) = match self.state {
            State::Tracking {
                fingers: tracked,
                x,
                y,
            } if tracked == fingers => (x, y),
            State::Tracking {
                fingers: Fingers::Four,
                ..
            } => {
                self.state = State::Spent;
                return None;
            }
            _ => {
                self.state = State::Tracking { fingers, x, y };
                return None;
            }
        };
        let (dx, dy) = (x - start_x, y - start_y);
        if dx.abs() < self.threshold.fraction() || dx.abs() < DOMINANCE * dy.abs() {
            return None;
        }
        self.state = State::Spent;
        let swipe = if dx < 0.0 { Swipe::Left } else { Swipe::Right };
        Some((swipe, fingers))
    }
}

/// Watches a touch for the horizontal three- or four-finger slide macOS uses to
/// change desktops. It runs apart from [`SwipeTracker`], whose spent state (a
/// fired swipe, a fifth contact, four fingers dropping to three) must not stop
/// macOS's own slide from holding layout (#677): a resting thumb that lifts or
/// a palm that brushes the trackpad mid-swipe still leaves macOS sliding.
#[derive(Debug, Default)]
pub struct SpaceSlide {
    /// Finger count and centroid where the current three- or four-finger set
    /// landed.
    anchor: Option<(usize, f64, f64)>,
}

impl SpaceSlide {
    /// Forgets the current touch (fingers lifted, gesture stale, pointer drag).
    pub fn reset(&mut self) {
        self.anchor = None;
    }

    /// Feeds one frame of touching fingers. Returns whether three or four
    /// fingers have moved horizontally past [`SPACE_SLIDE_DISTANCE`] since that
    /// many landed, with horizontal travel exceeding vertical travel. Any other
    /// count forgets the anchor, and a change of count starts a new one there.
    pub fn frame(&mut self, touches: &[(f64, f64)]) -> bool {
        if !matches!(touches.len(), 3 | 4) {
            self.anchor = None;
            return false;
        }
        let (x, y) = centroid(touches);
        match self.anchor {
            Some((count, start_x, start_y)) if count == touches.len() => {
                let (dx, dy) = ((x - start_x).abs(), (y - start_y).abs());
                dx >= SPACE_SLIDE_DISTANCE && dx > dy
            }
            _ => {
                self.anchor = Some((touches.len(), x, y));
                false
            }
        }
    }
}

/// One trackpad gesture event, as AppKit reports its touches.
#[derive(Clone, Copy, Debug)]
pub struct TouchReport<'a> {
    /// Positions of the contacts the event reports as touching.
    pub touching: &'a [(f64, f64)],
    /// How many of those contacts just began.
    pub began: usize,
    /// Whether the event reports any contact ending or being cancelled.
    pub lifted: bool,
    /// An identity for each touching contact, in the same order, or empty
    /// when they are unknown. A contact keeps its identity until it lifts.
    pub identities: &'a [usize],
}

/// A report the gesture should act on.
#[derive(Clone, Debug, PartialEq)]
pub struct AcceptedTouches {
    /// The fingers on the trackpad were replaced by freshly landed ones without
    /// the old ones' lift being reported: end the old gesture first.
    pub restart: bool,
    pub touches: Vec<(f64, f64)>,
}

/// Turns AppKit's gesture events into the frames [`SwipeTracker`] and
/// [`SpaceSlide`] read (#781). Mid-swipe, macOS sends events with no touching
/// contacts, or only some of them, while the fingers stay down. Taking those as
/// lifts restarted the swipe from wherever the fingers were next, so it rarely
/// travelled far enough to switch. A reported end lifts a contact at once; an
/// empty or short report is skipped until it persists for
/// `PARTIAL_HOLD_SECONDS`, so a lift whose end was lost still frees the next
/// swipe. A whole set of fingers that all just landed, or that are all new
/// contacts, while others were thought down also means the old lift was missed
/// (#820). A report of fewer contacts than that, such as one stray finger
/// landing beside the others, is a partial report and never ends the gesture.
#[derive(Debug, Default)]
pub struct TouchFilter {
    /// Contacts in the last accepted report.
    count: usize,
    /// Identities of the contacts in the last accepted report, if known.
    identities: Vec<usize>,
    /// When reports started showing fewer contacts with none ending.
    short_since: Option<f64>,
    last_report: Option<f64>,
}

impl TouchFilter {
    /// Forgets the current touch.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Whether `identities` are known and every contact is new relative to the
    /// last accepted report.
    #[must_use]
    pub fn are_all_new(&self, identities: &[usize]) -> bool {
        !identities.is_empty()
            && !self.identities.is_empty()
            && identities
                .iter()
                .all(|identity| !self.identities.contains(identity))
    }

    /// Returns the touches to act on, or `None` to skip a partial report.
    pub fn report(&mut self, at: f64, report: TouchReport<'_>) -> Option<AcceptedTouches> {
        self.report_with_stale(at, report, STALE_SECONDS)
    }

    /// Like [`Self::report`], using `stale_seconds` as the maximum gap before forgetting
    /// prior contacts (extended to [`SCRUB_HOLD_STALE_SECONDS`] during an active HUD scrub).
    pub(crate) fn report_with_stale(
        &mut self,
        at: f64,
        report: TouchReport<'_>,
        stale_seconds: f64,
    ) -> Option<AcceptedTouches> {
        if self
            .last_report
            .is_some_and(|last| at - last > stale_seconds)
        {
            self.count = 0;
            self.identities.clear();
            self.short_since = None;
        }
        self.last_report = Some(at);
        let count = report.touching.len();
        // Three fingers make a swipe, so that many fresh contacts are a whole
        // new set even if the old gesture had four.
        let whole_set = count > 0 && count >= self.count.min(3);
        let all_new = self.are_all_new(report.identities);
        let restart = self.count > 0 && whole_set && (report.began == count || all_new);
        if !(restart || report.lifted || count >= self.count) {
            let since = *self.short_since.get_or_insert(at);
            if at - since < PARTIAL_HOLD_SECONDS {
                return None;
            }
        }
        self.count = count;
        self.identities.clear();
        self.identities.extend_from_slice(report.identities);
        self.short_since = None;
        Some(AcceptedTouches {
            restart,
            touches: report.touching.to_vec(),
        })
    }
}

#[cfg(test)]
mod scrub_tests;
#[cfg(test)]
mod tests;
