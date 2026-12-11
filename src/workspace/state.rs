//! The saved form of every workspace (`workspace-state.json`). In memory a
//! layout tree alone holds each workspace's split axis and tile weights; saving
//! projects them back out per slot so files written by earlier builds still load.
use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::{DisplaySelector, WorkspaceId};

/// A slot as saved: its tile's weight in its parent split rides along, so a
/// file with no layout tree (written before trees were saved) still restores
/// each tile's share.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct SavedSlot {
    pub(crate) id: crate::SlotId,
    pub(crate) weight: u32,
    pub(crate) binding: crate::BindingState,
}

impl SavedSlot {
    pub(crate) fn new(slot: &crate::Slot, layout: &crate::layout_tree::LayoutTree) -> Self {
        Self::with_weight(slot, layout.weight(slot.id).unwrap_or(1))
    }

    pub(crate) fn with_weight(slot: &crate::Slot, weight: u32) -> Self {
        Self {
            id: slot.id,
            weight,
            binding: slot.binding.clone(),
        }
    }

    pub(crate) fn slot(&self) -> crate::Slot {
        crate::Slot {
            id: self.id,
            binding: self.binding.clone(),
        }
    }

    fn identity_window(&self) -> &crate::PhysicalWindowId {
        match &self.binding {
            crate::BindingState::Bound(window) => window,
            crate::BindingState::Unresolved { previous, .. } => previous,
        }
    }
}

/// Saved workspaces `1–10` for one non-main display when `settings.per_display_workspaces` is on.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct SavedDisplayPool {
    pub(crate) selector: DisplaySelector,
    pub(crate) active: WorkspaceId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) previous: Option<WorkspaceId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) layouts: Vec<crate::layout_tree::LayoutTree>,
    pub(crate) slots: Vec<Vec<SavedSlot>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) floating: Vec<(crate::PhysicalWindowId, WorkspaceId)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) last_focused: Vec<Option<crate::SlotId>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) fullscreen_layout: Vec<bool>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct WorkspaceState {
    pub(super) active: Vec<(DisplaySelector, WorkspaceId)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) previous: Vec<(DisplaySelector, WorkspaceId)>,
    /// Per physical display ID, the lane it showed last, oldest first: which of
    /// two selectors naming one display is in front, across restarts (#386).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) fronts: Vec<(String, DisplaySelector)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) axes: Vec<crate::Axis>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) layouts: Vec<crate::layout_tree::LayoutTree>,
    pub(super) slots: Vec<Vec<SavedSlot>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) floating: Vec<(crate::PhysicalWindowId, WorkspaceId)>,
    /// Floating windows pinned by hand (`spaceman ctl pin`) to show on every workspace.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) pinned: Vec<crate::PhysicalWindowId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) last_focused: Vec<Option<crate::SlotId>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) fullscreen_layout: Vec<bool>,
    /// Workspaces in Scrolling Layout.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) scrolling_layout: Vec<bool>,
    /// Legacy per-window maximize intent. A populated entry migrates the
    /// workspace into fullscreen layout mode.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) maximized: Vec<Option<crate::SlotId>>,
    /// Extra per-display workspace sets `1–10` when `settings.per_display_workspaces` is on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) display_pools: Vec<SavedDisplayPool>,
}

impl WorkspaceState {
    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.slots.len() > WorkspaceId::COUNT
            || self.layouts.len() > WorkspaceId::COUNT
            || self.axes.len() > WorkspaceId::COUNT
            || self.last_focused.len() > WorkspaceId::COUNT
            || self.fullscreen_layout.len() > WorkspaceId::COUNT
            || self.scrolling_layout.len() > WorkspaceId::COUNT
            || self.maximized.len() > WorkspaceId::COUNT
        {
            return Err("workspace state contains more than 36 workspaces".into());
        }
        validate_workspace_lists(
            "workspace",
            &self.slots,
            &self.layouts,
            &[
                ("last-focused", &self.last_focused),
                ("maximized", &self.maximized),
            ],
        )?;
        if self.display_pools.len() > WorkspaceId::EXTRA_DISPLAY_POOLS {
            return Err("workspace state contains too many display workspace pools".into());
        }
        let mut selectors = HashSet::new();
        for pool in &self.display_pools {
            if pool.selector == DisplaySelector::Main {
                return Err("main display cannot use an extra workspace pool".into());
            }
            if !selectors.insert(&pool.selector) {
                return Err("duplicate display workspace pool selector".into());
            }
            if pool.active.number().is_none() {
                return Err("display pool active workspace must be 1 through 10".into());
            }
            if pool.previous.is_some_and(|ws| ws.number().is_none()) {
                return Err("display pool previous workspace must be 1 through 10".into());
            }
            if pool.slots.len() > WorkspaceId::NUMBERED_COUNT
                || pool.layouts.len() > WorkspaceId::NUMBERED_COUNT
                || pool.last_focused.len() > WorkspaceId::NUMBERED_COUNT
                || pool.fullscreen_layout.len() > WorkspaceId::NUMBERED_COUNT
            {
                return Err("display pool contains more than 10 workspaces".into());
            }
            validate_workspace_lists(
                "display pool workspace",
                &pool.slots,
                &pool.layouts,
                &[("last-focused", &pool.last_focused)],
            )?;
            if pool
                .floating
                .iter()
                .any(|(_, workspace)| workspace.number().is_none())
            {
                return Err("display pool floating workspace must be 1 through 10".into());
            }
        }
        let mut tiled = HashSet::new();
        let all_slots = self
            .slots
            .iter()
            .chain(self.display_pools.iter().flat_map(|pool| &pool.slots))
            .flatten();
        for window in all_slots.map(SavedSlot::identity_window) {
            if !tiled.insert(window) {
                return Err("tiled window is owned by multiple workspaces".into());
            }
        }
        let mut floating = HashSet::new();
        let all_floating = self
            .floating
            .iter()
            .chain(self.display_pools.iter().flat_map(|pool| &pool.floating));
        for (window, _) in all_floating {
            if tiled.contains(window) {
                return Err("window is both tiled and floating".into());
            }
            if !floating.insert(window) {
                return Err("floating window is owned by multiple workspaces".into());
            }
        }
        let mut pinned = HashSet::new();
        for window in &self.pinned {
            if !floating.contains(window) {
                return Err("pinned window is not floating".into());
            }
            if !pinned.insert(window) {
                return Err("pinned window is listed more than once".into());
            }
        }
        Ok(())
    }

    pub(crate) fn named_workspaces_in_use(&self) -> HashSet<WorkspaceId> {
        let mut used = self
            .active
            .iter()
            .chain(&self.previous)
            .map(|(_, workspace)| *workspace)
            .chain(self.floating.iter().map(|(_, workspace)| *workspace))
            .filter(|workspace| workspace.letter().is_some())
            .collect::<HashSet<_>>();
        for (index, slots) in self.slots.iter().enumerate() {
            let workspace = WorkspaceId::from_index(index);
            if workspace.letter().is_some() && !slots.is_empty() {
                used.insert(workspace);
            }
        }
        used
    }
}

fn validate_workspace_lists(
    label: &str,
    slots_list: &[Vec<SavedSlot>],
    layouts: &[crate::layout_tree::LayoutTree],
    intents: &[(&str, &[Option<crate::SlotId>])],
) -> Result<(), String> {
    for (index, slots) in slots_list.iter().enumerate() {
        let next_slot_id = slots
            .iter()
            .map(|slot| slot.id.0)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or("workspace slot ID cannot be incremented")?;
        if let Some(slot) = slots.iter().find(|slot| slot.weight == 0) {
            return Err(format!(
                "{label} {}: slot {} has zero weight",
                index + 1,
                slot.id.0
            ));
        }
        let slots = slots.iter().map(SavedSlot::slot).collect::<Vec<_>>();
        crate::Model {
            workspace: crate::model::Workspace {
                slots: slots.clone(),
            },
            continuity: HashMap::new(),
            next_slot_id,
        }
        .validate()
        .map_err(|error| format!("{label} {}: {error}", index + 1))?;
        if let Some(layout) = layouts.get(index) {
            layout
                .validate(&slots)
                .map_err(|error| format!("{label} {}: {error}", index + 1))?;
        }
    }
    if layouts.len() > slots_list.len() {
        return Err("workspace layouts have no matching slot state".into());
    }
    for &(name, list) in intents {
        for (index, slot) in list.iter().enumerate() {
            if let Some(slot) = slot
                && !slots_list
                    .get(index)
                    .is_some_and(|slots| slots.iter().any(|candidate| candidate.id == *slot))
            {
                return Err(format!(
                    "{label} {} {name} slot {} does not exist",
                    index + 1,
                    slot.0
                ));
            }
        }
    }
    Ok(())
}
