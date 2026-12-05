//! Cross-workspace most-recently-used window history for the Desk Switcher (`⌘Tab`).
//!
//! Pure and title-free. A tile is known by its logical slot (`(WorkspaceId, SlotId)`), so a
//! native-tab replacement that rebinds the slot keeps its place; a float is known by its
//! window. Each entry also carries the physical window it last stood for, only as a hint to
//! follow it when it leaves its slot or float (a move to another workspace, Toggle Float).
//! The runtime decides which focus reports count; this module only orders what it is told.

use std::collections::VecDeque;

use crate::{PhysicalWindowId, SlotId, WorkspaceId};

/// The most windows the history remembers; older ones fall off the back.
pub const MRU_CAPACITY: usize = 64;

/// A window as the Desk Switcher knows it: its logical identity, never a native handle.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum WindowIdentity {
    /// A tile: its slot on its workspace.
    Tile {
        workspace: WorkspaceId,
        slot: SlotId,
    },
    /// A float (a summoned Scratchpad window included): its window.
    Float(PhysicalWindowId),
}

impl WindowIdentity {
    /// The target `switch-target` takes to focus this window on its workspace.
    #[must_use]
    pub const fn target(&self) -> SwitchWindowTarget {
        match self {
            Self::Tile { slot, .. } => SwitchWindowTarget::Slot(*slot),
            Self::Float(window) => SwitchWindowTarget::Window(window.window_id),
        }
    }
}

/// The window a switch focuses on the workspace it shows.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Deserialize, serde::Serialize)]
pub enum SwitchWindowTarget {
    /// The tile in this slot.
    Slot(SlotId),
    /// The window-server window with this number, tile or float.
    Window(u32),
}

impl std::fmt::Display for SwitchWindowTarget {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Slot(slot) => write!(formatter, "slot {}", slot.0),
            Self::Window(window_id) => write!(formatter, "window {window_id}"),
        }
    }
}

/// One remembered window.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MruEntry {
    pub identity: WindowIdentity,
    /// The workspace that owns it (a float's home; a tile's is its identity's).
    pub workspace: WorkspaceId,
    /// The physical window it last stood for.
    pub window: PhysicalWindowId,
}

/// Managed windows, most recently focused first, across every workspace.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WindowMru {
    entries: VecDeque<MruEntry>,
}

impl WindowMru {
    /// `entry` took focus: it moves to the front. Returns whether the order changed.
    pub fn touch(&mut self, entry: MruEntry) -> bool {
        if self.entries.front() == Some(&entry) {
            return false;
        }
        self.entries.retain(|known| !same_window(known, &entry));
        self.entries.push_front(entry);
        self.entries.truncate(MRU_CAPACITY);
        true
    }

    /// The most recently focused window.
    #[must_use]
    pub fn front(&self) -> Option<&MruEntry> {
        self.entries.front()
    }

    /// Every remembered window, most recent first.
    pub fn entries(&self) -> impl ExactSizeIterator<Item = &MruEntry> {
        self.entries.iter()
    }

    /// Where `identity` stands, 0 being the most recent.
    #[must_use]
    pub fn rank(&self, identity: &WindowIdentity) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| &entry.identity == identity)
    }

    /// Where a quick `⌘Tab` goes: the most recent window other than `current`.
    #[must_use]
    pub fn previous_target(&self, current: Option<&WindowIdentity>) -> Option<&MruEntry> {
        self.entries
            .iter()
            .find(|entry| Some(&entry.identity) != current)
    }

    /// The windows `workspace` owns, most recent first (`⌘\`` walks these).
    pub fn in_workspace(&self, workspace: WorkspaceId) -> impl Iterator<Item = &MruEntry> {
        self.entries
            .iter()
            .filter(move |entry| entry.workspace == workspace)
    }

    /// Re-reads every entry through `resolve`, which says what it stands for now: itself, the
    /// slot or float its window moved to, or nothing once the window is gone (closed, retired,
    /// hidden in the Scratchpad). Order is kept, and an entry that now names a window a more
    /// recent one already names is dropped. Returns whether anything changed.
    pub fn retain_resolved(
        &mut self,
        mut resolve: impl FnMut(&MruEntry) -> Option<MruEntry>,
    ) -> bool {
        let mut resolved: Option<VecDeque<MruEntry>> = None;
        for (index, entry) in self.entries.iter().enumerate() {
            let next = resolve(entry);
            if resolved.is_none() && next.as_ref() == Some(entry) {
                continue;
            }
            let out = resolved.get_or_insert_with(|| {
                let mut buf = VecDeque::with_capacity(self.entries.len());
                buf.extend(self.entries.iter().take(index).cloned());
                buf
            });
            if let Some(entry) = next
                && !out.iter().any(|known| same_window(known, &entry))
            {
                out.push_back(entry);
            }
        }
        if let Some(resolved) = resolved {
            let changed = resolved != self.entries;
            self.entries = resolved;
            changed
        } else {
            false
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Two entries for one window: the same logical identity, or the same physical window.
fn same_window(a: &MruEntry, b: &MruEntry) -> bool {
    a.identity == b.identity || a.window == b.window
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AppInstanceId;

    fn window(id: u32) -> PhysicalWindowId {
        PhysicalWindowId {
            app: AppInstanceId {
                pid: 1,
                launched_at: 1,
            },
            window_id: id,
        }
    }

    fn tile(workspace: u8, slot: u64, window_id: u32) -> MruEntry {
        let workspace = WorkspaceId::new(workspace).unwrap();
        MruEntry {
            identity: WindowIdentity::Tile {
                workspace,
                slot: SlotId(slot),
            },
            workspace,
            window: window(window_id),
        }
    }

    fn float(workspace: u8, window_id: u32) -> MruEntry {
        MruEntry {
            identity: WindowIdentity::Float(window(window_id)),
            workspace: WorkspaceId::new(workspace).unwrap(),
            window: window(window_id),
        }
    }

    fn order(mru: &WindowMru) -> Vec<u32> {
        mru.entries().map(|entry| entry.window.window_id).collect()
    }

    #[test]
    fn touching_moves_a_window_to_the_front_once() {
        let mut mru = WindowMru::default();
        assert!(mru.touch(tile(1, 1, 10)));
        assert!(mru.touch(tile(2, 2, 20)));
        assert!(mru.touch(float(1, 30)));
        assert!(!mru.touch(float(1, 30)));
        assert!(mru.touch(tile(1, 1, 10)));
        assert_eq!(order(&mru), vec![10, 30, 20]);
        assert_eq!(mru.rank(&tile(2, 2, 20).identity), Some(2));
    }

    #[test]
    fn a_rebound_slot_replaces_its_old_entry() {
        let mut mru = WindowMru::default();
        mru.touch(tile(1, 1, 10));
        mru.touch(tile(1, 2, 20));
        // A native tab took slot 1's place: the same slot, a new window.
        mru.touch(tile(1, 1, 11));
        assert_eq!(order(&mru), vec![11, 20]);
    }

    #[test]
    fn previous_target_skips_the_current_window() {
        let mut mru = WindowMru::default();
        assert_eq!(mru.previous_target(None), None);
        mru.touch(tile(1, 1, 10));
        let current = tile(1, 1, 10).identity;
        assert_eq!(mru.previous_target(Some(&current)), None);
        mru.touch(tile(2, 2, 20));
        let current = tile(2, 2, 20).identity;
        assert_eq!(
            mru.previous_target(Some(&current))
                .map(|entry| entry.window.window_id),
            Some(10)
        );
        // Focus on a window the history does not know: the most recent one.
        let unknown = float(3, 99).identity;
        assert_eq!(
            mru.previous_target(Some(&unknown))
                .map(|entry| entry.window.window_id),
            Some(20)
        );
    }

    #[test]
    fn in_workspace_keeps_recency_order() {
        let mut mru = WindowMru::default();
        mru.touch(tile(1, 1, 10));
        mru.touch(tile(2, 2, 20));
        mru.touch(float(1, 30));
        let one = WorkspaceId::ONE;
        let ids: Vec<_> = mru
            .in_workspace(one)
            .map(|entry| entry.window.window_id)
            .collect();
        assert_eq!(ids, vec![30, 10]);
    }

    #[test]
    fn resolving_follows_moves_drops_gone_windows_and_dedupes() {
        let mut mru = WindowMru::default();
        mru.touch(tile(1, 1, 10));
        mru.touch(tile(2, 2, 20));
        mru.touch(float(1, 30));
        mru.touch(tile(3, 4, 40));
        // 40 moved to workspace 1 as slot 7, 30 closed, and 20 floated on workspace 2.
        let changed = mru.retain_resolved(|entry| match entry.window.window_id {
            40 => Some(tile(1, 7, 40)),
            30 => None,
            20 => Some(float(2, 20)),
            _ => Some(entry.clone()),
        });
        assert!(changed);
        assert_eq!(order(&mru), vec![40, 20, 10]);
        assert_eq!(mru.rank(&tile(1, 7, 40).identity), Some(0));
        assert!(!mru.retain_resolved(|entry| Some(entry.clone())));
        // Two entries resolving to one window keep the more recent.
        mru.retain_resolved(|_| Some(tile(1, 1, 10)));
        assert_eq!(order(&mru), vec![10]);
    }

    #[test]
    fn the_history_is_capped() {
        let mut mru = WindowMru::default();
        for id in 0..(MRU_CAPACITY as u32 + 5) {
            mru.touch(float(1, id));
        }
        assert_eq!(mru.len(), MRU_CAPACITY);
        assert_eq!(
            mru.front().map(|entry| entry.window.window_id),
            Some(MRU_CAPACITY as u32 + 4)
        );
    }
}
