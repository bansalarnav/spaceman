//! How a workspace shows its tiles on its display.

use crate::Rect;

/// How much of a covered or scrolled-away window stays visible at a display
/// edge, so the workspace shows it still holds more windows that way.
pub(crate) const PEEK: i32 = 12;

/// How a workspace arranges its tiles on screen. The split tree is the same in
/// every mode; a mode only decides how its tiles are projected onto the display.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum DeckMode {
    /// Tiles share the display along the split tree.
    #[default]
    Split,
    /// Fullscreen Layout: every tile fills the display and the focused one is
    /// in front, inset at the edges where the stack holds more tiles.
    Monocle,
    /// Scrolling Layout: tiles are columns on an endless horizontal strip, in
    /// the split tree's order, and the display scrolls to the focused one.
    Strip,
}

/// A Scrolling Layout column's width, as a share of the work area.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum StripWidth {
    Third,
    #[default]
    Half,
    TwoThirds,
    Full,
}

impl StripWidth {
    const ALL: [Self; 4] = [Self::Third, Self::Half, Self::TwoThirds, Self::Full];

    const fn share(self) -> (i64, i64) {
        match self {
            Self::Third => (1, 3),
            Self::Half => (1, 2),
            Self::TwoThirds => (2, 3),
            Self::Full => (1, 1),
        }
    }

    /// The next wider (`grow`) or narrower preset, or `None` at either end.
    #[must_use]
    pub(crate) fn step(self, grow: bool) -> Option<Self> {
        let index = Self::ALL.iter().position(|width| *width == self)?;
        let next = if grow {
            index.checked_add(1)?
        } else {
            index.checked_sub(1)?
        };
        Self::ALL.get(next).copied()
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Third => "1/3",
            Self::Half => "1/2",
            Self::TwoThirds => "2/3",
            Self::Full => "full",
        }
    }

    /// The column width inside `span` points of work area, `gap` between columns.
    fn column(self, span: i32, gap: i32) -> i32 {
        let (num, den) = self.share();
        let width = (i64::from(span) + i64::from(gap)) * num / den - i64::from(gap);
        i32::try_from(width).unwrap_or(span).clamp(1, span.max(1))
    }
}

/// What a deck mode needs to project a workspace's placements.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DeckView {
    /// A lone tile's frame ([`crate::Settings::single`]).
    pub whole: Rect,
    /// The padded work area ([`crate::Settings::usable`]).
    pub usable: Rect,
    /// Points between neighboring tiles.
    pub gap: i32,
    /// Index into the placements of the focused tile.
    pub focused: Option<usize>,
    /// Scrolling Layout: the first column the display last showed.
    pub scroll: usize,
    pub width: StripWidth,
    /// Whether windows may extend past the work area's left and right edges,
    /// false where another display sits beyond that edge.
    pub open_left: bool,
    pub open_right: bool,
}

impl DeckMode {
    pub(crate) const fn from_flags(fullscreen: bool, strip: bool) -> Self {
        if fullscreen {
            Self::Monocle
        } else if strip {
            Self::Strip
        } else {
            Self::Split
        }
    }

    #[cfg(test)]
    pub(crate) const fn from_fullscreen(enabled: bool) -> Self {
        Self::from_flags(enabled, false)
    }

    pub(crate) const fn is_monocle(self) -> bool {
        matches!(self, Self::Monocle)
    }

    pub(crate) const fn is_strip(self) -> bool {
        matches!(self, Self::Strip)
    }

    /// Whether the frames this mode projects depend on which tile has focus.
    pub(crate) const fn follows_focus(self) -> bool {
        !matches!(self, Self::Split)
    }

    /// Fullscreen Layout on, or back to Split from any other mode.
    #[must_use]
    pub(crate) const fn toggled(self) -> Self {
        match self {
            Self::Monocle => Self::Split,
            Self::Split | Self::Strip => Self::Monocle,
        }
    }

    /// Scrolling Layout on, or back to Split from any other mode.
    #[must_use]
    pub(crate) const fn toggled_strip(self) -> Self {
        match self {
            Self::Strip => Self::Split,
            Self::Split | Self::Monocle => Self::Strip,
        }
    }

    /// Project the split tree's placements onto the display: each tile's frame
    /// in this mode. Returns the Scrolling Layout's first shown column.
    pub(crate) fn place(self, placements: &mut [crate::Placement], view: &DeckView) -> usize {
        match self {
            Self::Split => 0,
            Self::Monocle => {
                place_monocle(placements, view);
                0
            }
            Self::Strip => place_strip(placements, view),
        }
    }

    /// Edits of the split (reorder, resize, balance) only make sense while the
    /// split is what the display shows.
    pub(crate) fn require_split(self, verb: &str) -> Result<(), String> {
        match self {
            Self::Split => Ok(()),
            Self::Monocle => Err(format!(
                "Exit Fullscreen Layout before {verb} the split layout"
            )),
            Self::Strip => Err(format!(
                "Exit Scrolling Layout before {verb} the split layout"
            )),
        }
    }
}

/// Every tile fills `whole`. The focused one gives up a [`PEEK`] on each side
/// the stack continues toward, where the tiles before it (left, or top on a
/// portrait display) and after it show through.
fn place_monocle(placements: &mut [crate::Placement], view: &DeckView) {
    let whole = view.whole;
    let count = placements.len();
    let Some(focused) = view.focused.filter(|_| count > 1) else {
        for placement in placements {
            placement.frame = whole;
        }
        return;
    };
    let vertical = whole.height > whole.width;
    let span = if vertical { whole.height } else { whole.width };
    if span < PEEK * 8 {
        for placement in placements {
            placement.frame = whole;
        }
        return;
    }
    // `lead` trims the start edge, `trail` the end edge.
    let inset = |lead: bool, trail: bool| {
        let start = if lead { PEEK } else { 0 };
        let end = if trail { PEEK } else { 0 };
        if vertical {
            Rect {
                y: whole.y + start,
                height: whole.height - start - end,
                ..whole
            }
        } else {
            Rect {
                x: whole.x + start,
                width: whole.width - start - end,
                ..whole
            }
        }
    };
    for (index, placement) in placements.iter_mut().enumerate() {
        placement.frame = match index.cmp(&focused) {
            std::cmp::Ordering::Less => inset(false, true),
            std::cmp::Ordering::Equal => inset(focused > 0, focused + 1 < count),
            std::cmp::Ordering::Greater => inset(true, false),
        };
    }
}

/// Columns of one width side by side in tile order, scrolled so the focused
/// column is whole on screen. Columns scrolled away keep a [`PEEK`] at the
/// edge they left by, beyond the work area where nothing else is shown.
fn place_strip(placements: &mut [crate::Placement], view: &DeckView) -> usize {
    let count = placements.len();
    let area = view.usable;
    if count <= 1 {
        for placement in placements {
            placement.frame = view.whole;
        }
        return 0;
    }
    let gap = view.gap.max(0);
    let column = view.width.column(area.width, gap);
    let total = i64::from(column) * count as i64 + i64::from(gap) * (count as i64 - 1);
    if total <= i64::from(area.width) {
        let mut x = area.x;
        for placement in placements.iter_mut() {
            placement.frame = Rect {
                x,
                y: area.y,
                width: column,
                height: area.height,
            };
            x += column + gap;
        }
        return 0;
    }
    // Leave a peek and a gap at both edges for the columns scrolled away.
    let margin = PEEK + gap;
    let inner = Rect {
        x: area.x + margin,
        width: (area.width - 2 * margin).max(1),
        ..area
    };
    let column = view.width.column(inner.width, gap);
    let stride = column + gap;
    let focused = view.focused.unwrap_or(0).min(count - 1);
    // Columns after the first that still fit whole.
    let fit = usize::try_from((inner.width - column) / stride.max(1)).unwrap_or(0);
    let last_first = count.saturating_sub(fit + 1);
    let first = view
        .scroll
        .min(last_first)
        .clamp(focused.saturating_sub(fit), focused);
    let right = area.x + area.width;
    let height = area.height;
    for (index, placement) in placements.iter_mut().enumerate() {
        let offset = i32::try_from(index as i64 - first as i64).unwrap_or(i32::MAX / 4);
        let mut x = inner.x.saturating_add(offset.saturating_mul(stride));
        if x + column <= area.x + PEEK {
            // Scrolled away to the left.
            x = if view.open_left {
                area.x + PEEK - column
            } else {
                area.x
            };
        } else if x >= right - PEEK {
            x = if view.open_right {
                right - PEEK
            } else {
                right - column
            };
        } else if x + column > right && !view.open_right {
            x = right - column;
        } else if x < area.x && !view.open_left {
            x = area.x;
        }
        placement.frame = Rect {
            x,
            y: area.y,
            width: column,
            height,
        };
    }
    first
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Placement, SlotId};

    fn placements(count: usize) -> Vec<Placement> {
        (0..count)
            .map(|index| Placement {
                slot: SlotId(index as u64 + 1),
                window: None,
                frame: Rect::default(),
            })
            .collect()
    }

    fn view(focused: Option<usize>) -> DeckView {
        let area = Rect {
            x: 0,
            y: 0,
            width: 1200,
            height: 800,
        };
        DeckView {
            whole: area,
            usable: area,
            gap: 8,
            focused,
            scroll: 0,
            width: StripWidth::Half,
            open_left: true,
            open_right: true,
        }
    }

    fn frames(placements: &[Placement]) -> Vec<(i32, i32)> {
        placements
            .iter()
            .map(|placement| (placement.frame.x, placement.frame.width))
            .collect()
    }

    #[test]
    fn a_lone_fullscreen_tile_fills_the_display() {
        let mut tiles = placements(1);
        DeckMode::Monocle.place(&mut tiles, &view(Some(0)));
        assert_eq!(tiles[0].frame, view(None).whole);
    }

    #[test]
    fn fullscreen_peeks_the_stack_on_each_side_of_the_focused_tile() {
        let mut tiles = placements(3);
        DeckMode::Monocle.place(&mut tiles, &view(Some(1)));
        assert_eq!(
            frames(&tiles),
            vec![
                (0, 1200 - PEEK),
                (PEEK, 1200 - 2 * PEEK),
                (PEEK, 1200 - PEEK)
            ]
        );
        let mut tiles = placements(3);
        DeckMode::Monocle.place(&mut tiles, &view(Some(0)));
        assert_eq!(tiles[0].frame.x, 0);
        assert_eq!(tiles[0].frame.width, 1200 - PEEK);
        assert_eq!(tiles[1].frame.x, PEEK);
    }

    #[test]
    fn fullscreen_without_a_known_focus_stacks_every_tile_whole() {
        let mut tiles = placements(3);
        DeckMode::Monocle.place(&mut tiles, &view(None));
        assert!(tiles.iter().all(|tile| tile.frame == view(None).whole));
    }

    #[test]
    fn fullscreen_peeks_top_and_bottom_on_a_portrait_display() {
        let mut tiles = placements(2);
        let mut portrait = view(Some(1));
        portrait.whole = Rect {
            x: 0,
            y: 0,
            width: 800,
            height: 1200,
        };
        DeckMode::Monocle.place(&mut tiles, &portrait);
        assert_eq!(tiles[0].frame.height, 1200 - PEEK);
        assert_eq!(tiles[1].frame.y, PEEK);
        assert_eq!(tiles[1].frame.width, 800);
    }

    #[test]
    fn strip_columns_that_fit_sit_side_by_side() {
        let mut tiles = placements(2);
        assert_eq!(DeckMode::Strip.place(&mut tiles, &view(Some(1))), 0);
        assert_eq!(frames(&tiles), vec![(0, 596), (604, 596)]);
    }

    #[test]
    fn strip_scrolls_to_the_focused_column_and_peeks_the_rest() {
        let mut tiles = placements(5);
        let first = DeckMode::Strip.place(&mut tiles, &view(Some(3)));
        assert_eq!(first, 2);
        let column = tiles[2].frame.width;
        // Columns 2 and 3 are on screen.
        assert_eq!(tiles[2].frame.x, PEEK + 8);
        assert_eq!(tiles[3].frame.x, PEEK + 8 + column + 8);
        assert!(tiles[3].frame.x + column <= 1200 - PEEK - 8);
        // Columns scrolled away show only a peek.
        assert_eq!(tiles[0].frame.x + column, PEEK);
        assert_eq!(tiles[1].frame.x + column, PEEK);
        assert_eq!(tiles[4].frame.x, 1200 - PEEK);
    }

    #[test]
    fn strip_keeps_its_scroll_while_the_focused_column_stays_whole() {
        let mut tiles = placements(5);
        let mut scrolled = view(Some(2));
        scrolled.scroll = 2;
        assert_eq!(DeckMode::Strip.place(&mut tiles, &scrolled), 2);
        scrolled.focused = Some(1);
        assert_eq!(DeckMode::Strip.place(&mut tiles, &scrolled), 1);
        scrolled.scroll = 4;
        scrolled.focused = Some(4);
        assert_eq!(DeckMode::Strip.place(&mut tiles, &scrolled), 3);
    }

    #[test]
    fn strip_keeps_columns_inside_an_edge_shared_with_another_display() {
        let mut tiles = placements(4);
        let mut blocked = view(Some(0));
        blocked.open_right = false;
        DeckMode::Strip.place(&mut tiles, &blocked);
        for tile in &tiles {
            assert!(tile.frame.x + tile.frame.width <= 1200, "{tile:?}");
        }
    }

    #[test]
    fn strip_widths_step_and_stop_at_either_end() {
        assert_eq!(StripWidth::Half.step(true), Some(StripWidth::TwoThirds));
        assert_eq!(StripWidth::Full.step(true), None);
        assert_eq!(StripWidth::Third.step(false), None);
        assert_eq!(StripWidth::Full.column(1200, 8), 1200);
    }
}
