use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};

use crate::{AppInstanceId, BindingState, PhysicalWindowId, Rect, Slot, SlotId};

/// Fast, deterministic non-cryptographic hasher for internal integer-keyed
/// indices (`SlotId`, `PhysicalWindowId`, `AppInstanceId`).
#[derive(Clone, Default)]
pub(super) struct FxBuildHasher;

impl BuildHasher for FxBuildHasher {
    type Hasher = FxHasher;

    fn build_hasher(&self) -> Self::Hasher {
        FxHasher(0)
    }
}

pub(super) struct FxHasher(u64);

impl Hasher for FxHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        let mut h = self.0;
        let (chunks, remainder) = bytes.as_chunks::<8>();
        for chunk in chunks {
            let v = u64::from_ne_bytes(*chunk);
            h = (h.rotate_left(5) ^ v).wrapping_mul(K);
        }
        for &b in remainder {
            h = (h.rotate_left(5) ^ u64::from(b)).wrapping_mul(K);
        }
        self.0 = h;
    }

    fn write_u32(&mut self, i: u32) {
        self.0 = (self.0.rotate_left(5) ^ u64::from(i)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    fn write_i32(&mut self, i: i32) {
        self.write_u32(i as u32);
    }
}

pub(super) type FxHashMap<K, V> = HashMap<K, V, FxBuildHasher>;

#[derive(Clone, Debug, Default)]
pub(super) struct EngineIndex {
    pub(super) slot_to_idx: FxHashMap<SlotId, usize>,
    pub(super) window_to_idx: FxHashMap<PhysicalWindowId, usize>,
    pub(super) app_bound_counts: FxHashMap<AppInstanceId, usize>,
    pub(super) unresolved_count: usize,
    pub(super) seen_gen: Vec<u32>,
    epoch: u32,
    /// Last frame recorded into `evidence.previous_frames` per slot index, so
    /// steady-state cycles skip redundant `HashMap` inserts when a window has
    /// not moved.
    pub(super) last_observed_frames: Vec<Option<Rect>>,
}

impl EngineIndex {
    pub(super) fn rebuild(&mut self, slots: &[Slot]) {
        self.slot_to_idx.clear();
        self.window_to_idx.clear();
        self.app_bound_counts.clear();
        self.unresolved_count = 0;
        self.slot_to_idx.reserve(slots.len());
        self.window_to_idx.reserve(slots.len());
        for (idx, slot) in slots.iter().enumerate() {
            self.slot_to_idx.insert(slot.id, idx);
            match &slot.binding {
                BindingState::Bound(window) => {
                    self.window_to_idx.insert(window.clone(), idx);
                    *self.app_bound_counts.entry(window.app.clone()).or_insert(0) += 1;
                }
                BindingState::Unresolved { .. } => {
                    self.unresolved_count += 1;
                }
            }
        }
        if self.seen_gen.len() < slots.len() {
            self.seen_gen.resize(slots.len(), 0);
        }
        self.last_observed_frames.clear();
        self.last_observed_frames.resize(slots.len(), None);
    }

    pub(super) fn next_epoch(&mut self, len: usize) -> u32 {
        if self.seen_gen.len() < len {
            self.seen_gen.resize(len, 0);
        }
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.seen_gen.fill(0);
            self.epoch = 1;
        }
        self.epoch
    }
}

pub(super) fn placements_for_indexed(
    layout: &crate::layout_tree::LayoutTree,
    model: &crate::Model,
    index: &EngineIndex,
    settings: &crate::Settings,
) -> Vec<crate::Placement> {
    let raw = layout.placements_with_capacity(settings.canvas(), model.workspace.slots.len());
    settings
        .spacing
        .place(settings.usable(), raw)
        .into_iter()
        .filter_map(|(id, frame)| {
            let &idx = index.slot_to_idx.get(&id)?;
            Some(crate::Placement {
                slot: id,
                window: model.workspace.slots[idx].bound_window().cloned(),
                frame,
            })
        })
        .collect()
}
