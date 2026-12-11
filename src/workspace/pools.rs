//! Per-display workspace pools (`1–10` per display) when `settings.per_display_workspaces` is on.
//!
//! Pool `0` holds the main display's numbered workspaces (`WorkspaceId(1..=10)`), while pools
//! `1..=EXTRA_DISPLAY_POOLS` hold extra connected displays' independent `1–10` sets.

use crate::layout_tree::LayoutTree;

use super::{
    DeckMode, DisplaySelector, WorkspaceId, Workspaces,
    state::{SavedDisplayPool, SavedSlot},
};

impl Workspaces {
    #[must_use]
    pub const fn is_per_display(&self) -> bool {
        self.per_display
    }

    pub(crate) fn set_per_display(&mut self, enabled: bool) {
        if self.per_display == enabled {
            return;
        }
        self.per_display = enabled;
        if enabled {
            for workspace in WorkspaceId::numbered() {
                self.enable(workspace);
                self.assignments[workspace.index()] = DisplaySelector::Main;
            }
            if self
                .displays
                .lane(&DisplaySelector::Main)
                .is_none_or(|ws| ws.pool() != Some(0) && ws.letter().is_none())
            {
                self.displays
                    .set_lane(DisplaySelector::Main, WorkspaceId::ONE);
            }
            if self
                .displays
                .lane(&DisplaySelector::Secondary)
                .is_some_and(|ws| ws.pool() == Some(0))
            {
                self.displays.remove_lane(&DisplaySelector::Secondary);
                self.displays.remove_previous(&DisplaySelector::Secondary);
            }
            self.bind_pool_selector(1, DisplaySelector::Secondary);
        } else {
            for pool in 1..=WorkspaceId::EXTRA_DISPLAY_POOLS {
                self.rehome_pool_to_main(pool, crate::config::LayoutMode::Dwindle);
                self.disable_pool(pool);
            }
            for workspace in WorkspaceId::numbered() {
                let default = Self::default_assignment(workspace);
                self.assignments[workspace.index()] = default;
            }
            if self.displays.lane(&DisplaySelector::Main).is_none() {
                self.displays
                    .set_lane(DisplaySelector::Main, WorkspaceId::ONE);
            }
            if self.displays.lane(&DisplaySelector::Secondary).is_none() {
                self.displays
                    .set_lane(DisplaySelector::Secondary, WorkspaceId::SIX);
            }
        }
    }

    pub(crate) fn pool_for_selector(&self, selector: &DisplaySelector) -> Option<usize> {
        if *selector == DisplaySelector::Main {
            return Some(0);
        }
        (1..=WorkspaceId::EXTRA_DISPLAY_POOLS).find(|&pool| {
            WorkspaceId::for_pool(pool, 1)
                .is_some_and(|ws| self.is_enabled(ws) && self.assignment(ws) == selector)
        })
    }

    pub(crate) fn bind_pool_selector(&mut self, pool: usize, selector: DisplaySelector) {
        for number in 1..=WorkspaceId::NUMBERED_COUNT as u8 {
            if let Some(ws) = WorkspaceId::for_pool(pool, number) {
                self.enable(ws);
                self.assignments[ws.index()] = selector.clone();
            }
        }
        if self
            .displays
            .lane(&selector)
            .is_none_or(|ws| ws.pool() != Some(pool))
            && let Some(first) = WorkspaceId::for_pool(pool, 1)
        {
            self.displays.set_lane(selector, first);
        }
    }

    pub(crate) fn upgrade_pool_selector(
        &mut self,
        pool: usize,
        from: &DisplaySelector,
        to: DisplaySelector,
    ) {
        if *from == to {
            return;
        }
        for number in 1..=WorkspaceId::NUMBERED_COUNT as u8 {
            if let Some(ws) = WorkspaceId::for_pool(pool, number) {
                self.assignments[ws.index()] = to.clone();
            }
        }
        if let Some(active) = self
            .displays
            .lane(from)
            .filter(|ws| ws.pool() == Some(pool))
        {
            self.displays.remove_lane(from);
            self.displays.set_lane(to.clone(), active);
        } else if let Some(first) = WorkspaceId::for_pool(pool, 1) {
            self.displays.set_lane(to.clone(), first);
        }
        if let Some(prev) = self
            .displays
            .previous(from)
            .filter(|ws| ws.pool() == Some(pool))
        {
            self.displays.remove_previous(from);
            self.displays.set_previous(to.clone(), prev);
        }
        self.displays.rename_front_lanes(from, &to);
    }

    pub(crate) fn claim_free_pool(&mut self, selector: DisplaySelector) -> Option<usize> {
        if let Some(existing) = self.pool_for_selector(&selector) {
            return Some(existing);
        }
        let free = (1..=WorkspaceId::EXTRA_DISPLAY_POOLS)
            .find(|&pool| WorkspaceId::for_pool(pool, 1).is_some_and(|ws| !self.is_enabled(ws)))?;
        self.bind_pool_selector(free, selector);
        Some(free)
    }

    pub(crate) fn disable_pool(&mut self, pool: usize) {
        if pool == 0 || pool > WorkspaceId::EXTRA_DISPLAY_POOLS {
            return;
        }
        let selector = WorkspaceId::for_pool(pool, 1).map(|ws| self.assignment(ws).clone());
        for number in 1..=WorkspaceId::NUMBERED_COUNT as u8 {
            if let Some(ws) = WorkspaceId::for_pool(pool, number) {
                self.enabled.remove(&ws);
                self.assignments[ws.index()] = DisplaySelector::Secondary;
                self.last_focused[ws.index()] = None;
                self.last_focused_float[ws.index()] = None;
                self.decks[ws.index()] = DeckMode::Split;
            }
        }
        if let Some(selector) = selector {
            if self
                .displays
                .lane(&selector)
                .is_some_and(|ws| ws.pool() == Some(pool))
            {
                self.displays.remove_lane(&selector);
            }
            if self
                .displays
                .previous(&selector)
                .is_some_and(|ws| ws.pool() == Some(pool))
            {
                self.displays.remove_previous(&selector);
            }
        }
    }

    /// Moves every slot and float from `pool`'s `1..=10` into Main's `1..=10`, returning every
    /// window moved alongside `(source, target)`.
    pub(crate) fn rehome_pool_to_main(
        &mut self,
        pool: usize,
        mode: crate::config::LayoutMode,
    ) -> Vec<(crate::PhysicalWindowId, WorkspaceId, WorkspaceId)> {
        let mut moved = Vec::new();
        if pool == 0 || pool > WorkspaceId::EXTRA_DISPLAY_POOLS {
            return moved;
        }
        for number in 1..=WorkspaceId::NUMBERED_COUNT as u8 {
            let (Some(source), Some(target)) = (
                WorkspaceId::for_pool(pool, number),
                WorkspaceId::new(number).ok(),
            ) else {
                continue;
            };
            let slots = self
                .engine_mut(source)
                .take_all_slots(mode, crate::Rect::default());
            for slot in slots {
                let window = slot.identity_window().clone();
                self.engine_mut(target)
                    .insert_slot_with(slot, mode, crate::Rect::default(), None);
                moved.push((window, source, target));
            }
            for window in self.rehome_residency(source, target) {
                moved.push((window, source, target));
            }
            self.prune_intents(source);
        }
        moved
    }

    pub(super) fn saved_display_pools(&self) -> Vec<SavedDisplayPool> {
        if !self.per_display {
            return Vec::new();
        }
        let default_layout = LayoutTree::default();
        let mut pools = Vec::new();
        for pool in 1..=WorkspaceId::EXTRA_DISPLAY_POOLS {
            let Some(first) = WorkspaceId::for_pool(pool, 1) else {
                continue;
            };
            if !self.is_enabled(first) {
                continue;
            }
            let selector = self.assignment(first).clone();
            let workspaces: Vec<WorkspaceId> = (1..=WorkspaceId::NUMBERED_COUNT as u8)
                .filter_map(|number| WorkspaceId::for_pool(pool, number))
                .collect();
            let has_content = workspaces.iter().any(|&ws| {
                let engine = self.engine(ws);
                !engine.model().workspace.slots.is_empty() || *engine.layout() != default_layout
            }) || self
                .floating_entries()
                .any(|(_, owner)| owner.pool() == Some(pool));
            let active = self
                .displays
                .lane(&selector)
                .filter(|ws| ws.pool() == Some(pool));
            // Skip the untouched placeholder Secondary pool when nothing has used it yet.
            if selector == DisplaySelector::Secondary
                && !has_content
                && active == Some(first)
                && self.displays.previous(&selector).is_none()
            {
                continue;
            }
            let active_ws = active.unwrap_or(first).canonical();
            let previous = self
                .displays
                .previous(&selector)
                .filter(|ws| ws.pool() == Some(pool) && ws.canonical() != active_ws)
                .map(WorkspaceId::canonical);
            let layouts = workspaces
                .iter()
                .map(|&ws| self.engine(ws).layout().clone())
                .collect();
            let slots = workspaces
                .iter()
                .map(|&ws| {
                    let engine = self.engine(ws);
                    engine
                        .model()
                        .workspace
                        .slots
                        .iter()
                        .map(|slot| SavedSlot::new(slot, engine.layout()))
                        .collect()
                })
                .collect();
            let mut floating: Vec<_> = self
                .floating_entries()
                .filter(|(_, owner)| owner.pool() == Some(pool))
                .map(|(window, owner)| (window.clone(), owner.canonical()))
                .collect();
            floating.sort();
            let focused_vec: Vec<_> = workspaces
                .iter()
                .map(|&ws| self.last_focused[ws.index()])
                .collect();
            let last_focused_len = focused_vec
                .iter()
                .rposition(Option::is_some)
                .map_or(0, |index| index + 1);
            let deck_vec: Vec<_> = workspaces
                .iter()
                .map(|&ws| self.decks[ws.index()].is_monocle())
                .collect();
            let deck_len = deck_vec
                .iter()
                .rposition(|&enabled| enabled)
                .map_or(0, |index| index + 1);
            pools.push(SavedDisplayPool {
                selector,
                active: active_ws,
                previous,
                layouts,
                slots,
                floating,
                last_focused: focused_vec[..last_focused_len].to_vec(),
                fullscreen_layout: deck_vec[..deck_len].to_vec(),
            });
        }
        pools.sort_by(|left, right| left.selector.cmp(&right.selector));
        pools
    }

    pub(super) fn restore_display_pools(&mut self, pools: Vec<SavedDisplayPool>) {
        if pools.is_empty() {
            return;
        }
        if !self.per_display {
            // If per_display_workspaces was turned off while stopped, merge saved pool windows
            // into Main's 1..=10 so no parked window is ever left unowned.
            for pool in pools {
                for (index, saved) in pool
                    .slots
                    .into_iter()
                    .take(WorkspaceId::NUMBERED_COUNT)
                    .enumerate()
                {
                    let target = WorkspaceId::from_index(index);
                    for saved in saved {
                        let mut slot = saved.slot();
                        if let crate::BindingState::Unresolved { since, .. } = &mut slot.binding {
                            *since = 0;
                        }
                        self.engine_mut(target).insert_slot(slot);
                    }
                }
                for (window, workspace) in pool.floating {
                    if self.workspace_of_any(&window).is_none() {
                        self.float(window, workspace.canonical(), super::FloatCause::Restored);
                    }
                }
            }
            return;
        }
        for pool in 1..=WorkspaceId::EXTRA_DISPLAY_POOLS {
            self.disable_pool(pool);
        }
        for (offset, saved_pool) in pools
            .into_iter()
            .take(WorkspaceId::EXTRA_DISPLAY_POOLS)
            .enumerate()
        {
            let pool = offset + 1;
            let selector = saved_pool.selector;
            self.bind_pool_selector(pool, selector.clone());
            for (index, saved) in saved_pool
                .slots
                .into_iter()
                .take(WorkspaceId::NUMBERED_COUNT)
                .enumerate()
            {
                let Some(workspace) = WorkspaceId::for_pool(pool, (index + 1) as u8) else {
                    continue;
                };
                for saved in &saved {
                    let mut slot = saved.slot();
                    if let crate::BindingState::Unresolved { since, .. } = &mut slot.binding {
                        *since = 0;
                    }
                    self.engine_mut(workspace).insert_slot(slot);
                }
                let layout = saved_pool.layouts.get(index).cloned().unwrap_or_else(|| {
                    LayoutTree::weighted_flat(
                        crate::Axis::default(),
                        saved.iter().map(|slot| (slot.id, slot.weight)),
                    )
                });
                self.engine_mut(workspace).restore_layout(layout);
            }
            if let Some(number) = saved_pool.active.number()
                && let Some(active) = WorkspaceId::for_pool(pool, number)
            {
                self.displays.set_lane(selector.clone(), active);
            }
            if let Some(prev_num) = saved_pool.previous.and_then(WorkspaceId::number)
                && let Some(prev) = WorkspaceId::for_pool(pool, prev_num)
                && self.displays.lane(&selector) != Some(prev)
            {
                self.displays.set_previous(selector, prev);
            }
            for (window, ws) in saved_pool.floating {
                if let Some(number) = ws.number()
                    && let Some(target) = WorkspaceId::for_pool(pool, number)
                    && self.workspace_of_any(&window).is_none()
                {
                    self.float(window, target, super::FloatCause::Restored);
                }
            }
            for number in 1..=WorkspaceId::NUMBERED_COUNT as u8 {
                let Some(workspace) = WorkspaceId::for_pool(pool, number) else {
                    continue;
                };
                let index = (number - 1) as usize;
                self.last_focused[workspace.index()] = saved_pool
                    .last_focused
                    .get(index)
                    .copied()
                    .flatten()
                    .filter(|slot| self.has_slot(workspace, *slot));
                let monocle = saved_pool
                    .fullscreen_layout
                    .get(index)
                    .copied()
                    .unwrap_or(false);
                self.set_deck(workspace, DeckMode::from_flags(monocle, false));
            }
        }
    }
}
