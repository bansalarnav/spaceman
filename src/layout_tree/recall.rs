//! Recording and restoring a tiled window's split position and weight relative
//! to its workspace neighbors.

use std::collections::HashMap;

use super::{Child, LayoutTree, Node, collect_slots};
use crate::{
    Axis, SlotId,
    window_memory::{
        MAX_BRANCH_BUNDLES, MAX_BUNDLE_ID_LEN, MAX_SPLIT_DEPTH, MAX_SPLIT_SIBLINGS,
        RememberedBranch, RememberedSplit, RememberedTile, SHARE_BPS_TOTAL,
    },
};

const WEIGHT_SCALE_MIN: u64 = 10_000;
const WEIGHT_SCALE_MAX: u64 = 1_000_000;

#[derive(Clone, Copy, Eq, PartialEq)]
enum ChildSide {
    Before,
    After,
    Unrelated,
}

impl LayoutTree {
    /// Records where `slot` sits relative to its workspace neighbors (by bundle ID)
    /// along each multi-child split from the root down to `slot`. Returns `None`
    /// when `slot` has no rememberable neighbors on the workspace.
    pub(crate) fn remember_tile(
        &self,
        slot: SlotId,
        slot_bundles: &HashMap<SlotId, &str>,
    ) -> Option<RememberedTile> {
        let mut splits = Vec::new();
        if !collect_splits(&self.root, slot, slot_bundles, &mut splits) {
            return None;
        }
        splits.truncate(MAX_SPLIT_DEPTH);
        (!splits.is_empty()).then_some(RememberedTile { splits })
    }

    /// Records where every tile in the tree sits relative to its workspace
    /// neighbors in a single top-down traversal, avoiding `O(S³)` repeated
    /// ancestor/subtree scans on deep Dwindle layouts.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn remember_all_tiles(
        &self,
        slot_bundles: &HashMap<SlotId, &str>,
    ) -> HashMap<SlotId, RememberedTile> {
        let mut out = HashMap::new();
        let mut path = Vec::with_capacity(MAX_SPLIT_DEPTH);
        collect_all_tiles(&self.root, slot_bundles, &mut path, &mut out);
        out
    }

    /// Inserts `slot` into `self` at its remembered split position and weight
    /// relative to whichever remembered neighbors are currently in `slot_bundles`.
    /// Returns `false` when `self` is empty or none of the remembered neighbors
    /// are present, leaving normal insertion to place the tile.
    pub(crate) fn insert_remembered(
        &mut self,
        slot: SlotId,
        tile: &RememberedTile,
        slot_bundles: &HashMap<SlotId, &str>,
    ) -> bool {
        if self.root.contains(slot) || tile.splits.is_empty() {
            return false;
        }
        if !node_matches_any(&self.root, slot_bundles, |bundle| {
            steps_mention(&tile.splits, bundle)
        }) {
            return false;
        }
        let inserted = place_in_node(&mut self.root, slot, &tile.splits, slot_bundles);
        if inserted {
            self.unwrap_single_split_root();
        }
        inserted
    }
}

fn collect_all_tiles(
    node: &Node,
    slot_bundles: &HashMap<SlotId, &str>,
    path: &mut Vec<RememberedSplit>,
    out: &mut HashMap<SlotId, RememberedTile>,
) {
    match node {
        Node::Leaf(slot) => {
            if !path.is_empty() {
                out.insert(
                    *slot,
                    RememberedTile {
                        splits: path.clone(),
                    },
                );
            }
        }
        Node::Split { axis, children, .. } => {
            if children.len() < 2 || path.len() >= MAX_SPLIT_DEPTH {
                for child in children {
                    collect_all_tiles(&child.node, slot_bundles, path, out);
                }
                return;
            }
            let total: u128 = children
                .iter()
                .map(|child| u128::from(child.weight.max(1)))
                .sum();
            let child_branches: Vec<Option<RememberedBranch>> = children
                .iter()
                .map(|child| {
                    let bundles = bundles_in_node(&child.node, slot_bundles);
                    (!bundles.is_empty()).then(|| RememberedBranch {
                        share_bps: bps_of(child.weight, total),
                        bundles,
                    })
                })
                .collect();
            for (idx, child) in children.iter().enumerate() {
                let before: Vec<RememberedBranch> = child_branches[..idx]
                    .iter()
                    .flatten()
                    .take(MAX_SPLIT_SIBLINGS)
                    .cloned()
                    .collect();
                let after: Vec<RememberedBranch> = child_branches[idx + 1..]
                    .iter()
                    .flatten()
                    .take(MAX_SPLIT_SIBLINGS)
                    .cloned()
                    .collect();
                let pushed = !before.is_empty() || !after.is_empty();
                if pushed {
                    path.push(RememberedSplit {
                        axis: *axis,
                        share_bps: bps_of(child.weight, total),
                        before,
                        after,
                    });
                }
                collect_all_tiles(&child.node, slot_bundles, path, out);
                if pushed {
                    path.pop();
                }
            }
        }
    }
}

fn collect_splits(
    node: &Node,
    slot: SlotId,
    slot_bundles: &HashMap<SlotId, &str>,
    out: &mut Vec<RememberedSplit>,
) -> bool {
    match node {
        Node::Leaf(existing) => *existing == slot,
        Node::Split { axis, children, .. } => {
            let Some(idx) = children.iter().position(|child| child.node.contains(slot)) else {
                return false;
            };
            if children.len() >= 2 {
                let total: u128 = children
                    .iter()
                    .map(|child| u128::from(child.weight.max(1)))
                    .sum();
                let before = branches_from(&children[..idx], total, slot_bundles);
                let after = branches_from(&children[idx + 1..], total, slot_bundles);
                if !before.is_empty() || !after.is_empty() {
                    out.push(RememberedSplit {
                        axis: *axis,
                        share_bps: bps_of(children[idx].weight, total),
                        before,
                        after,
                    });
                }
            }
            collect_splits(&children[idx].node, slot, slot_bundles, out)
        }
    }
}

fn branches_from(
    children: &[Child],
    total_weight: u128,
    slot_bundles: &HashMap<SlotId, &str>,
) -> Vec<RememberedBranch> {
    children
        .iter()
        .filter_map(|child| {
            let bundles = bundles_in_node(&child.node, slot_bundles);
            (!bundles.is_empty()).then(|| RememberedBranch {
                share_bps: bps_of(child.weight, total_weight),
                bundles,
            })
        })
        .take(MAX_SPLIT_SIBLINGS)
        .collect()
}

fn bundles_in_node(node: &Node, slot_bundles: &HashMap<SlotId, &str>) -> Vec<String> {
    let mut leaves = Vec::new();
    collect_slots(node, &mut leaves);
    let mut bundles = Vec::new();
    for leaf in leaves {
        let Some(&bundle) = slot_bundles.get(&leaf) else {
            continue;
        };
        if bundle.is_empty() || bundle.len() > MAX_BUNDLE_ID_LEN || bundle == "unknown" {
            continue;
        }
        if !bundles.iter().any(|existing| existing == bundle) {
            bundles.push(bundle.to_owned());
            if bundles.len() >= MAX_BRANCH_BUNDLES {
                break;
            }
        }
    }
    bundles
}

fn bps_of(weight: u32, total: u128) -> u16 {
    if total == 0 {
        return SHARE_BPS_TOTAL / 2;
    }
    let scaled = (u128::from(weight.max(1)) * u128::from(SHARE_BPS_TOTAL) + total / 2) / total;
    scaled.clamp(1, u128::from(SHARE_BPS_TOTAL - 1)) as u16
}

fn place_in_node(
    node: &mut Node,
    slot: SlotId,
    mut steps: &[RememberedSplit],
    slot_bundles: &HashMap<SlotId, &str>,
) -> bool {
    if let Node::Split { children, .. } = node
        && children.len() == 1
        && matches!(children[0].node, Node::Split { .. })
    {
        return place_in_node(&mut children[0].node, slot, steps, slot_bundles);
    }

    while let Some((first, rest)) = steps.split_first() {
        if node_matches_any(node, slot_bundles, |bundle| step_mentions(first, bundle)) {
            break;
        }
        steps = rest;
    }
    let Some((step, rest)) = steps.split_first() else {
        return false;
    };

    match node {
        Node::Leaf(existing) => {
            let existing_leaf = Node::Leaf(*existing);
            let (new_before, matched_bps) = side_for_subtree(&existing_leaf, step, slot_bundles);
            let (w_existing, w_new) = pair_weights(step.share_bps, matched_bps);
            *node = split_two(
                step.axis,
                new_before,
                slot,
                w_new,
                existing_leaf,
                w_existing,
            );
            true
        }
        Node::Split {
            axis,
            auto_axis,
            children,
        } if children.len() == 1 => {
            let existing = children.remove(0).node;
            let (new_before, matched_bps) = side_for_subtree(&existing, step, slot_bundles);
            let (w_existing, w_new) = pair_weights(step.share_bps, matched_bps);
            *axis = step.axis;
            *auto_axis = false;
            *children = ordered_pair(new_before, slot, w_new, existing, w_existing);
            true
        }
        Node::Split {
            axis,
            auto_axis,
            children,
        } => {
            let matching_indices: Vec<usize> = (0..children.len())
                .filter(|&i| {
                    node_matches_any(&children[i].node, slot_bundles, |bundle| {
                        steps_mention(steps, bundle)
                    })
                })
                .collect();
            if matching_indices.is_empty() {
                return false;
            }
            if matching_indices.len() == 1 {
                let only = matching_indices[0];
                let child_same_axis = matches!(
                    &children[only].node,
                    Node::Split { axis: child_axis, .. } if *child_axis == step.axis
                );
                if *axis != step.axis || child_same_axis {
                    return place_in_node(&mut children[only].node, slot, steps, slot_bundles);
                }
            }

            if *axis == step.axis {
                if let Some(inner_idx) = find_inner_child(children, step, rest, slot_bundles) {
                    return place_in_node(&mut children[inner_idx].node, slot, rest, slot_bundles);
                }
                normalize_split_weights(children);
                let (insert_at, w_matched, s_matched) =
                    classify_children(children, step, slot_bundles);
                let new_weight = scaled_weight(w_matched, step.share_bps, s_matched);
                children.insert(
                    insert_at,
                    Child {
                        weight: new_weight,
                        node: Node::Leaf(slot),
                    },
                );
                *auto_axis = false;
                true
            } else {
                let (new_before, matched_bps) = side_for_subtree(node, step, slot_bundles);
                let (w_existing, w_new) = pair_weights(step.share_bps, matched_bps);
                let existing = std::mem::replace(node, Node::Leaf(slot));
                *node = split_two(step.axis, new_before, slot, w_new, existing, w_existing);
                true
            }
        }
    }
}

fn find_inner_child(
    children: &[Child],
    step: &RememberedSplit,
    rest: &[RememberedSplit],
    slot_bundles: &HashMap<SlotId, &str>,
) -> Option<usize> {
    if rest.is_empty() {
        return None;
    }
    if let Some(unambiguous) = (0..children.len()).find(|&i| {
        node_matches_any(&children[i].node, slot_bundles, |b| steps_mention(rest, b))
            && !node_matches_any(&children[i].node, slot_bundles, |b| step_mentions(step, b))
    }) {
        return Some(unambiguous);
    }
    let step_children: Vec<usize> = (0..children.len())
        .filter(|&i| node_matches_any(&children[i].node, slot_bundles, |b| step_mentions(step, b)))
        .collect();
    let max_siblings = step.before.len() + step.after.len();
    if step_children.len() > max_siblings {
        let pick = step.before.len().min(step_children.len() - 1);
        let candidate = step_children[pick];
        if node_matches_any(&children[candidate].node, slot_bundles, |b| {
            steps_mention(rest, b)
        }) {
            return Some(candidate);
        }
    }
    None
}

fn classify_children(
    children: &[Child],
    step: &RememberedSplit,
    slot_bundles: &HashMap<SlotId, &str>,
) -> (usize, u64, u32) {
    let mut sides = vec![ChildSide::Unrelated; children.len()];
    let mut matched_before = vec![false; step.before.len()];
    let mut matched_after = vec![false; step.after.len()];
    let mut ambiguous = Vec::new();

    for (idx, child) in children.iter().enumerate() {
        let in_before = node_matches_branches(&child.node, &step.before, slot_bundles);
        let in_after = node_matches_branches(&child.node, &step.after, slot_bundles);
        match (in_before, in_after) {
            (true, false) => {
                sides[idx] = ChildSide::Before;
                mark_matching_branches(
                    &child.node,
                    &step.before,
                    slot_bundles,
                    &mut matched_before,
                );
            }
            (false, true) => {
                sides[idx] = ChildSide::After;
                mark_matching_branches(&child.node, &step.after, slot_bundles, &mut matched_after);
            }
            (true, true) => ambiguous.push(idx),
            (false, false) => {}
        }
    }

    for idx in ambiguous {
        let seen_after = sides[..idx].contains(&ChildSide::After);
        let before_slot = (!seen_after)
            .then(|| {
                (0..step.before.len()).find(|&b| {
                    !matched_before[b]
                        && node_matches_branch(&children[idx].node, &step.before[b], slot_bundles)
                })
            })
            .flatten();
        if let Some(b) = before_slot {
            sides[idx] = ChildSide::Before;
            matched_before[b] = true;
        } else if let Some(a) = (0..step.after.len()).find(|&a| {
            !matched_after[a]
                && node_matches_branch(&children[idx].node, &step.after[a], slot_bundles)
        }) {
            sides[idx] = ChildSide::After;
            matched_after[a] = true;
        } else {
            sides[idx] = ChildSide::After;
        }
    }

    let first_after = sides.iter().position(|&side| side == ChildSide::After);
    let last_before_in_order = sides
        .iter()
        .enumerate()
        .rev()
        .find(|&(idx, side)| *side == ChildSide::Before && first_after.is_none_or(|fa| idx < fa))
        .map(|(idx, _)| idx);
    let insert_at = last_before_in_order
        .map(|idx| idx + 1)
        .or(first_after)
        .or_else(|| {
            sides
                .iter()
                .rposition(|&side| side == ChildSide::Before)
                .map(|idx| idx + 1)
        })
        .unwrap_or(children.len());

    let w_matched: u64 = children
        .iter()
        .zip(&sides)
        .filter(|(_, side)| **side != ChildSide::Unrelated)
        .map(|(child, _)| u64::from(child.weight.max(1)))
        .sum();
    let s_before: u32 = step
        .before
        .iter()
        .zip(&matched_before)
        .filter(|(_, is_matched)| **is_matched)
        .map(|(branch, _)| u32::from(branch.share_bps))
        .sum();
    let s_after: u32 = step
        .after
        .iter()
        .zip(&matched_after)
        .filter(|(_, is_matched)| **is_matched)
        .map(|(branch, _)| u32::from(branch.share_bps))
        .sum();
    let s_matched = if s_before + s_after > 0 {
        s_before + s_after
    } else {
        u32::from(SHARE_BPS_TOTAL.saturating_sub(step.share_bps)).max(1)
    };
    (insert_at, w_matched.max(1), s_matched)
}

fn side_for_subtree(
    subtree: &Node,
    step: &RememberedSplit,
    slot_bundles: &HashMap<SlotId, &str>,
) -> (bool, u32) {
    let before_bps: u32 = step
        .before
        .iter()
        .filter(|branch| node_matches_branch(subtree, branch, slot_bundles))
        .map(|branch| u32::from(branch.share_bps))
        .sum();
    let after_bps: u32 = step
        .after
        .iter()
        .filter(|branch| node_matches_branch(subtree, branch, slot_bundles))
        .map(|branch| u32::from(branch.share_bps))
        .sum();
    if after_bps > before_bps {
        (true, after_bps)
    } else if before_bps > 0 {
        (false, before_bps)
    } else {
        let fallback = step.before.first().or_else(|| step.after.first()).map_or(
            u32::from(SHARE_BPS_TOTAL.saturating_sub(step.share_bps)),
            |b| u32::from(b.share_bps),
        );
        (false, fallback.max(1))
    }
}

fn pair_weights(new_bps: u16, existing_bps: u32) -> (u32, u32) {
    let existing = existing_bps.max(1).saturating_mul(10);
    let new = u32::from(new_bps.max(1)).saturating_mul(10);
    (existing, new)
}

fn scaled_weight(existing_weight: u64, new_bps: u16, existing_bps: u32) -> u32 {
    let denom = u128::from(existing_bps.max(1));
    let numer = u128::from(existing_weight.max(1)) * u128::from(new_bps.max(1));
    ((numer + denom / 2) / denom).clamp(1, u128::from(u32::MAX / 2)) as u32
}

fn normalize_split_weights(children: &mut [Child]) {
    let sum: u64 = children
        .iter()
        .map(|child| u64::from(child.weight.max(1)))
        .sum();
    if sum == 0 {
        return;
    }
    if sum < WEIGHT_SCALE_MIN {
        let factor = (WEIGHT_SCALE_MIN.div_ceil(sum)).max(1) as u32;
        for child in children {
            child.weight = child.weight.max(1).saturating_mul(factor);
        }
    } else if sum > WEIGHT_SCALE_MAX {
        for child in children {
            let scaled =
                (u128::from(child.weight.max(1)) * 100_000 + u128::from(sum) / 2) / u128::from(sum);
            child.weight = scaled.max(1) as u32;
        }
    }
}

fn split_two(
    axis: Axis,
    new_before: bool,
    slot: SlotId,
    w_new: u32,
    existing: Node,
    w_existing: u32,
) -> Node {
    Node::Split {
        axis,
        auto_axis: false,
        children: ordered_pair(new_before, slot, w_new, existing, w_existing),
    }
}

fn ordered_pair(
    new_before: bool,
    slot: SlotId,
    w_new: u32,
    existing: Node,
    w_existing: u32,
) -> Vec<Child> {
    let new_child = Child {
        weight: w_new.max(1),
        node: Node::Leaf(slot),
    };
    let existing_child = Child {
        weight: w_existing.max(1),
        node: existing,
    };
    if new_before {
        vec![new_child, existing_child]
    } else {
        vec![existing_child, new_child]
    }
}

fn steps_mention(steps: &[RememberedSplit], bundle: &str) -> bool {
    steps.iter().any(|step| step_mentions(step, bundle))
}

fn step_mentions(step: &RememberedSplit, bundle: &str) -> bool {
    step.before
        .iter()
        .chain(&step.after)
        .any(|branch| branch.bundles.iter().any(|b| b == bundle))
}

fn node_matches_branches(
    node: &Node,
    branches: &[RememberedBranch],
    slot_bundles: &HashMap<SlotId, &str>,
) -> bool {
    branches
        .iter()
        .any(|branch| node_matches_branch(node, branch, slot_bundles))
}

fn mark_matching_branches(
    node: &Node,
    branches: &[RememberedBranch],
    slot_bundles: &HashMap<SlotId, &str>,
    marked: &mut [bool],
) {
    for (branch, flag) in branches.iter().zip(marked.iter_mut()) {
        if node_matches_branch(node, branch, slot_bundles) {
            *flag = true;
        }
    }
}

fn node_matches_branch(
    node: &Node,
    branch: &RememberedBranch,
    slot_bundles: &HashMap<SlotId, &str>,
) -> bool {
    node_matches_any(node, slot_bundles, |bundle| {
        branch.bundles.iter().any(|candidate| candidate == bundle)
    })
}

fn node_matches_any(
    node: &Node,
    slot_bundles: &HashMap<SlotId, &str>,
    predicate: impl Fn(&str) -> bool + Copy,
) -> bool {
    match node {
        Node::Leaf(slot) => slot_bundles
            .get(slot)
            .is_some_and(|bundle| predicate(bundle)),
        Node::Split { children, .. } => children
            .iter()
            .any(|child| node_matches_any(&child.node, slot_bundles, predicate)),
    }
}
