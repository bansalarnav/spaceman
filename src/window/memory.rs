//! Durable, local-only memory of where each application's windows lived.
//!
//! Physical window identity (process, launch time, window number) does not
//! survive an application relaunch or a reboot, so it cannot carry workspace
//! ownership across one. This memory keys on the bundle identifier instead and
//! records, per application, each managed window's workspace, tiling kind, last
//! on-screen frame, tiled layout neighbors and split weights, and optional local
//! `AXDocument` path and window title (stored strictly in mode-`0600`
//! `window-memory.json`, never in logs, `spaceman doctor`, debug output, HUD
//! output, fixtures, snapshots, or control responses).
//!
//! A relaunched application's new windows claim those placements in order:
//! 1. Exact `AXDocument` match
//! 2. Exact normalized title match (case-insensitive trimmed equality)
//! 3. Fuzzy title similarity match (unread counters stripped, shared tokens or
//!    project/site segments)
//! 4. Exact frame match (within [`FRAME_MATCH_TOLERANCE`])
//! 5. Size-only match (within [`FRAME_MATCH_TOLERANCE`])
//! 6. Window creation order
//!
//! Normally only a relaunch (an update or restart) recalls these placements;
//! an app the user opens mid-session opens where they are. Once the user moves
//! one of an app's windows back by hand right after Spaceman opened it on the
//! active workspace, that app is marked returning and every new instance of it
//! recalls its placements, however long it was closed.
//!
//! The memory is advisory. It never proves a window exists, never moves a
//! window on its own, and an invalid file is ignored rather than blocking
//! recovery.

mod fuzzy;

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use serde::{Deserialize, Serialize};

use crate::{Axis, Rect, WorkspaceId};
pub use fuzzy::fuzzy_title_score;
use fuzzy::{
    clean_title_segments, fuzzy_segments_score_pretokenized, normalized_identity_title,
    strip_common_chrome_segments, tokenize_segments,
};

/// Applications remembered at once; the least recently changed is evicted.
pub const MAX_APPS: usize = 128;
/// Windows remembered per application.
pub const MAX_WINDOWS_PER_APP: usize = 32;
/// Maximum UTF-8 byte length stored for an application bundle identifier.
pub const MAX_BUNDLE_ID_LEN: usize = 255;
/// Maximum length (in Unicode scalar values) stored for a window's `AXDocument`.
pub const MAX_DOCUMENT_LEN: usize = 1024;
/// Maximum length (in Unicode scalar values) stored for a window's title.
pub const MAX_TITLE_LEN: usize = 512;
/// Applications restore saved frames with small adjustments (title bars,
/// display rounding), so a remembered frame matches within this tolerance.
pub const FRAME_MATCH_TOLERANCE: i32 = 8;
/// Maximum nested split depth stored in a [`RememberedTile`].
pub const MAX_SPLIT_DEPTH: usize = 16;
/// Maximum sibling branches stored on one side of a [`RememberedSplit`].
pub const MAX_SPLIT_SIBLINGS: usize = 32;
/// Maximum bundle identifiers stored in one [`RememberedBranch`].
pub const MAX_BRANCH_BUNDLES: usize = 32;
/// Full split scale in basis points (`10_000` = 100.00%).
pub const SHARE_BPS_TOTAL: u16 = 10_000;

/// One sibling child branch in a [`RememberedSplit`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RememberedBranch {
    pub share_bps: u16,
    pub bundles: Vec<String>,
}

/// One ancestor split along the root-to-leaf path of a [`RememberedTile`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RememberedSplit {
    pub axis: Axis,
    pub share_bps: u16,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub before: Vec<RememberedBranch>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<RememberedBranch>,
}

/// Where a tiled window sat relative to its neighbors in its workspace's layout tree.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RememberedTile {
    pub splits: Vec<RememberedSplit>,
}

impl RememberedTile {
    fn validate(&self, bundle_id: &str) -> Result<(), String> {
        if self.splits.is_empty() || self.splits.len() > MAX_SPLIT_DEPTH {
            return Err(format!(
                "window memory for {bundle_id} has an invalid tile split depth"
            ));
        }
        for split in &self.splits {
            if !(1..SHARE_BPS_TOTAL).contains(&split.share_bps) {
                return Err(format!(
                    "window memory for {bundle_id} has an out-of-range tile share"
                ));
            }
            if (split.before.is_empty() && split.after.is_empty())
                || split.before.len() > MAX_SPLIT_SIBLINGS
                || split.after.len() > MAX_SPLIT_SIBLINGS
            {
                return Err(format!(
                    "window memory for {bundle_id} has invalid tile siblings"
                ));
            }
            for branch in split.before.iter().chain(&split.after) {
                if !(1..SHARE_BPS_TOTAL).contains(&branch.share_bps) {
                    return Err(format!(
                        "window memory for {bundle_id} has an out-of-range sibling share"
                    ));
                }
                if branch.bundles.is_empty() || branch.bundles.len() > MAX_BRANCH_BUNDLES {
                    return Err(format!(
                        "window memory for {bundle_id} has invalid sibling bundles"
                    ));
                }
                if branch
                    .bundles
                    .iter()
                    .any(|b| b.is_empty() || b.len() > MAX_BUNDLE_ID_LEN || b == "unknown")
                {
                    return Err(format!(
                        "window memory for {bundle_id} has an invalid sibling bundle identifier"
                    ));
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub struct RememberedWindow {
    pub workspace: WorkspaceId,
    pub frame: Rect,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub floating: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tile: Option<RememberedTile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

impl fmt::Debug for RememberedWindow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RememberedWindow")
            .field("workspace", &self.workspace)
            .field("frame", &self.frame)
            .field("floating", &self.floating)
            .field("tile", &self.tile)
            .finish()
    }
}

impl RememberedWindow {
    /// Whether two remembered placements occupy the same workspace, frame,
    /// floating state, and layout tile placement, ignoring document and title
    /// enrichment.
    #[must_use]
    pub fn same_placement(&self, other: &Self) -> bool {
        self.workspace == other.workspace
            && self.frame == other.frame
            && self.floating == other.floating
            && self.tile == other.tile
    }

    /// Whether two remembered placements represent the same settled state for
    /// dirty-checking: placement, document, and counter-stripped normalized
    /// title all agree.
    #[must_use]
    pub fn same_identity(&self, other: &Self) -> bool {
        self.same_placement(other)
            && self.document == other.document
            && normalized_identity_title(self.title.as_deref())
                == normalized_identity_title(other.title.as_deref())
    }

    fn normalize(&mut self) {
        if self.floating
            || self
                .tile
                .as_ref()
                .is_some_and(|tile| tile.validate("normalized").is_err())
        {
            self.tile = None;
        }
        self.document = self.document.as_deref().and_then(normalize_document);
        self.title = self.title.as_deref().and_then(normalize_title);
    }

    /// Drop the local `AXDocument` and title, leaving only the placement.
    ///
    /// Titles and documents exist to tell a multi-window application's windows
    /// apart across restarts ([docs/security-and-privacy.md]); a lone window
    /// needs no disambiguation, so it keeps nothing local beyond its placement.
    pub(crate) fn clear_identity(&mut self) {
        self.document = None;
        self.title = None;
    }
}

/// Trim and bound an observed `AXDocument` value to [`MAX_DOCUMENT_LEN`] chars,
/// returning `None` when empty.
#[must_use]
pub fn normalize_document(raw: &str) -> Option<String> {
    normalize_bounded(raw, MAX_DOCUMENT_LEN)
}

/// Trim and bound an observed window title to [`MAX_TITLE_LEN`] chars, returning
/// `None` when empty.
#[must_use]
pub fn normalize_title(raw: &str) -> Option<String> {
    normalize_bounded(raw, MAX_TITLE_LEN)
}

fn normalize_bounded(raw: &str, max_chars: usize) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let bounded = match trimmed.char_indices().nth(max_chars) {
        Some((byte_index, _)) => trimmed[..byte_index].trim_end(),
        None => trimmed,
    };
    (!bounded.is_empty()).then(|| bounded.to_owned())
}

pub(crate) fn normalized_exact_title(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_lowercase())
}

/// Whether two slices of remembered windows share the same placements
/// (workspace, frame, floating state, and tile placement), ignoring document
/// and title churn.
#[must_use]
pub fn same_placement_list(left: &[RememberedWindow], right: &[RememberedWindow]) -> bool {
    left.len() == right.len() && left.iter().zip(right).all(|(a, b)| a.same_placement(b))
}

/// Whether two slices of remembered windows are unchanged under
/// [`RememberedWindow::same_identity`].
#[must_use]
pub fn same_window_list(left: &[RememberedWindow], right: &[RememberedWindow]) -> bool {
    left.len() == right.len() && left.iter().zip(right).all(|(a, b)| a.same_identity(b))
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct RememberedApp {
    /// Unix seconds when these placements last changed; drives eviction.
    pub updated_at: u64,
    /// Ordered by window creation (window-server ID) when recorded.
    pub windows: Vec<RememberedWindow>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct WindowMemory {
    #[serde(default)]
    apps: BTreeMap<String, RememberedApp>,
    /// Bundles whose new instances always recall their placements.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    returning: BTreeSet<String>,
}

impl WindowMemory {
    pub fn validate(&self) -> Result<(), String> {
        if self.apps.len() > MAX_APPS {
            return Err(format!(
                "window memory holds more than {MAX_APPS} applications"
            ));
        }
        for (bundle_id, app) in &self.apps {
            if bundle_id.is_empty() || bundle_id.len() > MAX_BUNDLE_ID_LEN {
                return Err("window memory has an invalid bundle identifier".into());
            }
            if app.windows.is_empty() || app.windows.len() > MAX_WINDOWS_PER_APP {
                return Err(format!(
                    "window memory for {bundle_id} must hold 1 through {MAX_WINDOWS_PER_APP} windows"
                ));
            }
            for window in &app.windows {
                if window.floating && window.tile.is_some() {
                    return Err(format!(
                        "window memory for {bundle_id} has tile metadata on a floating window"
                    ));
                }
                if let Some(tile) = &window.tile {
                    tile.validate(bundle_id)?;
                }
                if let Some(document) = &window.document
                    && (document.trim().is_empty() || document.chars().count() > MAX_DOCUMENT_LEN)
                {
                    return Err(format!(
                        "window memory for {bundle_id} has an invalid document entry"
                    ));
                }
                if let Some(title) = &window.title
                    && (title.trim().is_empty() || title.chars().count() > MAX_TITLE_LEN)
                {
                    return Err(format!(
                        "window memory for {bundle_id} has an invalid title entry"
                    ));
                }
            }
        }
        if self.returning.len() > MAX_APPS {
            return Err(format!(
                "window memory marks more than {MAX_APPS} applications as returning"
            ));
        }
        if self
            .returning
            .iter()
            .any(|bundle_id| bundle_id.is_empty() || bundle_id.len() > MAX_BUNDLE_ID_LEN)
        {
            return Err("window memory has an invalid returning bundle identifier".into());
        }
        Ok(())
    }

    /// Whether every new instance of `bundle_id` recalls its placements.
    #[must_use]
    pub fn returns(&self, bundle_id: &str) -> bool {
        self.returning.contains(bundle_id)
    }

    /// Mark `bundle_id` as returning. Returns whether the memory changed.
    pub fn mark_returning(&mut self, bundle_id: &str) -> bool {
        if bundle_id.is_empty()
            || bundle_id.len() > MAX_BUNDLE_ID_LEN
            || self.returning.contains(bundle_id)
        {
            return false;
        }
        if self.returning.len() >= MAX_APPS {
            let Some(stale) = self
                .returning
                .iter()
                .find(|candidate| !self.apps.contains_key(*candidate))
                .cloned()
            else {
                return false;
            };
            self.returning.remove(&stale);
        }
        self.returning.insert(bundle_id.to_owned())
    }

    #[must_use]
    pub fn get(&self, bundle_id: &str) -> Option<&RememberedApp> {
        self.apps.get(bundle_id)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.apps.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.apps.is_empty()
    }

    /// Replace an application's remembered placements. Returns whether the
    /// memory changed. Empty placements are ignored: an application with no
    /// managed windows keeps its previous memory for its next launch.
    pub fn record(
        &mut self,
        bundle_id: &str,
        mut windows: Vec<RememberedWindow>,
        now_secs: u64,
    ) -> bool {
        if bundle_id.is_empty() || bundle_id.len() > MAX_BUNDLE_ID_LEN || windows.is_empty() {
            return false;
        }
        windows.truncate(MAX_WINDOWS_PER_APP);
        for window in &mut windows {
            window.normalize();
        }
        if self
            .apps
            .get(bundle_id)
            .is_some_and(|app| same_window_list(&app.windows, &windows))
        {
            return false;
        }
        self.apps.insert(
            bundle_id.to_owned(),
            RememberedApp {
                updated_at: now_secs,
                windows,
            },
        );
        while self.apps.len() > MAX_APPS {
            let Some(oldest) = self
                .apps
                .iter()
                .filter(|(candidate, _)| candidate.as_str() != bundle_id)
                .min_by_key(|(_, app)| app.updated_at)
                .map(|(candidate, _)| candidate.clone())
            else {
                break;
            };
            self.apps.remove(&oldest);
            self.returning.remove(&oldest);
        }
        true
    }
}

/// An observed window competing to claim a remembered placement.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct WindowCandidate<'a, K> {
    pub id: K,
    pub frame: Rect,
    pub document: Option<&'a str>,
    pub title: Option<&'a str>,
}

impl<K: fmt::Debug> fmt::Debug for WindowCandidate<'_, K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WindowCandidate")
            .field("id", &self.id)
            .field("frame", &self.frame)
            .finish()
    }
}

/// Assign remembered placements to newly observed windows.
///
/// `windows` carry keys ordered by creation alongside each window's frame and
/// optional `AXDocument` and title. Each remembered placement is claimed at most
/// once, tier by tier:
/// 1. Exact `AXDocument` match
/// 2. Exact normalized title match (case-insensitive trimmed equality)
/// 3. Fuzzy title similarity match (highest-scoring pair first)
/// 4. Exact frame match within [`FRAME_MATCH_TOLERANCE`]
/// 5. Size-only match within [`FRAME_MATCH_TOLERANCE`]
/// 6. Creation order fallback
///
/// Returns `(window, index into remembered)` pairs sorted by `id`; windows
/// beyond the remembered count receive nothing.
#[must_use]
pub fn assign<K: Ord + Clone>(
    remembered: &[RememberedWindow],
    windows: &[WindowCandidate<'_, K>],
) -> Vec<(K, usize)> {
    assign_with(remembered, windows, |_, _| true)
}

/// Like [`assign`], restricting each candidate to remembered placements that
/// `allows` accepts (for example, keeping a `route` rule's chosen workspace
/// while claiming a remembered placement on that same workspace).
#[must_use]
pub fn assign_with<K: Ord + Clone>(
    remembered: &[RememberedWindow],
    windows: &[WindowCandidate<'_, K>],
    allows: impl Fn(&WindowCandidate<'_, K>, &RememberedWindow) -> bool,
) -> Vec<(K, usize)> {
    let mut pending: Vec<WindowCandidate<'_, K>> = windows.to_vec();
    pending.sort_by(|left, right| left.id.cmp(&right.id));
    let mut claimed = vec![false; remembered.len()];
    let mut assignments = Vec::new();

    let rem_docs: Vec<Option<String>> = remembered
        .iter()
        .map(|entry| entry.document.as_deref().and_then(normalize_document))
        .collect();
    let rem_exact_titles: Vec<Option<String>> = remembered
        .iter()
        .map(|entry| normalized_exact_title(entry.title.as_deref()))
        .collect();

    // Tier 1: exact AXDocument match.
    let cand_docs: Vec<Option<String>> = pending
        .iter()
        .map(|cand| cand.document.and_then(normalize_document))
        .collect();
    pending = claim_best_pairs(
        pending,
        remembered,
        &mut claimed,
        &mut assignments,
        &allows,
        |cand_idx, _, rem_idx, _| {
            let cand_doc = cand_docs[cand_idx].as_deref()?;
            let rem_doc = rem_docs[rem_idx].as_deref()?;
            (cand_doc == rem_doc).then_some(1)
        },
    );

    // Tier 2: exact normalized title match (case-insensitive trimmed equality).
    let cand_exact_titles: Vec<Option<String>> = pending
        .iter()
        .map(|cand| normalized_exact_title(cand.title))
        .collect();
    pending = claim_best_pairs(
        pending,
        remembered,
        &mut claimed,
        &mut assignments,
        &allows,
        |cand_idx, _, rem_idx, _| {
            let cand_title = cand_exact_titles[cand_idx].as_deref()?;
            let rem_title = rem_exact_titles[rem_idx].as_deref()?;
            (cand_title == rem_title).then_some(1)
        },
    );

    // Tier 3: fuzzy title similarity match.
    if !pending.is_empty() && claimed.iter().any(|is_claimed| !is_claimed) {
        let mut cand_segs: Vec<Option<Vec<String>>> = pending
            .iter()
            .map(|cand| cand.title.and_then(clean_title_segments))
            .collect();
        let mut rem_segs: Vec<Option<Vec<String>>> = remembered
            .iter()
            .enumerate()
            .map(|(idx, entry)| {
                (!claimed[idx])
                    .then(|| entry.title.as_deref().and_then(clean_title_segments))
                    .flatten()
            })
            .collect();
        strip_common_chrome_segments(&mut cand_segs, &mut rem_segs);
        let cand_tokens: Vec<Option<BTreeSet<&str>>> = cand_segs
            .iter()
            .map(|segs| segs.as_deref().map(tokenize_segments))
            .collect();
        let rem_tokens: Vec<Option<BTreeSet<&str>>> = rem_segs
            .iter()
            .map(|segs| segs.as_deref().map(tokenize_segments))
            .collect();
        pending = claim_best_pairs(
            pending,
            remembered,
            &mut claimed,
            &mut assignments,
            &allows,
            |cand_idx, _, rem_idx, _| {
                let left = cand_segs[cand_idx].as_deref()?;
                let left_tokens = cand_tokens[cand_idx].as_ref()?;
                let right = rem_segs[rem_idx].as_deref()?;
                let right_tokens = rem_tokens[rem_idx].as_ref()?;
                fuzzy_segments_score_pretokenized(left, left_tokens, right, right_tokens)
            },
        );
    }

    // Tier 4: exact frame match (±FRAME_MATCH_TOLERANCE).
    pending = claim_best_pairs(
        pending,
        remembered,
        &mut claimed,
        &mut assignments,
        &allows,
        |_, cand, _, entry| {
            entry
                .frame
                .approximately_equals(cand.frame, FRAME_MATCH_TOLERANCE)
                .then_some(1)
        },
    );

    // Tier 5: size-only match (±FRAME_MATCH_TOLERANCE).
    pending = claim_best_pairs(
        pending,
        remembered,
        &mut claimed,
        &mut assignments,
        &allows,
        |_, cand, _, entry| {
            ((entry.frame.width - cand.frame.width).abs() <= FRAME_MATCH_TOLERANCE
                && (entry.frame.height - cand.frame.height).abs() <= FRAME_MATCH_TOLERANCE)
                .then_some(1)
        },
    );

    // Tier 6: creation order fallback.
    for candidate in pending {
        let Some(index) = claimed
            .iter()
            .enumerate()
            .position(|(idx, is_claimed)| !*is_claimed && allows(&candidate, &remembered[idx]))
        else {
            continue;
        };
        claimed[index] = true;
        assignments.push((candidate.id, index));
    }

    assignments.sort_by(|(left, _), (right, _)| left.cmp(right));
    assignments
}

fn claim_best_pairs<'a, K: Clone>(
    pending: Vec<WindowCandidate<'a, K>>,
    remembered: &[RememberedWindow],
    claimed: &mut [bool],
    assignments: &mut Vec<(K, usize)>,
    allows: &impl Fn(&WindowCandidate<'a, K>, &RememberedWindow) -> bool,
    score_pair: impl Fn(usize, &WindowCandidate<'a, K>, usize, &RememberedWindow) -> Option<u32>,
) -> Vec<WindowCandidate<'a, K>> {
    let mut matched_pending = vec![false; pending.len()];
    let mut pairs: Vec<(u32, u64, usize, usize)> = Vec::new();
    for (cand_idx, cand) in pending.iter().enumerate() {
        for (rem_idx, entry) in remembered.iter().enumerate() {
            if claimed[rem_idx] || !allows(cand, entry) {
                continue;
            }
            if let Some(score) = score_pair(cand_idx, cand, rem_idx, entry) {
                pairs.push((
                    score,
                    frame_distance(entry.frame, cand.frame),
                    cand_idx,
                    rem_idx,
                ));
            }
        }
    }
    pairs
        .sort_by_key(|&(score, dist, cand_idx, rem_idx)| (Reverse(score), dist, cand_idx, rem_idx));
    for (_, _, cand_idx, rem_idx) in pairs {
        if matched_pending[cand_idx] || claimed[rem_idx] {
            continue;
        }
        matched_pending[cand_idx] = true;
        claimed[rem_idx] = true;
        assignments.push((pending[cand_idx].id.clone(), rem_idx));
    }
    pending
        .into_iter()
        .enumerate()
        .filter_map(|(idx, cand)| (!matched_pending[idx]).then_some(cand))
        .collect()
}

fn frame_distance(left: Rect, right: Rect) -> u64 {
    u64::from(left.x.abs_diff(right.x))
        + u64::from(left.y.abs_diff(right.y))
        + u64::from(left.width.abs_diff(right.width))
        + u64::from(left.height.abs_diff(right.height))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(x: i32) -> Rect {
        Rect {
            x,
            y: 0,
            width: 400,
            height: 300,
        }
    }

    fn placed(workspace: u8, x: i32) -> RememberedWindow {
        RememberedWindow {
            workspace: WorkspaceId::new(workspace).unwrap(),
            frame: frame(x),
            floating: false,
            tile: None,
            document: None,
            title: None,
        }
    }

    fn placed_with(
        workspace: u8,
        x: i32,
        document: Option<&str>,
        title: Option<&str>,
    ) -> RememberedWindow {
        RememberedWindow {
            workspace: WorkspaceId::new(workspace).unwrap(),
            frame: frame(x),
            floating: false,
            tile: None,
            document: document.map(str::to_owned),
            title: title.map(str::to_owned),
        }
    }

    fn cand<'a>(
        id: u32,
        frame: Rect,
        document: Option<&'a str>,
        title: Option<&'a str>,
    ) -> WindowCandidate<'a, u32> {
        WindowCandidate {
            id,
            frame,
            document,
            title,
        }
    }

    #[test]
    fn generic_tokens_table_is_sorted() {
        assert!(
            fuzzy::GENERIC_TOKENS
                .windows(2)
                .all(|pair| pair[0] < pair[1])
        );
    }

    #[test]
    fn exact_document_wins_over_same_size_windows_in_reverse_order() {
        let same = frame(0);
        let remembered = [
            placed_with(
                1,
                0,
                Some("file:///Users/example/code/spaceman"),
                Some("spaceman — Cargo.toml"),
            ),
            placed_with(
                3,
                0,
                Some("file:///Users/example/code/opencode"),
                Some("opencode — package.json"),
            ),
        ];
        // Reopened in reverse creation order with different active file tabs (titles changed),
        // identical frames, and matching AXDocument URLs.
        let assignments = assign(
            &remembered,
            &[
                cand(
                    10,
                    same,
                    Some("file:///Users/example/code/opencode"),
                    Some("opencode — README.md"),
                ),
                cand(
                    20,
                    same,
                    Some("file:///Users/example/code/spaceman"),
                    Some("spaceman — src/main.rs"),
                ),
            ],
        );
        assert_eq!(assignments, vec![(10, 1), (20, 0)]);
    }

    #[test]
    fn exact_normalized_title_wins_over_same_size_windows_in_reverse_order() {
        let same = frame(0);
        let remembered = [
            placed_with(1, 0, None, Some("Spaceman Docs")),
            placed_with(4, 0, None, Some("Linear — Roadmap")),
        ];
        let assignments = assign(
            &remembered,
            &[
                cand(10, same, None, Some("  linear — roadmap  ")),
                cand(20, same, None, Some("SPACEMAN DOCS")),
            ],
        );
        assert_eq!(assignments, vec![(10, 1), (20, 0)]);
    }

    #[test]
    fn fuzzy_title_matches_unread_counters_and_project_segments_without_false_positives() {
        assert_eq!(
            fuzzy_title_score("Inbox (4) - Gmail", "Inbox (3) - Gmail"),
            Some(1000)
        );
        assert!(fuzzy_title_score("spaceman — Cargo.toml", "spaceman — main.rs").is_some());
        assert!(fuzzy_title_score("Cargo.toml — spaceman", "main.rs — spaceman").is_some());

        // Unrelated titles and generic placeholders must not match.
        assert_eq!(
            fuzzy_title_score("Slack — #general", "Figma — Dashboard"),
            None
        );
        assert_eq!(fuzzy_title_score("Untitled (1)", "Untitled (2)"), None);
        assert_eq!(fuzzy_title_score("Untitled 1", "Untitled 2"), None);
        assert_eq!(
            fuzzy_title_score("Settings - Linear", "Settings - Figma"),
            None
        );
        assert_eq!(fuzzy_title_score("Window 1", "Window 2"), None);
        // 4-digit years are not unread counters and must not collapse distinct windows.
        assert_eq!(fuzzy_title_score("Report (2024)", "Report (2023)"), None);
        assert_eq!(fuzzy_title_score("Notes 2024", "Draft 2024"), None);
        // Unread counters up to 3 digits (plus optional '+') still match.
        assert_eq!(
            fuzzy_title_score("Inbox (999+) - Gmail", "Inbox (12) - Gmail"),
            Some(1000)
        );
        // Sharing only 1 of 2 tokens (e.g. a shared org prefix) must not pair unrelated windows.
        assert_eq!(
            fuzzy_title_score("anomalyco/spaceman", "anomalyco/other"),
            None
        );

        // End-to-end assign with identical frames reopened in reverse order.
        let same = frame(0);
        let remembered = [
            placed_with(2, 0, None, Some("Inbox (3) - Gmail")),
            placed_with(5, 0, None, Some("spaceman — Cargo.toml")),
        ];
        let assignments = assign(
            &remembered,
            &[
                cand(10, same, None, Some("spaceman — main.rs")),
                cand(20, same, None, Some("Inbox (4) - Gmail")),
            ],
        );
        assert_eq!(assignments, vec![(10, 1), (20, 0)]);
    }

    #[test]
    fn common_browser_suffix_does_not_cause_false_fuzzy_match() {
        // Two Chrome windows whose titles share only "- Google Chrome".
        // Distinct frames should decide the unmatched one instead of a bogus fuzzy hit.
        let remembered = [
            placed_with(1, 0, None, Some("Inbox (3) - Gmail - Google Chrome")),
            placed_with(2, 600, None, Some("Dashboard - Figma - Google Chrome")),
            placed_with(3, 1200, None, Some("PRs - GitHub - Google Chrome")),
        ];
        let assignments = assign(
            &remembered,
            &[
                // Window 10 navigated to an unrelated site, but kept workspace 3's frame.
                cand(
                    10,
                    frame(1200),
                    None,
                    Some("Notes - Notion - Google Chrome"),
                ),
                // Window 20 is still on Gmail with a different unread count.
                cand(
                    20,
                    frame(0),
                    None,
                    Some("Inbox (9) - Gmail - Google Chrome"),
                ),
                // Window 30 kept workspace 2's frame with a new site.
                cand(30, frame(600), None, Some("Tasks - Linear - Google Chrome")),
            ],
        );
        assert_eq!(assignments, vec![(10, 2), (20, 0), (30, 1)]);
    }

    #[test]
    fn single_segment_utility_title_does_not_keep_shared_suffix_as_identity() {
        // #623: a bare "Workspace Help" kept " — Project Browser" from being
        // stripped, so the suffix alone paired Tasks with Ledger and swapped two
        // windows that each reopened at their exact saved frame.
        let at = |x: i32, y: i32| Rect {
            x,
            y,
            width: 560,
            height: 400,
        };
        let entry = |workspace: u8, frame: Rect, title: &str| RememberedWindow {
            workspace: WorkspaceId::new(workspace).unwrap(),
            frame,
            floating: true,
            tile: None,
            document: None,
            title: Some(title.to_owned()),
        };
        for suffix in ["", " — Project Browser"] {
            let workspace_help = format!("Workspace Help{suffix}");
            let quick_help = format!("Quick Help{suffix}");
            let remembered = [
                entry(2, at(300, 320), "Ledger — Project Browser"),
                entry(6, at(-1150, 100), &workspace_help),
                entry(8, at(2820, 100), "Issue Roadmap — GitHub — Project Browser"),
            ];
            let assignments = assign(
                &remembered,
                &[
                    cand(1, at(2820, 100), None, Some("Tasks — Project Browser")),
                    cand(
                        2,
                        at(300, 320),
                        None,
                        Some("Calendar — Local Office — Project Browser"),
                    ),
                    cand(3, at(-1150, 100), None, Some(&quick_help)),
                ],
            );
            assert_eq!(
                assignments,
                vec![(1, 2), (2, 0), (3, 1)],
                "suffix {suffix:?}"
            );
        }
    }

    #[test]
    fn frame_matches_win_before_creation_order() {
        let remembered = [placed(1, 0), placed(3, 500), placed(5, 900)];
        // Windows were recreated in a different order: 20 at the second
        // frame, 30 at the first, 10 somewhere new.
        let assignments = assign(
            &remembered,
            &[
                cand(20, frame(502), None, None),
                cand(30, frame(0), None, None),
                cand(10, frame(1500), None, None),
            ],
        );
        assert_eq!(assignments, vec![(10, 2), (20, 1), (30, 0)]);
    }

    #[test]
    fn sizes_match_before_creation_order() {
        // Three notes of different sizes on workspaces 1, 2 and 3, reopened at one rescued
        // position, in a different creation order.
        let note = |workspace, width, height| RememberedWindow {
            workspace: WorkspaceId::new(workspace).unwrap(),
            frame: Rect {
                x: 40 * i32::from(workspace),
                y: 60,
                width,
                height,
            },
            floating: true,
            tile: None,
            document: None,
            title: None,
        };
        let remembered = [note(1, 220, 180), note(2, 300, 240), note(3, 180, 400)];
        let at_origin = |width, height| Rect {
            x: 0,
            y: 0,
            width,
            height,
        };
        let assignments = assign(
            &remembered,
            &[
                cand(7, at_origin(180, 400), None, None),
                cand(8, at_origin(222, 178), None, None),
                cand(9, at_origin(300, 240), None, None),
            ],
        );
        assert_eq!(assignments, vec![(7, 2), (8, 0), (9, 1)]);
    }

    #[test]
    fn identical_frames_fall_back_to_creation_order() {
        let remembered = [placed(1, 0), placed(2, 0)];
        let assignments = assign(
            &remembered,
            &[cand(9, frame(0), None, None), cand(4, frame(0), None, None)],
        );
        assert_eq!(assignments, vec![(4, 0), (9, 1)]);
    }

    #[test]
    fn surplus_windows_are_left_unassigned() {
        let remembered = [placed(4, 0)];
        let assignments = assign(
            &remembered,
            &[
                cand(1, frame(700), None, None),
                cand(2, frame(0), None, None),
            ],
        );
        assert_eq!(assignments, vec![(2, 0)]);
    }

    #[test]
    fn recording_ignores_empty_and_unchanged_placements() {
        let mut memory = WindowMemory::default();
        assert!(!memory.record("com.example.App", Vec::new(), 1));
        assert!(memory.record(
            "com.example.App",
            vec![placed_with(
                2,
                0,
                Some("file:///Users/example/a"),
                Some("Alpha")
            )],
            1
        ));
        // Case, outer whitespace, and unread-counter differences on title do not mark dirty.
        assert!(!memory.record(
            "com.example.App",
            vec![placed_with(
                2,
                0,
                Some("file:///Users/example/a"),
                Some("  alpha (12)  ")
            )],
            2
        ));
        assert!(!memory.record(
            "com.example.App",
            vec![placed_with(
                2,
                0,
                Some("file:///Users/example/a"),
                Some("Alpha (99+)")
            )],
            2
        ));
        assert_eq!(memory.get("com.example.App").unwrap().updated_at, 1);
        // Changing the title or document marks dirty.
        assert!(memory.record(
            "com.example.App",
            vec![placed_with(
                2,
                0,
                Some("file:///Users/example/a"),
                Some("Beta")
            )],
            3
        ));
        assert_eq!(memory.get("com.example.App").unwrap().updated_at, 3);
        // 4-digit years are preserved as distinct titles, not unread counters.
        assert!(memory.record(
            "com.example.App",
            vec![placed_with(
                2,
                0,
                Some("file:///Users/example/a"),
                Some("Report (2024)")
            )],
            4
        ));
        assert!(memory.record(
            "com.example.App",
            vec![placed_with(
                2,
                0,
                Some("file:///Users/example/a"),
                Some("Report (2023)")
            )],
            5
        ));
        assert_eq!(memory.get("com.example.App").unwrap().updated_at, 5);
        assert!(!memory.record("com.example.App", Vec::new(), 4));
        assert_eq!(memory.get("com.example.App").unwrap().windows.len(), 1);
    }

    #[test]
    fn recording_evicts_the_least_recently_changed_application() {
        let mut memory = WindowMemory::default();
        for index in 0..MAX_APPS {
            memory.record(
                &format!("com.example.{index}"),
                vec![placed(1, 0)],
                index as u64 + 10,
            );
        }
        memory.record("com.example.0", vec![placed(2, 0)], 1_000);
        memory.record("com.example.new", vec![placed(3, 0)], 1_001);
        assert_eq!(memory.len(), MAX_APPS);
        assert!(memory.get("com.example.0").is_some());
        assert!(memory.get("com.example.1").is_none());
        assert!(memory.get("com.example.new").is_some());
        memory.validate().unwrap();
    }

    #[test]
    fn returning_marks_persist_and_older_files_still_load() {
        let mut memory = WindowMemory::default();
        memory.record("com.example.App", vec![placed(3, 0)], 1);
        assert!(!memory.returns("com.example.App"));
        assert!(memory.mark_returning("com.example.App"));
        assert!(!memory.mark_returning("com.example.App"));
        assert!(!memory.mark_returning(""));
        let json = serde_json::to_string(&memory).unwrap();
        assert!(
            json.ends_with(r#""returning":["com.example.App"]}"#),
            "{json}"
        );
        let restored: WindowMemory = serde_json::from_str(&json).unwrap();
        restored.validate().unwrap();
        assert!(restored.returns("com.example.App"));

        // Files written before returning marks, tile layouts, titles, or documents existed load unchanged.
        let older: WindowMemory = serde_json::from_str(
            r#"{"apps":{"com.example.App":{"updated_at":1,"windows":[{"workspace":3,"frame":{"x":0,"y":0,"width":400,"height":300}}]}}}"#,
        )
        .unwrap();
        older.validate().unwrap();
        assert!(!older.returns("com.example.App"));
        let window = &older.get("com.example.App").unwrap().windows[0];
        assert!(window.tile.is_none());
        assert!(window.document.is_none());
        assert!(window.title.is_none());
    }

    #[test]
    fn tile_placement_round_trips_validates_and_legacy_files_without_tile_migrate_cleanly() {
        let legacy_json = r#"{"apps":{"com.example.Main":{"updated_at":42,"windows":[{"workspace":1,"frame":{"x":0,"y":0,"width":1792,"height":1440}},{"workspace":2,"frame":{"x":100,"y":100,"width":600,"height":420},"floating":true,"title":"Scratchpad Note"}]},"com.example.Sidebar":{"updated_at":42,"windows":[{"workspace":1,"frame":{"x":1792,"y":0,"width":768,"height":1440}}]}}}"#;
        let legacy: WindowMemory = serde_json::from_str(legacy_json).unwrap();
        legacy.validate().unwrap();
        assert!(
            legacy.get("com.example.Main").unwrap().windows[0]
                .tile
                .is_none()
        );
        assert!(legacy.get("com.example.Main").unwrap().windows[1].floating);

        let tile = RememberedTile {
            splits: vec![RememberedSplit {
                axis: Axis::Horizontal,
                share_bps: 7_000,
                before: Vec::new(),
                after: vec![RememberedBranch {
                    share_bps: 3_000,
                    bundles: vec!["com.example.Sidebar".into()],
                }],
            }],
        };
        let mut memory = WindowMemory::default();
        assert!(memory.record(
            "com.example.Main",
            vec![RememberedWindow {
                workspace: WorkspaceId::ONE,
                frame: frame(0),
                floating: false,
                tile: Some(tile.clone()),
                document: None,
                title: None,
            }],
            99,
        ));
        let json = serde_json::to_string(&memory).unwrap();
        let restored: WindowMemory = serde_json::from_str(&json).unwrap();
        restored.validate().unwrap();
        assert_eq!(restored, memory);
        assert_eq!(
            restored.get("com.example.Main").unwrap().windows[0]
                .tile
                .as_ref(),
            Some(&tile)
        );

        // Out-of-range share_bps or tile metadata on a floating window is rejected by validate().
        let bad_bps: WindowMemory = serde_json::from_str(
            r#"{"apps":{"com.example.Main":{"updated_at":1,"windows":[{"workspace":1,"frame":{"x":0,"y":0,"width":400,"height":300},"tile":{"splits":[{"axis":"horizontal","share_bps":10000,"after":[{"share_bps":3000,"bundles":["com.example.Sidebar"]}]}]}}]}}}"#,
        )
        .unwrap();
        assert!(bad_bps.validate().is_err());

        let float_with_tile: WindowMemory = serde_json::from_str(
            r#"{"apps":{"com.example.Main":{"updated_at":1,"windows":[{"workspace":1,"frame":{"x":0,"y":0,"width":400,"height":300},"floating":true,"tile":{"splits":[{"axis":"horizontal","share_bps":5000,"after":[{"share_bps":5000,"bundles":["com.example.Sidebar"]}]}]}}]}}}"#,
        )
        .unwrap();
        assert!(float_with_tile.validate().is_err());
    }

    #[test]
    fn persisted_form_round_trips_validates_and_never_debugs_title_or_document() {
        let mut memory = WindowMemory::default();
        let secret_doc = "file:///Users/example/private/secret.rs";
        let secret_title = "Quarterly Secret Plan";
        memory.record(
            "com.example.App",
            vec![
                placed(1, 0),
                RememberedWindow {
                    workspace: WorkspaceId::named('K').unwrap(),
                    frame: frame(10),
                    floating: true,
                    tile: None,
                    document: Some(format!("  {secret_doc}  ")),
                    title: Some(format!("  {secret_title}  ")),
                },
            ],
            7,
        );
        let json = serde_json::to_string(&memory).unwrap();
        assert_eq!(
            json,
            r#"{"apps":{"com.example.App":{"updated_at":7,"windows":[{"workspace":1,"frame":{"x":0,"y":0,"width":400,"height":300}},{"workspace":"K","frame":{"x":10,"y":0,"width":400,"height":300},"floating":true,"document":"file:///Users/example/private/secret.rs","title":"Quarterly Secret Plan"}]}}}"#
        );
        let restored: WindowMemory = serde_json::from_str(&json).unwrap();
        restored.validate().unwrap();
        assert_eq!(restored, memory);

        // Debug formatting must never leak title or document strings.
        let candidate = cand(1, frame(0), Some(secret_doc), Some(secret_title));
        for debug in [
            format!("{memory:?}"),
            format!("{memory:#?}"),
            format!("{candidate:?}"),
        ] {
            assert!(!debug.contains(secret_doc), "Debug leaked document");
            assert!(!debug.contains(secret_title), "Debug leaked title");
        }

        // Validation rejects empty windows, empty/blank title or document, and over-long strings.
        let invalid: WindowMemory =
            serde_json::from_str(r#"{"apps":{"com.example.App":{"updated_at":1,"windows":[]}}}"#)
                .unwrap();
        assert!(invalid.validate().is_err());

        let too_long_doc = "x".repeat(MAX_DOCUMENT_LEN + 1);
        let overlong_doc: WindowMemory = serde_json::from_str(&format!(
            r#"{{"apps":{{"com.example.App":{{"updated_at":1,"windows":[{{"workspace":1,"frame":{{"x":0,"y":0,"width":400,"height":300}},"document":"{too_long_doc}"}}]}}}}}}"#
        ))
        .unwrap();
        assert!(overlong_doc.validate().is_err());

        let too_long_title = "y".repeat(MAX_TITLE_LEN + 1);
        let overlong_title: WindowMemory = serde_json::from_str(&format!(
            r#"{{"apps":{{"com.example.App":{{"updated_at":1,"windows":[{{"workspace":1,"frame":{{"x":0,"y":0,"width":400,"height":300}},"title":"{too_long_title}"}}]}}}}}}"#
        ))
        .unwrap();
        assert!(overlong_title.validate().is_err());

        let blank_title: WindowMemory = serde_json::from_str(
            r#"{"apps":{"com.example.App":{"updated_at":1,"windows":[{"workspace":1,"frame":{"x":0,"y":0,"width":400,"height":300},"title":"   "}]}}}"#,
        )
        .unwrap();
        assert!(blank_title.validate().is_err());

        // Normalization truncates safely on UTF-8 char boundaries.
        let emoji = "😀".repeat(MAX_TITLE_LEN + 10);
        let normalized = normalize_title(&emoji).unwrap();
        assert_eq!(normalized.chars().count(), MAX_TITLE_LEN);
    }
}
