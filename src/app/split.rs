use super::*;

/// Split axis: `Row` stacks panes side by side (split-right),
/// `Column` stacks them top-to-bottom (split-down).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitDir {
    Row,
    Column,
}

/// Ghostty `new_split:auto` — split along the pane's long axis so both
/// children stay closer to square: a pane wider than it is tall splits
/// side-by-side (right), a taller one splits top-to-bottom (down).
pub fn auto_split_dir(width: f32, height: f32) -> SplitDir {
    if width >= height {
        SplitDir::Row
    } else {
        SplitDir::Column
    }
}

/// Pane layout tree inside one tab. Leaves hold session ids.
#[derive(Clone)]
pub enum SplitNode {
    Leaf(u64),
    Split {
        dir: SplitDir,
        children: Vec<SplitNode>,
        /// Per-child main-axis sizes in points. Seeded from measured pane
        /// rects on first layout and kept by the divider drag; a
        /// `Binding` (not plain data) so the drag resizes the layout
        /// reactively without rewriting the watched tree mid-gesture.
        sizes: Binding<Vec<f32>>,
    },
}

impl SplitNode {
    /// Replace leaf `target` with a `dir` split containing
    /// `[target, new_leaf]` — the new pane takes half the target's slot,
    /// like tmux/iTerm pane splits. `slot_px` is the target leaf's
    /// main-axis extent in points — both children start at half of it.
    /// Split `target` along `dir`; `before` inserts the new leaf ahead of
    /// the target (left/up) instead of after it (right/down).
    pub(super) fn split(
        &mut self,
        dir: SplitDir,
        target: u64,
        new_id: u64,
        slot_px: f32,
        before: bool,
    ) -> bool {
        match self {
            Self::Leaf(id) if *id == target => {
                // The divider claims DIVIDER_PX of the slot; seed equal
                // shares of what remains so the row's frames sum to
                // exactly slot_px and report no overflow minimum.
                let half = (slot_px - DIVIDER_PX) / 2.0;
                let children = if before {
                    vec![Self::Leaf(new_id), Self::Leaf(target)]
                } else {
                    vec![Self::Leaf(target), Self::Leaf(new_id)]
                };
                *self = Self::Split {
                    dir,
                    children,
                    sizes: binding(vec![half, half]),
                };
                true
            }
            Self::Leaf(_) => false,
            Self::Split { children, .. } => children
                .iter_mut()
                .any(|c| c.split(dir, target, new_id, slot_px, before)),
        }
    }

    /// Remove leaf `sid`; collapse single-child splits. Returns the
    /// surviving tree, or `None` when `sid` was the only leaf.
    pub(super) fn remove(&self, sid: u64) -> Option<Self> {
        match self {
            Self::Leaf(id) if *id == sid => None,
            Self::Leaf(id) => Some(Self::Leaf(*id)),
            Self::Split {
                dir,
                children,
                sizes,
            } => {
                let recorded = sizes.snapshot();
                let kept: Vec<(f32, SplitNode)> = children
                    .iter()
                    .enumerate()
                    .filter_map(|(i, c)| {
                        c.remove(sid)
                            .map(|k| (recorded.as_slice().get(i).copied().unwrap_or(0.0), k))
                    })
                    .collect();
                match kept.as_slice() {
                    [] => None,
                    [(_, only)] => Some(only.clone()),
                    _ => Some(Self::Split {
                        dir: *dir,
                        children: kept.iter().map(|(_, c)| c.clone()).collect(),
                        sizes: binding(kept.iter().map(|(s, _)| *s).collect::<Vec<f32>>()),
                    }),
                }
            }
        }
    }

    /// Leaf session ids in document order.
    pub(super) fn leaves(&self) -> Vec<u64> {
        match self {
            Self::Leaf(id) => vec![*id],
            Self::Split { children, .. } => children.iter().flat_map(Self::leaves).collect(),
        }
    }

    /// Does this subtree contain leaf `id`?
    pub(super) fn contains(&self, id: u64) -> bool {
        match self {
            Self::Leaf(i) => *i == id,
            Self::Split { children, .. } => children.iter().any(|c| c.contains(id)),
        }
    }

    /// The leaf at the `first` (left/top) or last (right/bottom) edge.
    pub(super) fn edge_leaf(&self, first: bool) -> u64 {
        match self {
            Self::Leaf(id) => *id,
            Self::Split { children, .. } => {
                children[if first { 0 } else { children.len() - 1 }].edge_leaf(first)
            }
        }
    }

    /// Where a directional focus move from `focus` lands — the sibling
    /// subtree across the nearest matching-axis split that has one, or
    /// `None` at the layout's edge. `horizontal` selects left/right
    /// (`Row` splits), `forward` = right/down.
    pub(super) fn neighbor(&self, focus: u64, horizontal: bool, forward: bool) -> Option<u64> {
        let Self::Split { dir, children, .. } = self else {
            return None;
        };
        let i = children.iter().position(|c| c.contains(focus))?;
        if matches!(dir, SplitDir::Row) == horizontal {
            let j = if forward {
                i + 1
            } else {
                i.checked_sub(1).unwrap_or(usize::MAX)
            };
            if j < children.len() {
                // Enter the sibling from the edge facing the current pane.
                return Some(children[j].edge_leaf(forward));
            }
        }
        children[i].neighbor(focus, horizontal, forward)
    }

    /// Move the divider beside `focus` by `delta` main-axis points
    /// (positive = right/down). Picks the boundary on the signed side of
    /// the focused child — or its only boundary at an edge — and shifts
    /// it, clamping both panes at `MIN_PANE_PX` while the pair total
    /// stays constant. Recurses until a matching-axis split is found.
    pub(super) fn resize_focus(&self, focus: u64, horizontal: bool, delta: f32) -> bool {
        let Self::Split {
            dir,
            children,
            sizes,
        } = self
        else {
            return false;
        };
        let Some(i) = children.iter().position(|c| c.contains(focus)) else {
            return false;
        };
        if matches!(dir, SplitDir::Row) != horizontal {
            return children[i].resize_focus(focus, horizontal, delta);
        }
        let mut v = sizes.snapshot();
        if v.len() != children.len() || !v.iter().all(|s| *s > 0.0) {
            // Not seeded yet — nothing measured to redistribute.
            return true;
        }
        let b = if delta > 0.0 {
            i.min(children.len() - 2)
        } else {
            i.saturating_sub(1)
        };
        let pair = v[b] + v[b + 1];
        v[b] = (v[b] + delta).clamp(MIN_PANE_PX, pair - MIN_PANE_PX);
        v[b + 1] = pair - v[b];
        sizes.set(v);
        true
    }

    /// Give every split's children equal shares of their measured total
    /// (`equalize_splits` — tmux `select-layout -E`). Sizes are absolute
    /// points, so equal shares = total / k; unseeded splits stay
    /// untouched (they equalize by layout anyway).
    pub(super) fn equalize(&self) {
        if let Self::Split {
            children, sizes, ..
        } = self
        {
            let v = sizes.snapshot();
            if v.len() == children.len() && v.iter().all(|s| *s > 0.0) {
                let each = v.iter().sum::<f32>() / v.len() as f32;
                sizes.set(vec![each; v.len()]);
            }
            for c in children {
                c.equalize();
            }
        }
    }
}

/// A tab: one layout tree of panes plus a focused pane.
/// `Clone` shares the bindings (Rc-backed state), so a cloned item from
/// `waterui::reactive::collection::List` reads and writes the same tab state.
#[derive(Clone, Identifiable)]
pub struct PaneTab {
    #[id]
    pub id: u64,
    pub title: Binding<Str>,
    pub tree: Binding<SplitNode>,
    /// Focused session id inside `tree` — the per-tab *record* of which
    /// pane is active (drives the unfocused-dim + title sync). The actual
    /// embedded key focus lives in `AppState::focus_owner` and syncs here
    /// through the `on_change` watcher in `tabs_view`.
    pub focused: Binding<u64>,
    /// Zoomed pane: `Some(id)` renders only that leaf (it fills the tab);
    /// `None` = normal split layout. tmux zoom / kitty overlay semantics.
    pub zoomed: Binding<Option<u64>>,
    /// Unseen-output marker: set when a parser wake lands while this tab
    /// is not selected; cleared when it becomes selected. kitty's
    /// `tab_activity_symbol`.
    pub activity: Binding<bool>,
    /// `set_tab_title` / `prompt_tab_title` override — while `Some`, the
    /// title sync writers leave `title` alone (Ghostty: a set tab title
    /// persists across focus changes within the tab).
    pub title_override: Binding<Option<Str>>,
    /// `bell-features` `attention` indicator — mirrors the owning
    /// session's `notify_badge` so the chip can react to it.
    pub badge: Binding<bool>,
}

/// Smallest pane extent the divider drag honors, in points.
pub(super) const MIN_PANE_PX: f32 = 48.0;
/// Main-axis points one divider claims from its split (1pt line + 2×3pt
/// grab padding).
pub(super) const DIVIDER_PX: f32 = 7.0;

/// The main-axis extent `node` actually rendered last frame, in points —
/// measured leaf rects rolled up the split tree. `along` is the axis of
/// the split that contains `node` (its parent's direction).
pub(super) fn subtree_px(node: &SplitNode, state: &AppState, along: SplitDir) -> f32 {
    match node {
        SplitNode::Leaf(id) => {
            let px = state
                .session(*id)
                .map(|s| s.pane_px.snapshot())
                .unwrap_or_default();
            match along {
                SplitDir::Row => px.0,
                SplitDir::Column => px.1,
            }
        }
        SplitNode::Split {
            dir,
            children,
            sizes: _,
        } if dir == &along => {
            children
                .iter()
                .map(|c| subtree_px(c, state, along))
                .sum::<f32>()
                + DIVIDER_PX * (children.len().saturating_sub(1) as f32)
        }
        SplitNode::Split { children, .. } => children
            .first()
            .map(|c| subtree_px(c, state, along))
            .unwrap_or_default(),
    }
}

/// Copy a `SplitNode` into a `ClosedNode`, swapping session ids for
/// pane indexes (the `order` map is leaf order in `close_tab`).
pub(super) fn closed_node(node: &SplitNode, order: &HashMap<u64, usize>) -> ClosedNode {
    match node {
        SplitNode::Leaf(id) => ClosedNode::Leaf(*order.get(id).unwrap_or(&0)),
        SplitNode::Split {
            dir,
            children,
            sizes,
        } => ClosedNode::Split {
            dir: *dir,
            sizes: sizes.snapshot(),
            children: children.iter().map(|c| closed_node(c, order)).collect(),
        },
    }
}

/// Rebuild a `SplitNode` from a closed shape, panes becoming the new
/// session ids in the same leaf order.
pub(super) fn restore_node(node: &ClosedNode, sessions: &[Rc<Session>]) -> SplitNode {
    match node {
        ClosedNode::Leaf(i) => SplitNode::Leaf(sessions[*i].id),
        ClosedNode::Split {
            dir,
            sizes,
            children,
        } => SplitNode::Split {
            dir: *dir,
            sizes: binding(sizes.clone()),
            children: children.iter().map(|c| restore_node(c, sessions)).collect(),
        },
    }
}
