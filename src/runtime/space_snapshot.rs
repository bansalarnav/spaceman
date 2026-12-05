use super::*;

/// An engine's settled tile bindings, layout tree and focus state when its
/// macOS Space leaves the screen (#826).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct EngineSpaceSnapshot {
    pub(crate) slots: Vec<(crate::SlotId, PhysicalWindowId)>,
    pub(crate) layout: LayoutTree,
    pub(crate) insertion_focus: Option<crate::SlotId>,
    pub(crate) focus_order: Vec<crate::SlotId>,
}

impl EngineSpaceSnapshot {
    /// This snapshot with `kept` as its only tiles, dropping the others the
    /// way a closing tile leaves the layout: order and weights stay and, in
    /// Dwindle, auto-chosen splits re-orient to their new shape (#887).
    pub(crate) fn retain_windows(
        mut self,
        kept: &std::collections::HashSet<PhysicalWindowId>,
        settings: &Settings,
    ) -> Option<Self> {
        self.slots.retain(|(_, window)| kept.contains(window));
        if self.slots.is_empty() {
            return None;
        }
        let slots: Vec<Slot> = self
            .slots
            .iter()
            .map(|(id, window)| Slot {
                id: *id,
                binding: crate::BindingState::Bound(window.clone()),
            })
            .collect();
        self.layout.sync_near(
            self.layout.root_axis(),
            &slots,
            None,
            settings.layout,
            settings.canvas(),
        );
        self.layout.validate(&slots).ok()?;
        let has = |id: &crate::SlotId| slots.iter().any(|slot| slot.id == *id);
        self.insertion_focus = self.insertion_focus.filter(|id| has(id));
        self.focus_order.retain(|id| has(id));
        Some(self)
    }
}

impl Engine {
    /// Snapshot the workspace's settled tile bindings, layout tree and focus
    /// order when every slot is cleanly bound (#826).
    pub(crate) fn space_snapshot(&self) -> Option<EngineSpaceSnapshot> {
        let current = &self.model.workspace.slots;
        if current.is_empty() || self.layout.validate(current).is_err() {
            return None;
        }
        let mut slots = Vec::with_capacity(current.len());
        for slot in current {
            slots.push((slot.id, slot.bound_window()?.clone()));
        }
        Some(EngineSpaceSnapshot {
            slots,
            layout: self.layout.clone(),
            insertion_focus: self.insertion_focus,
            focus_order: self.focus_order.clone(),
        })
    }

    /// Commit a returning macOS Space's exact saved layout and slot bindings in
    /// place of re-inserting the same live windows as brand-new tiles (#826).
    pub(crate) fn accept_space_restore(
        &mut self,
        ticket: CycleTicket,
        observation: &NativeObservation,
        settings: &Settings,
        snapshot: EngineSpaceSnapshot,
    ) -> Result<Reconciliation, StaleCycle> {
        if self.pending != Some(ticket) || observation.cycle != ticket.cycle {
            return Err(StaleCycle {
                ticket,
                current_revision: self.revision,
            });
        }
        self.pending = None;
        self.evidence.non_tab_windows.clear();
        self.recalled_tiles.clear();
        self.known_bundles.clear();

        let restored_windows: std::collections::HashSet<_> =
            snapshot.slots.iter().map(|(_, window)| window).collect();
        let mut decisions = Vec::new();
        for existing in &self.model.workspace.slots {
            let window = existing.identity_window();
            if !restored_windows.contains(window) {
                decisions.push(crate::Decision::WindowRemoved {
                    slot: existing.id,
                    window: window.clone(),
                });
            }
        }
        for app_observation in &observation.applications {
            if let crate::AppObservation::Terminated { app } = app_observation {
                decisions.push(crate::Decision::ApplicationTerminated { app: app.clone() });
            }
        }
        for (slot_id, window) in &snapshot.slots {
            let already_bound = self
                .model
                .workspace
                .slots
                .iter()
                .any(|existing| existing.bound_window() == Some(window));
            if !already_bound {
                decisions.push(crate::Decision::WindowInserted {
                    slot: *slot_id,
                    window: window.clone(),
                });
            }
        }

        let slots: Vec<Slot> = snapshot
            .slots
            .into_iter()
            .map(|(id, window)| Slot {
                id,
                binding: crate::BindingState::Bound(window),
            })
            .collect();
        let min_next = slots
            .iter()
            .map(|slot| slot.id.0.saturating_add(1))
            .max()
            .unwrap_or(1);
        let next_slot_id = self.model.next_slot_id.max(min_next);
        let mut continuity = std::collections::HashMap::new();
        for app_observation in &observation.applications {
            if let crate::AppObservation::Complete {
                app,
                focused: Some(focused),
                ..
            } = app_observation
                && slots.iter().any(|slot| slot.belongs_to(&app.id))
            {
                continuity.insert(
                    app.id.clone(),
                    crate::model::AppContinuity {
                        previous_focused: Some(focused.clone()),
                    },
                );
            }
        }

        self.model = Model {
            workspace: crate::model::Workspace { slots },
            continuity,
            next_slot_id,
        };
        self.rebuild_index();
        self.layout = snapshot.layout;
        self.fit = None;
        self.insertion_focus = snapshot
            .insertion_focus
            .filter(|id| self.index.slot_to_idx.contains_key(id));
        self.focus_order = snapshot.focus_order;
        self.prune_focus_order();
        debug_assert!(self.model.validate().is_ok());
        debug_assert!(self.layout.validate(&self.model.workspace.slots).is_ok());

        let placements =
            placements_for_indexed(self.display_layout(), &self.model, &self.index, settings);
        self.evidence.previous_frames.clear();
        self.evidence
            .record_parts(observation, &self.model.workspace.slots, &placements);
        Ok(Reconciliation {
            model: self.model.clone(),
            placements,
            decisions,
        })
    }
}
