use {
    crate::{
        animator::AnimatorImpl,
        event::{DigitId, ScrollDirection, ScrollEvent, ScrollPhase, TouchState, TAP_COUNT_DISTANCE},
        flat_list::WidgetItem,
        makepad_derive_widget::*,
        makepad_draw::*,
        next_frame_gate::NextFrameGate,
        scroll_bar::{ScrollAxis, ScrollBar, ScrollBarAction},
        scroll_motion::{
            estimate_release_velocity, press_settles_finger_scroll, push_sample,
            rested_before_release, rubber_band_bounce, soften_bounce_velocity, stretch_displayed,
            stretch_raw, CaughtFling, Fling, FrameClock, MomentumStream, ScrollSample,
            CATCH_PRESS_WINDOW, FLING_DECEL_RATE_PER_MS, FLING_MIN_TOTAL_DELTA,
            PER_FRAME_TO_PER_SECOND, RUBBER_BAND_TOUCH_RANGE,
        },
        widget::*,
        widget_async::CxSplashVmExt,
        widget_tree::CxWidgetExt,
    },
    std::ops::Range,
};

script_mod! {
    use mod.prelude.widgets_internal.*
    use mod.widgets.*

    mod.widgets.PortalListBase = #(PortalList::register_widget(vm))

    mod.widgets.PortalList = set_type_default() do mod.widgets.PortalListBase {
        width: Fill
        height: Fill
        capture_overload: true
        scroll_bar: mod.widgets.ScrollBar {}
        flow: Down
    }
}

/// The maximum number of items that will be shown as part of a smooth scroll animation.
const SMOOTH_SCROLL_MAXIMUM_WINDOW: usize = 20;

/// How many frames a `smooth_scroll_to_end` animation takes, whatever the
/// distance, so a long list doesn't crawl at a fixed pixels-per-frame rate.
const SMOOTH_SCROLL_TO_END_FRAMES: f64 = 24.0;
/// How close (in pixels) a smooth scroll's target has to get to its goal for the scroll to finish.
///
/// This keeps float drift from making the scroll creep along forever.
const SMOOTH_SCROLL_TOLERANCE: f64 = 0.1;
/// How far past the end of the viewport an item can end and still count as fitting.
///
/// This absorbs float drift from adding up item sizes.
const VIEWPORT_END_TOLERANCE: f64 = 1.0;

/// Returns how far one frame of a smooth scroll moves the list (positive moves the content down).
///
/// The step is at most `speed`, and brings the target's `top` toward `goal` without passing it.
/// Both are measured from the viewport's top. Returns `None` once the target is at `goal`, or if
/// the list can't scroll any further that way.
fn smooth_scroll_step(
    top: f64,
    goal: f64,
    speed: f64,
    at_start: bool,
    at_end: bool,
) -> Option<f64> {
    let remaining = goal - top;
    let blocked = if remaining > 0.0 { at_start } else { at_end };
    (remaining.abs() > SMOOTH_SCROLL_TOLERANCE && !blocked)
        .then(|| remaining.max(-speed).min(speed))
}

enum ScrollState {
    Stopped,
    Drag {
        samples: Vec<ScrollSample>,
        /// Whether this drag has exceeded the minimum threshold to be treated
        /// as scroll rather than a tap. Until committed, no scroll deltas are applied.
        committed: bool,
        /// Whether the press has traveled the tap distance our way, so it's a scroll and not a tap.
        /// Unlike `committed`, a press away from interactive items doesn't start out with it.
        has_traveled: bool,
    },
    Flick {
        /// The momentum-fling animation state (native iOS-style exponential decay,
        /// frame-rate-independent). Shared with ScrollBar via [`crate::scroll_motion`]
        /// so every scrollable widget decelerates identically.
        fling: Fling,
        next_frame: NextFrame,
        /// True while the fling is pinned at a non-bouncing edge: it keeps
        /// decaying silently (no movement, no redraws, presses are ordinary
        /// clicks), and resumes if content grows past the edge — the same
        /// contract as `MomentumStream::Pinned`, so a touch flick also
        /// continues naturally through pagination.
        parked: bool,
    },
    Pulldown {
        next_frame: NextFrame,
        /// Overscroll offset when the bounce began.
        x0: f64,
        /// Overscroll speed (px/s, positive into the overscroll) when the bounce began,
        /// carried in from the fling. Softened against the overscroll headroom on the
        /// bounce's first frame (see `scroll_motion::soften_bounce_velocity`).
        v0: f64,
        /// Jitter-smoothed animation time, started on the first bounce frame.
        clock: FrameClock,
        /// Whether this bounce is at the start (top) edge or the end (bottom) edge.
        at_start: bool,
        /// Whether a finger on the screen caused this bounce (touch/mouse drag or
        /// the flick it released), which springs back with the stronger iOS curve,
        /// rather than trackpad momentum (see `scroll_motion`).
        touch: bool,
    },
    ScrollingTo {
        target_id: usize,
        delta: f64,
        next_frame: NextFrame,
        /// Pixel offset from the top of the viewport where the target item's
        /// top edge should end up once scrolling completes.
        top_offset: f64,
        /// Whether this scroll goes to the end of the list instead of to the top of `target_id`.
        ///
        /// See `smooth_scroll_to_end()`. If the end moves during the scroll (e.g., new items get
        /// added), the scroll keeps going to the new end.
        to_end: bool,
    },
    Tailing {
        next_frame: NextFrame,
        /// Current scroll velocity for smooth animation
        velocity: f64,
    },
}

/// Auto-scroll state while selecting text beyond viewport bounds
struct SelectScrollState {
    next_frame: NextFrame,
    last_abs: DVec2,
}

#[derive(Clone)]
enum ListDrawState {
    Begin,
    Down {
        index: usize,
        pos: f64,
        viewport: Rect,
    },
    Up {
        index: usize,
        pos: f64,
        /// Where we draw the item, see [`PortalList::expected_start()`].
        start: f64,
        /// Where the last drawn item in the range ends, if drawing down ran out of items.
        ///
        /// That usually means the list ends above the bottom of the viewport. `end()` then moves
        /// everything down so that item ends at the bottom of the viewport.
        list_bottom: Option<f64>,
        viewport: Rect,
    },
    DownAgain {
        index: usize,
        pos: f64,
        viewport: Rect,
    },
    End {
        viewport: Rect,
    },
}

#[derive(Clone, Debug, Default)]
pub enum PortalListAction {
    /// The viewport position changed since the last completed draw. Emitted at
    /// most once per frame, from the draw, so every kind of scrolling (events,
    /// animations, draw-side renormalization) reports identically.
    Scroll,
    /// The start of the list is now on screen (within `reached_start_margin`
    /// items). Sent once; not repeated while the start stays on screen. Sent
    /// again after the start goes off screen and comes back, or after
    /// [`PortalListRef::forget_reached_edges`]. Infinite lists load more
    /// history when they get this.
    ReachedStart,
    /// The end of the list is now on screen (within `reached_end_margin`
    /// items); same behavior as [`Self::ReachedStart`].
    ReachedEnd,
    SmoothScrollReached,
    #[default]
    None,
}

impl ListDrawState {
    fn is_down_again(&self) -> bool {
        matches!(self, Self::DownAgain { .. })
    }
}

struct AlignItem {
    align_range: TurtleAlignRange,
    size: Vec2d,
    /// Where the item is along the list, from the start of the viewport: where it got drawn,
    /// then where `end()` moved it to.
    shift: f64,
    index: usize,
}

/// An item that `keep_nearby_items` kept alive, but that wasn't drawn last time.
struct ParkedItem {
    item_id: usize,
    /// Whether it still needs an `Event::ClearHover`, since it left the viewport without its hover-outs.
    needs_clear_hover: bool,
    frame_gate: NextFrameGate,
}

/// Where an item was in a list's last draw (see [`PortalList::drawn_slot()`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DrawnSlot {
    /// Where the item's slot started along the list, from the start of the viewport.
    ///
    /// That's the outer edge of the item's margin, like [`PortalList::set_first_id_and_scroll()`] takes.
    pub start: f64,
    /// How much room the item took up along the list, margins included.
    pub size: f64,
}

/// Cache for computing average item height
#[derive(Default)]
struct HeightCache {
    /// Running sum of measured heights
    measured_sum: f64,
    /// Count of measured items
    measured_count: usize,
}

impl HeightCache {
    fn record_height(&mut self, height: f64) {
        self.measured_sum += height;
        self.measured_count += 1;
    }

    fn average(&self) -> f64 {
        if self.measured_count > 0 {
            self.measured_sum / self.measured_count as f64
        } else {
            30.0 // reasonable default
        }
    }

    fn _reset(&mut self) {
        self.measured_sum = 0.0;
        self.measured_count = 0;
    }
}

/// Fenwick tree (Binary Indexed Tree) for O(log n) prefix sum queries on item heights.
/// Enables fast mapping between virtual scroll position and item index.
struct HeightTree {
    /// 1-indexed tree array storing partial sums
    tree: Vec<f64>,
    /// Number of items
    size: usize,
    /// Default height for unmeasured items
    default_height: f64,
    /// Tracks which items have been measured
    measured: Vec<bool>,
}

impl HeightTree {
    /// Create a new tree for `size` items, all initialized to `default_height`
    fn new(size: usize, default_height: f64) -> Self {
        if size == 0 {
            return HeightTree {
                tree: Vec::new(),
                size: 0,
                default_height,
                measured: Vec::new(),
            };
        }

        // Build the tree with all items having default_height
        let mut tree = vec![0.0; size + 1]; // 1-indexed

        // Initialize: each position contributes default_height
        for i in 1..=size {
            tree[i] += default_height;
            let parent = i + (i & i.wrapping_neg());
            if parent <= size {
                tree[parent] += tree[i];
            }
        }

        HeightTree {
            tree,
            size,
            default_height,
            measured: vec![false; size],
        }
    }

    /// Lets `edit` change each item's height and whether it was measured, then sums the tree back up.
    ///
    /// This works on the tree in place in O(n), which beats updating lots of items one at a time.
    fn edit_heights(&mut self, edit: impl FnOnce(&mut [f64], &mut [bool])) {
        // Undo `sum_up()`: take each node out of the next node up, going down.
        for i in (1..=self.size).rev() {
            let parent = i + (i & i.wrapping_neg());
            if parent <= self.size {
                self.tree[parent] -= self.tree[i];
            }
        }
        edit(self.tree.get_mut(1..).unwrap_or_default(), &mut self.measured);
        self.sum_up();
    }

    /// Starts the tree over with `size` unmeasured items at the default height, which `edit` can then change.
    ///
    /// Unlike [`Self::new()`], this reuses the tree's memory.
    fn reset(&mut self, size: usize, edit: impl FnOnce(&mut [f64], &mut [bool])) {
        self.tree.clear();
        self.tree.resize(size + 1, self.default_height);
        self.tree[0] = 0.0;
        self.measured.clear();
        self.measured.resize(size, false);
        self.size = size;
        edit(&mut self.tree[1..], &mut self.measured);
        self.sum_up();
    }

    /// Turns `tree[1..]` from each item's own height into the sums the tree keeps.
    fn sum_up(&mut self) {
        // Each node holds the sum of the items it covers, so add each one into the next node up.
        for i in 1..=self.size {
            let parent = i + (i & i.wrapping_neg());
            if parent <= self.size {
                self.tree[parent] += self.tree[i];
            }
        }
    }

    /// Forgets the height measured at index `i`, so it's estimated with the default height again.
    fn forget(&mut self, i: usize) {
        if i >= self.size || !self.measured[i] {
            return;
        }
        self.update(i, self.default_height);
        self.measured[i] = false;
    }

    /// Get the prefix sum of heights from index 0 to i (inclusive)
    fn prefix_sum(&self, i: usize) -> f64 {
        if self.size == 0 {
            return 0.0;
        }
        let i = i.min(self.size - 1);
        let mut sum = 0.0;
        let mut j = i + 1; // convert to 1-indexed
        while j > 0 {
            sum += self.tree[j];
            j -= j & j.wrapping_neg(); // clear lowest set bit
        }
        sum
    }

    /// Get the height at a specific index
    fn point_query(&self, i: usize) -> f64 {
        if i >= self.size {
            return self.default_height;
        }
        if i == 0 {
            self.prefix_sum(0)
        } else {
            self.prefix_sum(i) - self.prefix_sum(i - 1)
        }
    }

    /// Update the height at index i to new_height.
    /// Returns true when this is the item's first measurement or its stored
    /// height actually changed, so callers can react only to real changes.
    fn update(&mut self, i: usize, new_height: f64) -> bool {
        if i >= self.size {
            return false;
        }

        let first_measurement = !self.measured[i];
        let old_height = self.point_query(i);
        let delta = new_height - old_height;

        self.measured[i] = true;

        if delta.abs() < 0.001 {
            // No significant change
            return first_measurement;
        }

        let mut j = i + 1; // convert to 1-indexed
        while j <= self.size {
            self.tree[j] += delta;
            j += j & j.wrapping_neg(); // add lowest set bit
        }
        true
    }

    /// Get the total sum of all heights
    fn total(&self) -> f64 {
        if self.size == 0 {
            return 0.0;
        }
        self.prefix_sum(self.size - 1)
    }

    /// Binary search to find the item index where cumulative height reaches target.
    /// Returns (item_index, offset_within_item)
    fn find_position(&self, target: f64) -> (usize, f64) {
        if self.size == 0 || target <= 0.0 {
            return (0, 0.0);
        }

        let total = self.total();
        if target >= total {
            // Beyond the end
            return (
                self.size.saturating_sub(1),
                self.point_query(self.size.saturating_sub(1)),
            );
        }

        // Binary search using the Fenwick tree structure
        let mut pos = 0usize;
        let mut sum = 0.0;
        let mut bit = (self.size + 1).next_power_of_two() >> 1;

        while bit > 0 {
            let next_pos = pos + bit;
            if next_pos <= self.size && sum + self.tree[next_pos] < target {
                pos = next_pos;
                sum += self.tree[pos];
            }
            bit >>= 1;
        }

        // pos is now the index (1-indexed) where prefix_sum < target
        // The target falls within item at index pos (0-indexed)
        let item_idx = pos; // convert back to 0-indexed
        let offset = target - sum;

        (item_idx.min(self.size.saturating_sub(1)), offset.max(0.0))
    }

    /// Resize the tree when range changes - extends efficiently, only recreates if shrinking
    fn resize(&mut self, new_size: usize) {
        if new_size == self.size {
            return;
        }

        if new_size > self.size {
            // Extend the tree - add new items with default_height
            let old_size = self.size;
            self.size = new_size;
            self.tree.resize(new_size + 1, 0.0);
            self.measured.resize(new_size, false);

            // New parent nodes start at zero, so first add in the old heights they cover.
            let mut i = old_size;
            while i > 0 {
                let sum = self.tree[i];
                let mut j = i + (i & i.wrapping_neg());
                while j <= new_size {
                    self.tree[j] += sum;
                    j += j & j.wrapping_neg();
                }
                i -= i & i.wrapping_neg();
            }

            // Add each new item to the tree
            for i in old_size..new_size {
                let mut j = i + 1; // 1-indexed
                while j <= new_size {
                    self.tree[j] += self.default_height;
                    j += j & j.wrapping_neg();
                }
            }
        } else {
            // Shrinking - rebuild (rare case, e.g., clearing chat)
            *self = HeightTree::new(new_size, self.default_height);
        }
    }

    /// Update the default height for unmeasured items
    fn update_default_height(&mut self, new_default: f64) {
        // Re-applying the default walks every unmeasured item, which is costly
        // on large lists, so only do it once the average has drifted noticeably.
        // Unmeasured heights are estimates anyway, so sub-pixel drift is fine.
        if (new_default - self.default_height).abs() < 0.5 {
            return;
        }

        let delta = new_default - self.default_height;
        self.default_height = new_default;

        // Update all unmeasured items
        for i in 0..self.size {
            if !self.measured[i] {
                let mut j = i + 1;
                while j <= self.size {
                    self.tree[j] += delta;
                    j += j & j.wrapping_neg();
                }
            }
        }
    }
}

/// The ranges of item ids to skip, in order and not overlapping.
///
/// See [`PortalList::set_skipped_ranges()`].
#[derive(Default)]
struct SkippedRanges(Vec<Range<usize>>);

impl SkippedRanges {
    /// Returns the skipped range that item `id` is in, if any.
    fn range_containing(&self, id: usize) -> Option<&Range<usize>> {
        let i = self.0.partition_point(|range| range.end <= id);
        self.0.get(i).filter(|range| range.start <= id)
    }

    /// Returns the first item after `id` that isn't skipped.
    fn next_unskipped_after(&self, id: usize) -> usize {
        let mut next = id + 1;
        // Ranges can touch, so keep jumping until `next` isn't in any of them.
        while let Some(range) = self.range_containing(next) {
            next = range.end;
        }
        next
    }

    /// Returns the last item before `id` that isn't skipped, or item 0 if there isn't one.
    fn prev_unskipped_before(&self, id: usize) -> usize {
        let mut prev = id.saturating_sub(1);
        while let Some(range) = self.range_containing(prev) {
            let Some(before) = range.start.checked_sub(1) else { return 0 };
            prev = before;
        }
        prev
    }

    /// Switches to the given ranges and updates `tree` (whose first item is `range_start`) to match.
    ///
    /// Newly skipped items take up no space, and items that aren't skipped anymore get an estimated
    /// height again until they're drawn, since their old measured height wasn't kept.
    fn set(&mut self, ranges: &[Range<usize>], range_start: usize, tree: Option<&mut HeightTree>) {
        debug_assert!(
            ranges.windows(2).all(|pair| pair[0].end <= pair[1].start),
            "skipped ranges must be in order, with no overlaps: {ranges:?}"
        );
        if let Some(tree) = tree {
            let unskipped = ranges_minus(&self.0, ranges);
            let newly_skipped = ranges_minus(ranges, &self.0);
            let num_changed: usize = unskipped.iter().chain(&newly_skipped)
                .map(|range| tree_indices(range.clone(), range_start, tree.size).len())
                .sum();
            // Each item costs O(log n) to update, so once about an eighth of them change at once (like every
            // range moving after items get added before them), it's quicker to rebuild the tree in O(n).
            if num_changed > tree.size / 8 {
                let (size, default_height) = (tree.size, tree.default_height);
                tree.edit_heights(|heights, measured| {
                    for range in unskipped {
                        for index in tree_indices(range, range_start, size) {
                            heights[index] = default_height;
                            measured[index] = false;
                        }
                    }
                    for range in newly_skipped {
                        for index in tree_indices(range, range_start, size) {
                            heights[index] = 0.0;
                            measured[index] = true;
                        }
                    }
                });
            } else {
                for range in unskipped {
                    for index in tree_indices(range, range_start, tree.size) {
                        tree.forget(index);
                    }
                }
                for range in newly_skipped {
                    for index in tree_indices(range, range_start, tree.size) {
                        tree.update(index, 0.0);
                    }
                }
            }
        }
        self.0.clear();
        self.0.extend_from_slice(ranges);
    }

    /// Resizes `tree` (whose first item is `range_start`) to `size` items, keeping skipped items at zero.
    ///
    /// Any entries the resize adds or rebuilds start at the default height, so this sets the
    /// skipped ones among them back to zero.
    fn resize_tree(&self, tree: &mut HeightTree, range_start: usize, size: usize) {
        // Growing keeps what's there, but shrinking starts the tree over, like a new one.
        // Those get built at once, with the skipped items already at zero.
        if tree.size == 0 || size < tree.size {
            tree.reset(size, |heights, measured| {
                for range in &self.0 {
                    for index in tree_indices(range.clone(), range_start, size) {
                        heights[index] = 0.0;
                        measured[index] = true;
                    }
                }
            });
            return;
        }
        let old_size = tree.size;
        tree.resize(size);
        for range in &self.0 {
            let indices = tree_indices(range.clone(), range_start, size);
            for index in indices.start.max(old_size)..indices.end {
                tree.update(index, 0.0);
            }
        }
    }
}

/// Returns the indices of `ids` in a height tree of `size` items whose first item is `range_start`.
fn tree_indices(ids: Range<usize>, range_start: usize, size: usize) -> Range<usize> {
    ids.start.saturating_sub(range_start)..ids.end.saturating_sub(range_start).min(size)
}

/// Returns the parts of `ranges` that aren't in `minus`.
///
/// Both must be in order, with no overlaps.
fn ranges_minus(ranges: &[Range<usize>], minus: &[Range<usize>]) -> Vec<Range<usize>> {
    let mut remaining = Vec::new();
    let mut passed = 0;
    for range in ranges {
        // A `minus` range that ends before this range can't overlap any later range either,
        // so skip past it for good.
        while minus.get(passed).is_some_and(|cut| cut.end <= range.start) {
            passed += 1;
        }
        let mut start = range.start;
        for cut in minus[passed..].iter().take_while(|cut| cut.start < range.end) {
            if start < cut.start {
                remaining.push(start..cut.start);
            }
            start = start.max(cut.end);
        }
        if start < range.end {
            remaining.push(start..range.end);
        }
    }
    remaining
}

#[derive(Script, WidgetRegister, WidgetRef, WidgetSet)]
pub struct PortalList {
    #[uid]
    uid: WidgetUid,
    #[source]
    source: ScriptObjectRef,

    #[rust]
    area: Area,
    #[walk]
    walk: Walk,
    #[layout]
    layout: Layout,

    #[rust]
    range_start: usize,
    #[rust(usize::MAX)]
    range_end: usize,
    #[rust(0usize)]
    view_window: usize,
    #[rust(0usize)]
    visible_items: usize,

    /// The minimum release speed for a fling, in per-frame pixels at a nominal 60fps
    /// (×60 → px/s). Below this a finger lift is a stop, not a flick; an active fling
    /// also stops once it decays below this speed.
    #[live(0.2)]
    flick_scroll_minimum: f64,
    /// The maximum fling speed, in per-frame pixels at a nominal 60fps (×60 → px/s).
    /// 240 → 14,400 px/s. This is the ceiling on how fast a hard flick can throw the
    /// list; raise it for even faster flicks, lower it to tame them.
    #[live(240.0)]
    flick_scroll_maximum: f64,
    /// Deprecated: unused. The fling speed now comes directly from the tracked release
    /// velocity (see [`crate::scroll_motion`]); kept only so existing DSL doesn't break.
    #[live(0.005)]
    flick_scroll_scaling: f64,
    /// Deprecated: unused. The deceleration rate is now `fling_decel`; kept so existing DSL
    /// doesn't break.
    #[live(0.97)]
    flick_scroll_decay: f64,
    /// Per-ms velocity decay of a touch-drag flick; lower stops sooner (see `scroll_motion`).
    #[live(FLING_DECEL_RATE_PER_MS)]
    fling_decel: f64,
    /// Where the OS trackpad momentum stream stands for this list (see `scroll_motion`).
    /// While it is `Live`, deltas move the list even though `scroll_state` stays `Stopped`.
    #[rust] momentum: MomentumStream,
    /// Current rubber-band overshoot past the end (bottom) edge, in pixels. Driven by
    /// the bounce animation and applied by the draw as an extra upward shift.
    #[rust] bounce_overshoot: f64,
    /// True while a finger-driven gesture is actively stretching the rubber band at
    /// either edge, so the draw displays the stretch instead of pinning it flush.
    #[rust] stretching: bool,
    /// When a trackpad touch stopped live scroll motion. The press belonging to that
    /// same tap (arriving separately, at finger lift) is consumed as the stop rather
    /// than delivered as a click.
    #[rust] touch_caught_motion_at: Option<f64>,
    /// Wall-clock time of the last finger-driven scroll delta (trackpad Began/Changed),
    /// so presses during active scrolling count as stops rather than clicks. `None` until
    /// a finger has actually scrolled this list — see [`press_settles_finger_scroll`].
    #[rust] last_finger_scroll_time: Option<f64>,
    /// The fling that the current press caught, until its finger rests or lifts.
    #[rust] caught_fling: Option<CaughtFling>,
    /// Viewport position (`first_id`, `first_scroll`, `bounce_overshoot`) of the most
    /// recent `Scroll` action, compared at the end of each draw. Scrolling of every kind
    /// funnels through a draw, so this coalesces notification to at most one action per
    /// frame in which the viewport actually moved, wherever the motion came from
    /// (events, animations, or draw-side renormalization).
    #[rust] last_notified_pos: (usize, f64, f64),
    /// Whether we already told the app the start of the list is on screen
    /// (so `ReachedStart` is sent once, not on every draw).
    #[rust] told_reached_start: bool,
    /// Whether we already told the app the end of the list is on screen.
    #[rust] told_reached_end: bool,
    /// Whether the last mouse move was inside the list, so the move that leaves
    /// is still forwarded to items (their hover-out) before fan-out stops.
    #[rust] pointer_was_inside: bool,
    /// Whether content rubber-bands past the start (top) edge. The stretch and the
    /// bounce follow the incoming gesture's momentum (see `scroll_motion`); there is
    /// no fixed cap.
    #[live(true)]
    pub bounce_at_start: bool,
    /// Whether content rubber-bands past the end (bottom) edge.
    #[live(true)]
    pub bounce_at_end: bool,
    /// Whether to emit [`PortalListAction::Scroll`] whenever the viewport moves, at
    /// most once per frame. Off by default, since each one is another event through
    /// the whole widget tree, so a list turns it on when something reads its scroll
    /// actions. The one-shot edge sentinels are controlled separately by
    /// [`Self::reached_start_margin`] and [`Self::reached_end_margin`].
    #[live(false)]
    emit_scroll_actions: bool,
    /// Whether (and how early) to emit [`PortalListAction::ReachedStart`]:
    /// `Some(0)` (the default) fires exactly when the first item is drawn; a
    /// small margin lets an infinite list prefetch (e.g. paginate history)
    /// shortly before the user actually hits the top; `nil`/`None` never emits.
    #[live(Some(0u32))]
    reached_start_margin: Option<u32>,
    /// Whether (and how early) to emit [`PortalListAction::ReachedEnd`]
    /// (see [`Self::reached_start_margin`]). `Some(0)` is the default.
    #[live(Some(0u32))]
    reached_end_margin: Option<u32>,
    /// Whether items that don't fill the viewport sit at its start. If not, they sit at its end,
    /// like a chat with only a few messages.
    #[live(true)]
    align_top_when_empty: bool,
    #[live(false)]
    grab_key_focus: bool,
    #[live(true)]
    drag_scrolling: bool,
    /// Whether a drag that scrolls us hides the soft keyboard when it ends (the focused text input loses its focus),
    /// like a tap elsewhere does. It's off by default, since most apps keep the keyboard up while you scroll.
    #[live]
    hide_keyboard_on_scroll: bool,
    /// Whether a horizontal list also scrolls sideways on vertical scrolls, like a mouse wheel's.
    #[live]
    use_vertical_finger_scroll: bool,

    /// Whether the current gesture should be suppressed from child widgets.
    /// Set when either:
    /// - A drag scroll commits (finger moves past threshold), or
    /// - A finger-down/click occurs while a scroll animation was in progress
    ///   (the tap-to-stop-scroll gesture).
    /// Cleared on the next finger-down that arrives when not scrolling.
    #[rust]
    suppress_child_events: bool,

    #[rust]
    first_id: usize,
    #[rust]
    first_scroll: f64,
    /// The value of `first_scroll` when the list rests at its start edge, as of the last draw.
    ///
    /// That's the space before the first item if the items don't fill the viewport and sit at its end
    /// (see `align_top_when_empty`), or zero otherwise. Beyond this, the list is pulled past its start.
    #[rust]
    resting_gap: f64,
    #[rust(Vec2Index::X)]
    vec_index: Vec2Index,

    #[live]
    scroll_bar: ScrollBar,
    #[live]
    capture_overload: bool,
    #[live(false)]
    keep_invisible: bool,
    /// Whether items that scroll out of view stay alive while they're within a viewport's length
    /// of it, so scrolling back to them doesn't rebuild them. `reuse_items` recycles them instead.
    #[live(false)]
    keep_nearby_items: bool,
    #[live(true)]
    skip_widget_tree_search: bool,

    #[rust]
    draw_state: DrawStateWrap<ListDrawState>,
    #[rust]
    draw_align_list: Vec<AlignItem>,
    /// The items to skip, see [`Self::set_skipped_ranges()`].
    #[rust]
    skipped: SkippedRanges,
    /// The largest item id in the range that was on screen in the last draw.
    ///
    /// Skipped items leave gaps in the drawn ids, so `first_id + visible_items` can't be used to find it.
    #[rust]
    last_visible_id: Option<usize>,
    /// Scratch list of the live item ids, for sending events to them in order.
    #[rust]
    event_item_ids: Vec<usize>,
    /// The items that `keep_nearby_items` kept alive but that weren't drawn last time, by item id.
    ///
    /// They get every event except pointer events, and their animations wait until they're drawn again.
    #[rust]
    parked_items: Vec<ParkedItem>,
    #[rust]
    detect_tail_in_draw: bool,

    #[live(false)]
    auto_tail: bool,

    #[live(false)]
    smooth_tail: bool,
    /// Speed factor for smooth tail animation (0.0-1.0, lower = slower). Default 0.25.
    #[live(0.25)]
    smooth_tail_speed: f64,
    /// Whether the end of the list stays put when the viewport gets shorter or longer, like a chat
    /// timeline whose latest messages stay right above its input as the soft keyboard shrinks it.
    #[live(false)]
    keep_end_on_resize: bool,
    #[rust]
    last_viewport_size: f64,

    #[rust(false)]
    tail_range: bool,
    #[rust(0.0)]
    tail_adjustment_needed: f64,
    #[rust(false)]
    at_end: bool,
    #[rust(true)]
    not_filling_viewport: bool,
    #[live(false)]
    reuse_items: bool,

    // Templates stored as rooted ScriptObjectRef - populated in on_after_apply
    #[rust]
    templates: FastHashMap<LiveId, ScriptObjectRef>,
    #[rust]
    items: ComponentMap<usize, WidgetItem>,
    #[rust]
    reusable_items: FastHashMap<LiveId, Vec<WidgetItem>>,

    #[rust(ScrollState::Stopped)]
    scroll_state: ScrollState,
    /// Whether the PortalList was actively scrolling during the most recent finger down hit.
    #[rust]
    was_scrolling: bool,
    /// The running total of all user-driven scrolling of this list.
    /// See [`PortalListRef::user_scroll_travel()`].
    #[rust]
    user_scroll_travel: f64,

    // Cross-boundary text selection support
    /// Enable text selection across items (for TextFlow content)
    #[live(false)]
    pub selectable: bool,
    /// Selection anchor point (item_id, char_index)
    #[rust]
    selection_anchor: Option<(usize, usize)>,
    /// Selection cursor point (item_id, char_index)
    #[rust]
    selection_cursor: Option<(usize, usize)>,
    /// Whether currently in a selection drag
    #[rust]
    is_selecting: bool,
    /// Auto-scroll state during selection
    #[rust]
    select_scroll_state: Option<SelectScrollState>,

    // Pixel-based scrollbar support
    /// Height tree for O(log n) scroll position lookups
    #[rust]
    height_tree: Option<HeightTree>,
    /// Cache for computing average item height
    #[rust]
    height_cache: HeightCache,
}

impl ScriptHook for PortalList {
    fn on_before_apply(
        &mut self,
        _vm: &mut ScriptVm,
        apply: &Apply,
        _scope: &mut Scope,
        _value: ScriptValue,
    ) {
        if apply.is_reload() {
            self.templates.clear();
        }
    }

    fn on_after_apply(
        &mut self,
        vm: &mut ScriptVm,
        apply: &Apply,
        scope: &mut Scope,
        value: ScriptValue,
    ) {
        // Collect templates from the object's vec - only vec key IDs (name) end up in the vec
        // Only collect during template applies (not eval) to avoid storing temporary objects
        if !apply.is_eval() {
            if let Some(obj) = value.as_object() {
                vm.vec_with(obj, |vm, vec| {
                    for kv in vec {
                        // Templates use vec key ids (name) - they end up in the vec
                        if let Some(id) = kv.key.as_id() {
                            if let Some(template_obj) = kv.value.as_object() {
                                // Root the template object so it survives GC
                                self.templates
                                    .insert(id, vm.bx.heap.new_object_ref(template_obj));
                            }
                        }
                    }
                });
            }
        }

        // Update existing items if templates changed
        if apply.is_reload() {
            for (_, item) in self.items.iter_mut() {
                if let Some(template_ref) = self.templates.get(&item.template) {
                    let template_value: ScriptValue = template_ref.as_object().into();
                    item.widget.script_apply(vm, apply, scope, template_value);
                }
            }
        }

        // Set vec_index based on flow
        if let Flow::Down = self.layout.flow {
            self.vec_index = Vec2Index::Y;
        } else {
            self.vec_index = Vec2Index::X;
        }
        // Dragging our scroll bar scrolls us too.
        self.scroll_bar.hide_keyboard_on_scroll = self.hide_keyboard_on_scroll;

        // Only a new list starts out following its end; a reload keeps the user's scroll intent.
        if self.auto_tail && apply.is_new() {
            self.tail_range = true;
        }
    }
}

impl PortalList {
    fn begin(&mut self, cx: &mut Cx2d, walk: Walk) {
        // The outer turtle wraps the inner item turtle (Fill cross-axis, Fit
        // main-axis). If we let `self.layout.align` apply here, a non-zero
        // main-axis align would shift the inner turtle as a whole when items
        // don't fill the viewport — showing up as leading empty space at the
        // start of the list. Drop align on the outer turtle: the user's
        // `align` config is reserved for the inner item turtle (cross-axis
        // only — see `next_visible_item`).
        let outer_layout = Layout {
            align: Align::default(),
            ..self.layout
        };
        cx.begin_turtle(walk, outer_layout);
        self.draw_align_list.clear();
    }

    fn end(&mut self, cx: &mut Cx2d) {
        // Note: we intentionally do NOT reset `at_end` here. It is explicitly
        // set to true or false in every code path below. If the draw cycle
        // doesn't reach the calculation (e.g., draw_state isn't End, or list
        // is empty), we preserve the previous value rather than introducing
        // a spurious `false` that would cause downstream consumers to flicker.
        self.not_filling_viewport = false;
        self.resting_gap = 0.0;

        let vi = self.vec_index;
        let mut visible_items = 0;
        let mut last_visible_id: Option<usize> = None;
        let mut nearby_ids = 0..0;
        let mut tail_jumped = false;

        if let Some(ListDrawState::End { viewport }) = self.draw_state.get() {
            let list = &mut self.draw_align_list;
            if !list.is_empty() {
                list.sort_by(|a, b| a.index.cmp(&b.index));
                let first_index = list.iter().position(|v| v.index == self.first_id).unwrap();

                let mut first_pos = self.first_scroll;
                for i in (0..first_index).rev() {
                    let item = &list[i];
                    first_pos -= item.size.index(vi);
                }

                let mut last_pos = self.first_scroll;
                let mut last_item_pos = None;
                let mut last_drawn_index = None;
                for i in first_index..list.len() {
                    let item = &list[i];
                    last_pos += item.size.index(vi);
                    if item.index < self.range_end {
                        last_item_pos = Some(last_pos);
                        last_drawn_index = Some(item.index);
                    } else {
                        break;
                    }
                }
                // Whether the very last item in the range was actually drawn.
                // The draw loop can stop early when it encounters a zero-size
                // item (e.g., an empty placeholder widget), which would leave
                // `last_item_pos` far short of the viewport bottom. Without
                // this guard, `at_end` could become a false positive whenever
                // a zero-size item appears in the middle of the visible range.
                let drew_last_item = last_drawn_index == Some(self.range_end.saturating_sub(1));

                if list[0].index == self.range_start {
                    let mut total = 0.0;
                    for item in list.iter() {
                        if item.index >= self.range_end {
                            break;
                        }
                        total += item.size.index(vi);
                    }
                    self.not_filling_viewport = total < viewport.size.index(vi);
                    if !self.align_top_when_empty {
                        // The last items aren't drawn while the list is pulled so far past its start
                        // that they're out of view, so go by their last known sizes.
                        let undrawn = match (&self.height_tree, last_drawn_index) {
                            (Some(tree), Some(last)) => tree.total() - tree.prefix_sum(last - self.range_start),
                            _ => 0.0,
                        };
                        self.resting_gap = (viewport.size.index(vi) - total - undrawn).max(0.0);
                    }
                }

                if list.first().unwrap().index == self.range_start && first_pos > self.resting_gap {
                    // We're pulled past the start of the list, so there's a gap above the first item
                    // (besides the one that bottom-aligned content rests with).
                    // We're also at the end if all content fits in the viewport.
                    self.at_end = self.not_filling_viewport && drew_last_item;

                    let min = match &self.scroll_state {
                        // The bounce spring and a live drag own the gap; its size comes
                        // from the rubber-band math, not a fixed cap. Only when this
                        // edge bounces, though: every legitimate start gap is created
                        // under bounce_at_start, so on a non-bouncing start edge any
                        // gap is renormalization backlog and pins immediately.
                        ScrollState::Pulldown { at_start: true, .. } | ScrollState::Drag { .. }
                            if self.bounce_at_start =>
                        {
                            f64::INFINITY
                        }
                        // A finger-driven stretch (trackpad fingers still down) also
                        // displays its gap; anything else pins to the edge, because a
                        // renormalization backlog from a fast coast is a layout artifact,
                        // not physical travel, and must not show as a giant bounce.
                        _ if self.stretching && self.bounce_at_start => f64::INFINITY,
                        _ => self.resting_gap,
                    };

                    let mut pos = first_pos.min(min);
                    for item in list.iter_mut() {
                        let shift = Vec2d::from_index_pair(vi, pos, 0.0);
                        cx.shift_align_range(
                            &item.align_range,
                            shift - Vec2d::from_index_pair(vi, item.shift, 0.0),
                        );
                        item.shift = pos;
                        pos += item.size.index(vi);
                        visible_items += 1;
                        if item.index < self.range_end {
                            last_visible_id = last_visible_id.max(Some(item.index));
                        }
                    }
                    self.first_scroll = first_pos.min(min);
                    self.first_id = self.range_start;
                } else {
                    let shift = if let Some(last_item_pos) = last_item_pos {
                        if self.align_top_when_empty && self.not_filling_viewport {
                            // All items fit in the viewport without filling it.
                            self.at_end = drew_last_item;
                            -first_pos
                        } else {
                            let ret = viewport.size.index(vi) - last_item_pos;
                            // Use a small tolerance for floating-point accumulation
                            // errors across item sizes, and require that the last
                            // item in the range was actually drawn.
                            self.at_end = ret >= -VIEWPORT_END_TOLERANCE && drew_last_item;
                            if self.bounce_overshoot > 0.0
                                && self.at_end
                                && matches!(
                                    self.scroll_state,
                                    ScrollState::Pulldown { at_start: false, .. }
                                        | ScrollState::Stopped
                                        | ScrollState::Drag { .. }
                                )
                            {
                                // The bottom rubber band shifts the content up past
                                // flush, opening a gap below the last item.
                                ret.max(0.0) - self.bounce_overshoot
                            } else {
                                ret.max(0.0)
                            }
                        }
                    } else {
                        self.at_end = false;
                        0.0
                    };

                    let mut first_id_changed = false;
                    let start_pos = self.first_scroll + shift;
                    let mut pos = start_pos;
                    for i in (0..first_index).rev() {
                        let item = &mut list[i];
                        let visible = pos > 0.0;
                        pos -= item.size.index(vi);
                        let shift = Vec2d::from_index_pair(vi, pos, 0.0);
                        cx.shift_align_range(
                            &item.align_range,
                            shift - Vec2d::from_index_pair(vi, item.shift, 0.0),
                        );
                        item.shift = pos;
                        if visible {
                            self.first_scroll = pos;
                            self.first_id = item.index;
                            first_id_changed = true;
                            if item.index < self.range_end {
                                visible_items += 1;
                                last_visible_id = last_visible_id.max(Some(item.index));
                            }
                        }
                    }

                    let mut pos = start_pos;
                    for i in first_index..list.len() {
                        let item = &mut list[i];
                        let shift = Vec2d::from_index_pair(vi, pos, 0.0);
                        cx.shift_align_range(
                            &item.align_range,
                            shift - Vec2d::from_index_pair(vi, item.shift, 0.0),
                        );
                        item.shift = pos;
                        pos += item.size.index(vi);
                        let invisible = pos < 0.0;
                        if invisible {
                            self.first_scroll = pos - item.size.index(vi);
                            self.first_id = item.index;
                            first_id_changed = true;
                        } else if item.index < self.range_end {
                            visible_items += 1;
                            last_visible_id = last_visible_id.max(Some(item.index));
                        }
                    }

                    if !first_id_changed {
                        self.first_scroll = start_pos;
                    }
                    // Float drift must not make a list at rest look like it's pulled past its start.
                    if self.resting_gap > 0.0
                        && self.first_id == self.range_start
                        && (self.first_scroll - self.resting_gap).abs() < SMOOTH_SCROLL_TOLERANCE
                    {
                        self.first_scroll = self.resting_gap;
                    }
                }
                // Capture measured heights into height_tree and height_cache
                for item in list.iter() {
                    if item.index >= self.range_start && item.index < self.range_end {
                        let height = item.size.index(vi);
                        let idx = item.index - self.range_start;

                        if let Some(ref mut tree) = self.height_tree {
                            // Add the height to the running average only on first
                            // measurement or a real change; re-recording every visible
                            // item per frame would weight the average by on-screen time.
                            if tree.update(idx, height) {
                                self.height_cache.record_height(height);
                            }
                        } else {
                            self.height_cache.record_height(height);
                        }
                    }
                }

                // Update unmeasured items with new average if it changed significantly
                if let Some(ref mut tree) = self.height_tree {
                    let new_avg = self.height_cache.average();
                    tree.update_default_height(new_avg);
                }

                // With `keep_nearby_items`, we keep the items within a viewport's length above
                // or below the viewport, so a short scroll back and forth never rebuilds them.
                if let Some(tree) = self.height_tree.as_ref().filter(|tree| self.keep_nearby_items && tree.size > 0) {
                    let viewport_size = viewport.size.index(vi);
                    let first_idx = self.first_id.saturating_sub(self.range_start);
                    let height_before = if first_idx > 0 { tree.prefix_sum(first_idx - 1) } else { 0.0 };
                    let viewport_start = height_before - self.first_scroll;
                    let (first_nearby, _) = tree.find_position(viewport_start - viewport_size);
                    let (last_nearby, _) = tree.find_position(viewport_start + 2.0 * viewport_size);
                    nearby_ids = self.range_start + first_nearby..self.range_start + last_nearby + 1;
                }

                // An active scroll gesture/animation — a momentum fling, a pulldown bounce, or a
                // finger drag — owns `first_scroll` directly. The tail auto-scroll below re-asserts
                // position by subtracting `overflow` from `first_scroll` on every draw; during such
                // an animation that races and cancels its smooth sub-pixel motion. At the slow end of
                // a flick (or while dragging near the bottom), where the real per-frame motion is
                // sub-pixel, this snap-back dominates and the content shakes in place instead of
                // moving cleanly. So skip computing/applying the tail adjustment while a gesture owns
                // the scroll position (symmetrical with the scroll-bar guard above); auto-tail
                // re-evaluates cleanly once the gesture settles.
                let animation_owns_scroll = matches!(
                    self.scroll_state,
                    ScrollState::Flick { .. } | ScrollState::Pulldown { .. } | ScrollState::Drag { .. }
                );

                // When tail_range is true and we're not already at the end, we need to scroll
                // down to keep the bottom of the content visible
                if self.tail_range && !self.at_end {
                    // Calculate how much we need to scroll to get to the end
                    // The shift calculation above tells us: viewport_height - last_item_pos
                    // When this is negative, content extends beyond viewport
                    if let Some(last_pos) = last_item_pos {
                        let viewport_height = viewport.size.index(vi);
                        let overflow = last_pos - viewport_height;
                        // Don't store an adjustment while an animation owns the scroll position —
                        // applying it would fight the active fling/drag (see note above).
                        if overflow > 0.5 && !animation_owns_scroll {
                            // Content extends beyond viewport, store the adjustment needed
                            self.tail_adjustment_needed = overflow;
                        }
                    }
                }

                // Apply tail scroll adjustment - scroll down to keep bottom visible
                if self.tail_adjustment_needed > 0.5 {
                    if animation_owns_scroll {
                        // Discard any pending adjustment so it can't apply mid-fling (or on the
                        // first post-fling frame), which would fight the momentum animation.
                        self.tail_adjustment_needed = 0.0;
                    } else if self.smooth_tail {
                        // Start or continue smooth tailing animation via scroll state
                        if !matches!(self.scroll_state, ScrollState::Tailing { .. }) {
                            // Start new tailing animation with initial velocity
                            self.scroll_state = ScrollState::Tailing {
                                next_frame: cx.new_next_frame(),
                                velocity: 0.0,
                            };
                        }
                        // Note: if already Tailing, the event handler will schedule next frames
                        // and the velocity will naturally adapt to the accumulated tail_adjustment_needed
                    } else {
                        // Instant jump: adjust first_scroll to scroll down
                        self.first_scroll -= self.tail_adjustment_needed;
                        self.tail_adjustment_needed = 0.0;
                        tail_jumped = true;
                    }
                }
            }
        }

        let rect = cx.turtle().rect();
        if self.at_end || self.view_window == 0 || self.view_window > visible_items {
            self.view_window = visible_items.max(4) - 3;
        }
        if self.detect_tail_in_draw {
            self.detect_tail_in_draw = false;
            if self.auto_tail && self.at_end {
                self.tail_range = true;
            }
        }

        // Use pixel-based total from height_tree, fallback to old calculation
        let virtual_total = if let Some(ref tree) = self.height_tree {
            tree.total()
        } else {
            let total_views =
                (self.range_end - self.range_start) as f64 / self.view_window.max(1) as f64;
            rect.size.index(vi) * total_views
        };

        // Position first so the handle drawn THIS frame already reflects a
        // programmatic reposition (set_first_id_and_scroll) instead of
        // lagging one frame; re-asserted after the draw once view_total is
        // known so the clamp is exact.
        if !self.scroll_bar.animator_in_state(cx, ids!(hover.drag)) {
            self.update_scroll_bar(cx);
        }
        match self.vec_index {
            Vec2Index::Y => {
                self.scroll_bar.draw_scroll_bar(
                    cx,
                    ScrollAxis::Vertical,
                    rect,
                    dvec2(100.0, virtual_total),
                );
            }
            Vec2Index::X => {
                self.scroll_bar.draw_scroll_bar(
                    cx,
                    ScrollAxis::Horizontal,
                    rect,
                    dvec2(virtual_total, 100.0),
                );
            }
        }

        // Update scroll bar position AFTER draw_scroll_bar sets view_total
        // This ensures the position is clamped correctly
        if !self.scroll_bar.animator_in_state(cx, ids!(hover.drag)) {
            self.update_scroll_bar(cx);
        }

        // Keep items when selecting so we can copy text from scrolled-out items.
        // When a selection is active (but drag finished), keep selected items alive
        // so their selection state persists when scrolled back into view.
        if !self.keep_invisible && !self.is_selecting {
            let selection_range = self.get_selection_range();
            // Skipped items never stay around, even near the viewport.
            let skipped = &self.skipped;
            let is_nearby = |item_id: &usize| {
                nearby_ids.contains(item_id) && skipped.range_containing(*item_id).is_none()
            };
            if self.reuse_items {
                let reusable_items = &mut self.reusable_items;
                self.items.retain_visible_with(|v: WidgetItem| {
                    reusable_items.entry(v.template).or_default().push(v);
                });
            } else if let Some((start, end)) = selection_range {
                self.items.retain_visible_and(|item_id, _| {
                    (*item_id >= start.0 && *item_id <= end.0) || is_nearby(item_id)
                });
            } else {
                self.items.retain_visible_and(|item_id, _| is_nearby(item_id));
            }
            cx.widget_tree_mark_dirty(self.uid);
        }
        let mut was_parked = std::mem::take(&mut self.parked_items);
        if self.keep_nearby_items {
            let drawn = &self.draw_align_list;
            self.parked_items.extend(
                self.items.keys()
                    .filter(|item_id| !drawn.iter().any(|row| row.index == **item_id))
                    .map(|&item_id| ParkedItem {
                        item_id,
                        needs_clear_hover: true,
                        frame_gate: NextFrameGate::default(),
                    })
            );
            self.parked_items.sort_unstable_by_key(|parked| parked.item_id);
        }
        for old in &mut was_parked {
            match self.parked_items.binary_search_by_key(&old.item_id, |parked| parked.item_id) {
                // An item that stays parked keeps its gate and any ClearHover it still needs.
                Ok(index) => std::mem::swap(&mut self.parked_items[index], old),
                // A parked item that we just drew again gets a frame for any it skipped.
                Err(_) if self.items.contains_key(&old.item_id) => old.frame_gate.mark_drawn(cx),
                Err(_) => {}
            }
        }

        cx.end_turtle_with_area(&mut self.area);
        // A tail jump only shows in the next draw, and a plain redraw does nothing mid-draw.
        if tail_jumped {
            cx.redraw_area_in_draw(self.area);
        }
        self.visible_items = visible_items;
        self.last_visible_id = last_visible_id;
    
        // The coast is over the instant the list is drawn at the edge it was headed
        // toward; the rest of the OS stream (which can outlive the edge by a second
        // or more) must not keep moving it. A bouncing edge takes the remaining
        // momentum into the rubber-band spring. A non-bouncing edge pins, with the
        // stream left running silently: if content grows past the edge (e.g.
        // pagination prepending items), the same stream resumes moving the list, so
        // the original flick continues naturally through the load.
        if let MomentumStream::Live { last_delta_time, velocity, direction } = self.momentum {
            let reached_end = direction < 0.0 && self.at_end;
            let reached_start = direction > 0.0
                && self.first_id == self.range_start
                && self.first_scroll >= self.resting_gap;
            if reached_end || reached_start {
                let edge_bounces = if reached_start {
                    self.bounce_at_start
                } else {
                    self.bounce_at_end
                };
                if edge_bounces && velocity.abs() > 0.0 {
                    self.momentum = MomentumStream::Idle;
                    if reached_start {
                        self.first_scroll = self.resting_gap;
                    }
                    self.scroll_state = ScrollState::Pulldown {
                        next_frame: cx.new_next_frame(),
                        x0: 0.0,
                        v0: velocity.abs(),
                        clock: FrameClock::default(),
                        at_start: reached_start,
                        touch: false,
                    };
                } else {
                    self.momentum = MomentumStream::Pinned { last_delta_time };
                }
            }
        }

        // Tell the app when an end of the list comes on screen — once, not on
        // every draw. While it stays on screen we stay quiet; once it goes off
        // screen, coming back gets announced again.
        if let Some(margin) = self.reached_start_margin {
            let start_on_screen = self.first_id <= self.range_start + margin as usize;
            if start_on_screen && !self.told_reached_start {
                cx.widget_action(self.widget_uid(), PortalListAction::ReachedStart);
            }
            self.told_reached_start = start_on_screen;
        }
        if let Some(margin) = self.reached_end_margin {
            let end_on_screen = self.at_end
                || self.last_visible_id.map_or(self.first_id, |id| id + 1) + margin as usize >= self.range_end;
            if end_on_screen && !self.told_reached_end {
                cx.widget_action(self.widget_uid(), PortalListAction::ReachedEnd);
            }
            self.told_reached_end = end_on_screen;
        }

        // Scrolling of every kind funnels through a draw, so one comparison here
        // notifies every viewport move — event-driven, animated, or draw-side
        // renormalization — at most once per frame.
        if self.emit_scroll_actions {
            let pos = (self.first_id, self.first_scroll, self.bounce_overshoot);
            if pos != self.last_notified_pos {
                self.last_notified_pos = pos;
                cx.widget_action(self.widget_uid(), PortalListAction::Scroll);
            }
        }
}

    /// Returns the index of the next visible item that will be drawn by this PortalList.
    pub fn next_visible_item(&mut self, cx: &mut Cx2d) -> Option<usize> {
        let vi = self.vec_index;
        // Propagate only the cross-axis component of the PortalList's own
        // `align` to the inner item turtle, so items shorter than the bar's
        // cross-axis size get centered. Main-axis align is intentionally
        // dropped: items are stacked along the flow direction and may
        // overflow (PortalList scrolls), so main-axis centering would either
        // create leading empty space when items don't fill the viewport or
        // misalign with the scroll origin. The default Align{x:0,y:0}
        // preserves prior top-left item behavior.
        let layout = if vi == Vec2Index::Y {
            Layout::flow_down().with_align_x(self.layout.align.x)
        } else {
            Layout::flow_right().with_align_y(self.layout.align.y)
        };

        if let Some(draw_state) = self.draw_state.get() {
            match draw_state {
                ListDrawState::Begin => {
                    // If the range shrank past the item we last showed first, we'd only draw items outside of it,
                    // so we show the last items instead.
                    if self.first_id >= self.range_end && self.range_end > self.range_start {
                        self.first_id = self.range_end - 1;
                        self.first_scroll = 0.0;
                    }
                    let viewport = cx.turtle().inner_rect();
                    let viewport_size = viewport.size.index(vi);
                    // A list with no size isn't laid out yet, so it has no end to keep in place.
                    if viewport_size > 0.0 {
                        if self.keep_end_on_resize && self.last_viewport_size > 0.0 {
                            let mut delta = viewport_size - self.last_viewport_size;
                            // Growing taller can't pull down more content than there is above the viewport.
                            if delta > 0.0 {
                                let first_index = self.first_id.saturating_sub(self.range_start);
                                let height_before = match &self.height_tree {
                                    Some(tree) if first_index > 0 => tree.prefix_sum(first_index - 1),
                                    _ => 0.0,
                                };
                                delta = delta.min((height_before - self.first_scroll).max(0.0));
                            }
                            self.first_scroll += delta;
                        }
                        self.last_viewport_size = viewport_size;
                    }
                    self.draw_state.set(ListDrawState::Down {
                        index: self.first_id,
                        pos: self.first_scroll,
                        viewport,
                    });
                    match vi {
                        Vec2Index::Y => {
                            cx.begin_turtle(
                                Walk {
                                    abs_pos: Some(dvec2(
                                        viewport.pos.x,
                                        viewport.pos.y + self.first_scroll,
                                    )),
                                    margin: Default::default(),
                                    width: Size::fill(),
                                    height: Size::fit(),
                                    ..Default::default()
                                },
                                layout,
                            );
                        }
                        Vec2Index::X => {
                            cx.begin_turtle(
                                Walk {
                                    abs_pos: Some(dvec2(
                                        viewport.pos.x + self.first_scroll,
                                        viewport.pos.y,
                                    )),
                                    margin: Default::default(),
                                    width: Size::fit(),
                                    height: Size::fill(),
                                    ..Default::default()
                                },
                                layout,
                            );
                        }
                    }
                    return Some(self.first_id);
                }
                ListDrawState::Down {
                    index,
                    pos,
                    viewport,
                }
                | ListDrawState::DownAgain {
                    index,
                    pos,
                    viewport,
                } => {
                    let is_down_again = draw_state.is_down_again();
                    let did_draw = cx.turtle_has_align_items();
                    let align_range = cx.get_turtle_align_range();
                    let rect = cx.end_turtle();
                    self.draw_align_list.push(AlignItem {
                        align_range,
                        shift: pos,
                        size: rect.size,
                        index,
                    });

                    if !did_draw || pos + rect.size.index(vi) > viewport.size.index(vi) + VIEWPORT_END_TOLERANCE {
                        if self.first_id > self.range_start && !is_down_again {
                            let above = self.prev_drawn_before(self.first_id);
                            // Find the list's bottom like `end()` does, only counting items in the range.
                            let ran_out = !did_draw || index >= self.range_end;
                            let list_bottom = (ran_out && self.first_id < self.range_end).then(|| {
                                self.draw_align_list.iter()
                                    .filter(|item| item.index < self.range_end)
                                    .fold(self.first_scroll, |pos, item| pos + item.size.index(vi))
                            });
                            let start = self.expected_start(above, self.first_scroll, list_bottom, viewport.size.index(vi));
                            self.draw_state.set(ListDrawState::Up {
                                index: above,
                                pos: self.first_scroll,
                                start,
                                list_bottom,
                                viewport,
                            });
                            match vi {
                                Vec2Index::Y => {
                                    cx.begin_turtle(
                                        Walk {
                                            abs_pos: Some(dvec2(viewport.pos.x, viewport.pos.y + start)),
                                            margin: Default::default(),
                                            width: Size::fill(),
                                            height: Size::fit(),
                                            ..Default::default()
                                        },
                                        layout,
                                    );
                                }
                                Vec2Index::X => {
                                    cx.begin_turtle(
                                        Walk {
                                            abs_pos: Some(dvec2(viewport.pos.x + start, viewport.pos.y)),
                                            margin: Default::default(),
                                            width: Size::fit(),
                                            height: Size::fill(),
                                            ..Default::default()
                                        },
                                        layout,
                                    );
                                }
                            }
                            return Some(above);
                        } else {
                            self.draw_state.set(ListDrawState::End { viewport });
                            return None;
                        }
                    }
                    let next = self.next_drawn_after(index);
                    if is_down_again {
                        self.draw_state.set(ListDrawState::DownAgain {
                            index: next,
                            pos: pos + rect.size.index(vi),
                            viewport,
                        });
                    } else {
                        self.draw_state.set(ListDrawState::Down {
                            index: next,
                            pos: pos + rect.size.index(vi),
                            viewport,
                        });
                    }
                    match vi {
                        Vec2Index::Y => {
                            cx.begin_turtle(
                                Walk {
                                    abs_pos: Some(dvec2(
                                        viewport.pos.x,
                                        viewport.pos.y + pos + rect.size.index(vi),
                                    )),
                                    margin: Default::default(),
                                    width: Size::fill(),
                                    height: Size::fit(),
                                    ..Default::default()
                                },
                                layout,
                            );
                        }
                        Vec2Index::X => {
                            cx.begin_turtle(
                                Walk {
                                    abs_pos: Some(dvec2(
                                        viewport.pos.x + pos + rect.size.index(vi),
                                        viewport.pos.y,
                                    )),
                                    margin: Default::default(),
                                    width: Size::fit(),
                                    height: Size::fill(),
                                    ..Default::default()
                                },
                                layout,
                            );
                        }
                    }
                    return Some(next);
                }
                ListDrawState::Up {
                    index,
                    pos,
                    start,
                    list_bottom,
                    viewport,
                } => {
                    let did_draw = cx.turtle_has_align_items();
                    let align_range = cx.get_turtle_align_range();
                    let rect = cx.end_turtle();
                    self.draw_align_list.push(AlignItem {
                        align_range,
                        size: rect.size,
                        shift: start,
                        index,
                    });
                    if index == self.range_start {
                        if pos - rect.size.index(vi) > 0.0 {
                            if let Some(last_index) =
                                self.draw_align_list.iter().map(|v| v.index).max()
                            {
                                let next = self.next_drawn_after(last_index);
                                let total_height: f64 =
                                    self.draw_align_list.iter().map(|v| v.size.index(vi)).sum();
                                self.draw_state.set(ListDrawState::DownAgain {
                                    index: next,
                                    pos: total_height,
                                    viewport,
                                });
                                // Axis-aware like the Down path: a horizontal
                                // list's re-entry item must NOT be a Fill-wide
                                // row — it was measured at the whole viewport
                                // width, which poisoned the size tree (the
                                // scrollbar handle changed length while
                                // scrolling a horizontal list).
                                match vi {
                                    Vec2Index::Y => cx.begin_turtle(
                                        Walk {
                                            abs_pos: Some(dvec2(
                                                viewport.pos.x,
                                                viewport.pos.y + total_height,
                                            )),
                                            margin: Default::default(),
                                            width: Size::fill(),
                                            height: Size::fit(),
                                            ..Default::default()
                                        },
                                        layout,
                                    ),
                                    Vec2Index::X => cx.begin_turtle(
                                        Walk {
                                            abs_pos: Some(dvec2(
                                                viewport.pos.x + total_height,
                                                viewport.pos.y,
                                            )),
                                            margin: Default::default(),
                                            width: Size::fit(),
                                            height: Size::fill(),
                                            ..Default::default()
                                        },
                                        layout,
                                    ),
                                }
                                return Some(next);
                            }
                        }
                        self.draw_state.set(ListDrawState::End { viewport });
                        return None;
                    }

                    // If drawing down ran out of items, `end()` moves everything down so the last item ends at
                    // the viewport's bottom. That move can be more than a viewport's height (e.g., the last item
                    // just got a lot shorter), so draw enough items above to still fill the viewport afterward.
                    let stop_above = match list_bottom {
                        Some(bottom) => bottom.min(0.0) - viewport.size.index(vi),
                        None => 0.0,
                    };
                    if !did_draw || pos < stop_above {
                        self.draw_state.set(ListDrawState::End { viewport });
                        return None;
                    }

                    let above = self.prev_drawn_before(index);
                    let pos = pos - rect.size.index(vi);
                    let start = self.expected_start(above, pos, list_bottom, viewport.size.index(vi));
                    self.draw_state.set(ListDrawState::Up {
                        index: above,
                        start,
                        list_bottom,
                        pos,
                        viewport,
                    });

                    // Same axis rule for every further "before first_id" item.
                    match vi {
                        Vec2Index::Y => cx.begin_turtle(
                            Walk {
                                abs_pos: Some(dvec2(viewport.pos.x, viewport.pos.y + start)),
                                margin: Default::default(),
                                width: Size::fill(),
                                height: Size::fit(),
                                ..Default::default()
                            },
                            layout,
                        ),
                        Vec2Index::X => cx.begin_turtle(
                            Walk {
                                abs_pos: Some(dvec2(viewport.pos.x + start, viewport.pos.y)),
                                margin: Default::default(),
                                width: Size::fit(),
                                height: Size::fill(),
                                ..Default::default()
                            },
                            layout,
                        ),
                    }

                    return Some(above);
                }
                _ => (),
            }
        }
        None
    }

    /// Creates a new widget from the given `template` or returns an existing widget,
    /// if one already exists with the same `entry_id`.
    pub fn item(&mut self, cx: &mut Cx, entry_id: usize, template: LiveId) -> WidgetRef {
        self.item_with_existed(cx, entry_id, template).0
    }

    /// Creates a new widget from the given `template` or returns an existing widget,
    /// if one already exists with the same `entry_id` and `template`.
    pub fn item_with_existed(
        &mut self,
        cx: &mut Cx,
        entry_id: usize,
        template: LiveId,
    ) -> (WidgetRef, bool) {
        use std::collections::hash_map::Entry;

        if let Some(template_ref) = self.templates.get(&template) {
            let template_value: ScriptValue = template_ref.as_object().into();
            // Instantiate items in the VM whose heap actually minted the template.
            // Using `cx.with_vm` (the main VM) here would dereference an isolate-heap
            // object id against the main heap and panic out-of-bounds. Resolving from
            // the template ref itself is exact; for a non-isolated (main-app) list it
            // yields MAIN_SPLASH_VM_ID, i.e. exactly `cx.with_vm`, so normal usage is
            // unchanged.
            let Some(vm_id) = cx.script_ref_vm_id(template_ref) else {
                // The isolate that minted this template has been reclaimed, so
                // the list is on its way out too. An empty item is the only
                // honest answer: instantiating from a dead heap is what the
                // comment above warns about.
                return (WidgetRef::empty(), false);
            };
            match self.items.entry(entry_id) {
                Entry::Occupied(mut occ) => {
                    if occ.get().template == template {
                        (occ.get().widget.clone(), true)
                    } else {
                        let widget_ref = if let Some(reused) = self
                            .reusable_items
                            .get_mut(&template)
                            .and_then(|pool| pool.pop())
                        {
                            let widget_ref = reused.widget;
                            // Reused items must be reset to template defaults, otherwise
                            // stale instance/animator state (e.g. selected) can leak to a new entry.
                            cx.with_script_vm_id(vm_id, |vm| {
                                let mut widget_ref = widget_ref.clone();
                                widget_ref.script_apply(
                                    vm,
                                    &Apply::Reload,
                                    &mut Scope::empty(),
                                    template_value,
                                );
                            });
                            widget_ref
                        } else {
                            cx.with_script_vm_id(vm_id, |vm| {
                                WidgetRef::script_from_value(vm, template_value)
                            })
                        };
                        occ.insert(WidgetItem {
                            template,
                            widget: widget_ref.clone(),
                        });
                        cx.widget_tree_insert_child(
                            self.uid,
                            LiveId(entry_id as u64),
                            widget_ref.clone(),
                        );
                        (widget_ref, false)
                    }
                }
                Entry::Vacant(vac) => {
                    let widget_ref = if let Some(reused) = self
                        .reusable_items
                        .get_mut(&template)
                        .and_then(|pool| pool.pop())
                    {
                        let widget_ref = reused.widget;
                        // Reused items must be reset to template defaults, otherwise
                        // stale instance/animator state (e.g. selected) can leak to a new entry.
                        cx.with_script_vm_id(vm_id, |vm| {
                            let mut widget_ref = widget_ref.clone();
                            widget_ref.script_apply(
                                vm,
                                &Apply::Reload,
                                &mut Scope::empty(),
                                template_value,
                            );
                        });
                        widget_ref
                    } else {
                        cx.with_script_vm_id(vm_id, |vm| {
                            WidgetRef::script_from_value(vm, template_value)
                        })
                    };
                    vac.insert(WidgetItem {
                        template,
                        widget: widget_ref.clone(),
                    });
                    cx.widget_tree_insert_child(
                        self.uid,
                        LiveId(entry_id as u64),
                        widget_ref.clone(),
                    );
                    (widget_ref, false)
                }
            }
        } else {
            error!("Template not found: {template}. Did you add it to the <PortalList> instance?");
            (WidgetRef::empty(), false)
        }
    }

    /// Returns a reference to the template and widget for the given `entry_id`.
    pub fn get_item(&self, entry_id: usize) -> Option<(LiveId, WidgetRef)> {
        self.items
            .get(&entry_id)
            .map(|item| (item.template, item.widget.clone()))
    }

    /// Returns the current in-use items in this PortalList, keyed by entry id.
    ///
    /// This excludes widgets in the reusable pool.
    pub fn items(&self) -> &ComponentMap<usize, WidgetItem> {
        &self.items
    }

    pub fn set_item_range(&mut self, cx: &mut Cx, range_start: usize, range_end: usize) {
        let range_changed = self.range_start != range_start || self.range_end != range_end;
        self.range_start = range_start;

        if range_changed {
            self.range_end = range_end;

            // Initialize or resize the height tree, where skipped items take up no space.
            let size = range_end.saturating_sub(range_start);
            let average = self.height_cache.average();
            let tree = self.height_tree.get_or_insert_with(|| HeightTree::new(0, average));
            self.skipped.resize_tree(tree, range_start, size);

            if self.tail_range {
                self.first_id = self.range_end.max(1) - 1;
                self.first_scroll = 0.0;
            }
            self.update_scroll_bar(cx);
        }
    }

    pub fn update_scroll_bar(&mut self, cx: &mut Cx) {
        // Use pixel-based position from height_tree
        if let Some(ref tree) = self.height_tree {
            let first_idx = self.first_id.saturating_sub(self.range_start);

            // Get cumulative height up to (but not including) first_id
            let height_before = if first_idx > 0 {
                tree.prefix_sum(first_idx - 1)
            } else {
                0.0
            };

            // first_scroll is typically 0 or negative (item partially scrolled off top)
            // Negate it because negative first_scroll means we've scrolled down into the item
            let scroll_pos = (height_before - self.first_scroll).max(0.0);
            self.scroll_bar.set_scroll_pos_no_action(cx, scroll_pos);
        } else {
            // Fallback to old integer-based calculation
            let scroll_pos = ((self.first_id - self.range_start) as f64
                / ((self.range_end - self.range_start).max(self.view_window + 1) - self.view_window)
                    as f64)
                * self.scroll_bar.get_scroll_view_total();
            self.scroll_bar.set_scroll_pos_no_action(cx, scroll_pos);
        }
    }

    /// Applies a wheel or trackpad scroll event that this list owns (see [`Cx::is_scroll_owner`]).
    fn handle_scroll(&mut self, cx: &mut Cx, e: &ScrollEvent, delta: f64) {
        // Trackpad scrolling on macOS is a gesture with phases: user-driven deltas
        // while the fingers move (`Began`/`Changed`), then the OS's own decaying
        // `Momentum` deltas after they lift. Both are applied exactly as delivered,
        // so the feel and the deceleration are the native ones, and the OS ending
        // its stream on a touch gives the native instant stop. Phase-less events
        // (`None`: wheels, X11, Windows) apply their delta directly.
        match e.phase {
            ScrollPhase::Momentum => {
                // Only a stream this list is expecting, applying, or riding
                // pinned at an edge is processed; a stray stream (e.g. one whose
                // coast a press already caught) can't restart motion.
                if self.momentum.accepts_deltas(e.time)
                    && matches!(self.scroll_state, ScrollState::Stopped)
                    && delta != 0.0
                {
                    self.tail_range = false;
                    self.detect_tail_in_draw = true;
                    self.was_scrolling = false;
                    let before = (self.first_id, self.first_scroll);
                    // Overscroll at the top enters the pulldown bounce, like a
                    // touch flick does, seeded with the stream's velocity.
                    let dt = self
                        .momentum
                        .prev_delta_time()
                        .map_or(1.0 / 240.0, |prev| (e.time - prev).max(1.0 / 240.0));
                    let max_v = self.flick_scroll_maximum * PER_FRAME_TO_PER_SECOND;
                    let velocity = (delta / dt).clamp(-max_v, max_v);
                    self.delta_top_scroll(cx, delta, false, true, velocity, false, false);
                    if matches!(self.scroll_state, ScrollState::Pulldown { .. }) {
                        // The bounce owns the motion now; drop the rest of the
                        // stream so it can't fight the spring.
                        self.momentum = MomentumStream::Idle;
                    } else if (self.first_id, self.first_scroll) == before
                        || (self.at_end && delta < 0.0)
                    {
                        // Pinned at a non-bouncing edge: the delta had no effect
                        // and presses here are ordinary clicks, but the stream
                        // stays armed. If content grows past the edge (e.g.
                        // pagination prepending items), the next delta moves the
                        // list again and the flick continues naturally.
                        self.momentum =
                            MomentumStream::Pinned { last_delta_time: e.time };
                    } else {
                        self.momentum = MomentumStream::Live {
                            last_delta_time: e.time,
                            velocity,
                            direction: delta.signum(),
                        };
                    }
                    // A pinned stream's deltas change nothing; skip the redraw
                    // so a stream outliving the edge doesn't spin no-op frames.
                    if (self.first_id, self.first_scroll) != before
                        || !matches!(self.momentum, MomentumStream::Pinned { .. })
                    {
                        self.area.redraw(cx);
                    }
                }
            }
            ScrollPhase::MomentumEnded => {
                // A stream that ends while still live was cut by a touch (or
                // faded on its final delta); one that ends pinned or merely
                // expected just goes idle. The cut is kept because the touch
                // that caused it can be delivered after this event, and a
                // duplicate end event must not erase a fresh cut first.
                self.momentum = if self.momentum.is_live(e.time) {
                    MomentumStream::Cut { at: e.time }
                } else if matches!(self.momentum, MomentumStream::Cut { .. }) {
                    self.momentum
                } else {
                    MomentumStream::Idle
                };
            }
            ScrollPhase::Touched => {
                // A finger contacted the trackpad: instantly stop any kinetic
                // scrolling, like the native catch. The zero delta is not applied
                // and a drag in progress is left alone. If the touch stopped real
                // motion — including a stream whose end event already marked it
                // cut, in whichever order the two were delivered — its own press
                // (arriving separately at finger lift) is the second half of the
                // catch, not a click. During the rubber-band bounce the press is
                // likewise a catch, and the spring settles on its own.
                let was_moving =
                    self.motion_live(e.time) || self.momentum.cut_near(e.time);
                self.momentum = MomentumStream::Idle;
                if matches!(self.scroll_state, ScrollState::Flick { .. }) {
                    self.scroll_state = ScrollState::Stopped;
                    self.was_scrolling = false;
                    self.area.redraw(cx);
                }
                if was_moving {
                    self.touch_caught_motion_at = Some(e.time);
                }
            }
            ScrollPhase::Ended => {
                // Fingers lifted. Apply the final delta; the OS momentum stream
                // that may follow is now expected. A stretched rubber band
                // springs back from here instead (and takes no momentum).
                self.was_scrolling = false;
                self.scroll_state = ScrollState::Stopped;
                self.momentum = MomentumStream::Expected { since: e.time };
                self.stretching = false;
                if self.bounce_at_start && self.is_past_start() {
                    self.momentum = MomentumStream::Idle;
                    self.scroll_state = ScrollState::Pulldown {
                        next_frame: cx.new_next_frame(),
                        x0: self.first_scroll - self.resting_gap,
                        v0: 0.0,
                        clock: FrameClock::default(),
                        at_start: true,
                        touch: false,
                    };
                } else if self.bounce_at_end && self.bounce_overshoot > 0.0 {
                    self.momentum = MomentumStream::Idle;
                    self.scroll_state = ScrollState::Pulldown {
                        next_frame: cx.new_next_frame(),
                        x0: self.bounce_overshoot,
                        v0: 0.0,
                        clock: FrameClock::default(),
                        at_start: false,
                        touch: false,
                    };
                }
                if delta != 0.0 {
                    self.tail_range = false;
                    self.detect_tail_in_draw = true;
                    self.delta_top_scroll(cx, delta, true, false, 0.0, false, true);
                    self.area.redraw(cx);
                }
            }
            // Finger-driven deltas apply directly, stretching the rubber band
            // past an edge. A user-driven delta also stops any in-progress
            // momentum fling, so putting fingers back on the pad catches the
            // scroll.
            ScrollPhase::Began | ScrollPhase::Changed => {
                self.tail_range = false;
                self.detect_tail_in_draw = true;
                self.was_scrolling = false;
                self.momentum = MomentumStream::Idle;
                if delta != 0.0 {
                    self.last_finger_scroll_time = Some(e.time);
                }
                self.scroll_state = ScrollState::Stopped;
                self.delta_top_scroll(cx, delta, false, false, 0.0, false, true);
                self.area.redraw(cx);
            }
            // `None` (wheels) applies the delta directly and clips at the edges.
            _ => {
                self.tail_range = false;
                self.detect_tail_in_draw = true;
                self.was_scrolling = false;
                self.momentum = MomentumStream::Idle;
                self.bounce_overshoot = 0.0;
                self.scroll_state = ScrollState::Stopped;
                // Clip to the top and don't transition to pulldown; overscroll bounce
                // is only for touch drag/flick.
                self.delta_top_scroll(cx, delta, true, false, 0.0, false, true);
                // Note: we intentionally do NOT reset `at_end` here.
                // `at_end` is authoritatively recalculated each draw cycle
                // in `end()`, and the redraw is already triggered below.
                // Eagerly resetting it here would create a stale `false` value
                // visible to any code that checks `is_at_end()` before the
                // next draw completes.
                self.area.redraw(cx);
            }
        }
    }

    /// Instantly stops every kind of scroll motion — drag/fling/bounce animation,
    /// rubber-band overshoot, and any OS momentum stream — returning the list to its
    /// resting state. Explicit navigation (keyboard, programmatic scrolls) calls this
    /// first, so no leftover motion resumes from wherever the viewport lands.
    fn stop_all_scroll_motion(&mut self) {
        self.scroll_state = ScrollState::Stopped;
        self.momentum = MomentumStream::Idle;
        self.bounce_overshoot = 0.0;
        self.stretching = false;
        self.was_scrolling = false;
        self.caught_fling = None;
    }

    /// Whether a press at `time` belongs to a touch that just stopped live motion.
    fn press_is_catch(&self, time: f64) -> bool {
        self.touch_caught_motion_at
            .is_some_and(|at| time - at < CATCH_PRESS_WINDOW)
    }

    /// Whether anything is moving the list at `time`: an animation state, a live
    /// coast, or active finger-driven scrolling. Presses during any of these are
    /// stops, not clicks.
    fn motion_live(&self, time: f64) -> bool {
        matches!(
            self.scroll_state,
            ScrollState::Flick { parked: false, .. }
                | ScrollState::Pulldown { .. }
                | ScrollState::ScrollingTo { .. }
                | ScrollState::Tailing { .. }
        ) || self.momentum.is_live(time)
            || press_settles_finger_scroll(self.last_finger_scroll_time, time)
    }

    fn delta_top_scroll(
        &mut self,
        cx: &mut Cx,
        delta: f64,
        clip_top: bool,
        transition_to_pulldown: bool,
        bounce_velocity: f64,
        touch: bool,
        user_driven: bool,
    ) {
        let mut delta = delta;
        if user_driven {
            self.user_scroll_travel += delta;
        }
        let fingers_down = !clip_top && !transition_to_pulldown;
        let extent = self.area.rect(cx).size.index(self.vec_index);
        let resting_gap = self.resting_gap;
        // Items that don't fill the viewport are at both edges at once. If they're pulled past
        // the start, moving back toward the end first undoes that pull.
        let was_past_start = self.is_past_start();

        // A finger-driven gesture past the end edge stretches the rubber band
        // instead of scrolling. A finger on the screen follows the loose iOS
        // curve, a trackpad finger the stiffer linear one (see `scroll_motion`);
        // movement back toward the content unwinds along the same curve first.
        if fingers_down
            && self.bounce_at_end
            && self.at_end
            && !was_past_start
            && (delta < 0.0 || self.bounce_overshoot > 0.0)
        {
            let raw = stretch_raw(self.bounce_overshoot, extent, touch) - delta;
            if raw >= 0.0 {
                self.bounce_overshoot = stretch_displayed(raw, extent, touch);
                delta = 0.0;
            } else {
                self.bounce_overshoot = 0.0;
                delta = -raw;
            }
        }

        if self.range_start == self.range_end {
            self.first_scroll = 0.0;
        } else if self.first_id == self.range_start
            && self.bounce_at_start
            && fingers_down
            && delta > 0.0
            && self.first_scroll + delta > resting_gap
        {
            // Same rubber band past the start edge: split the delta at the edge
            // and damp only the part beyond it.
            let into = (resting_gap - self.first_scroll).max(0.0).min(delta);
            let over = delta - into;
            let raw = stretch_raw((self.first_scroll - resting_gap).max(0.0), extent, touch) + over;
            self.first_scroll =
                self.first_scroll.min(resting_gap) + into + stretch_displayed(raw, extent, touch);
        } else if self.bounce_at_start
            && fingers_down
            && touch
            && delta < 0.0
            && was_past_start
        {
            // A finger moving back toward the content unwinds the stretch along
            // the same curve it stretched by, so the content tracks the finger;
            // only travel beyond the unwind scrolls the content again.
            let raw = stretch_raw(self.first_scroll - resting_gap, extent, true) + delta;
            self.first_scroll = resting_gap
                + if raw >= 0.0 { stretch_displayed(raw, extent, true) } else { raw };
        } else {
            self.first_scroll += delta;
        }

        // One huge downward wheel delta (a fast coast) used to leave the whole
        // travel as negative first_scroll backlog: the draw loop then
        // instantiates and draws every row between the old viewport and the
        // new one (dy=8000 drew ~200 live rows down to y=-7391), only for
        // end() to renormalise afterwards. Convert any beyond-a-viewport
        // backlog into a first_id jump through the height tree first — the
        // same mapping a scroll-bar drag lands by — so the draw only ever
        // walks the rows around the viewport.
        if extent > 0.0 && self.first_scroll < -extent {
            if let Some(tree) = self.height_tree.as_ref() {
                let first_idx = self.first_id.saturating_sub(self.range_start);
                let height_before =
                    if first_idx > 0 { tree.prefix_sum(first_idx - 1) } else { 0.0 };
                let target = (height_before - self.first_scroll).max(0.0);
                let (item_idx, offset) = tree.find_position(target);
                self.first_id = self.range_start + item_idx;
                self.first_scroll = -offset;
            }
        }

        if self.first_id == self.range_start {
            if !self.bounce_at_start {
                self.first_scroll = self.first_scroll.min(resting_gap);
            }
            if transition_to_pulldown && self.bounce_at_start && self.first_scroll > resting_gap {
                self.scroll_state = ScrollState::Pulldown {
                    next_frame: cx.new_next_frame(),
                    x0: self.first_scroll - resting_gap,
                    v0: bounce_velocity,
                    clock: FrameClock::default(),
                    at_start: true,
                    touch,
                };
            }
        }
        if clip_top && self.is_past_start() {
            self.first_scroll = resting_gap;
        }
        if self.at_end && delta < 0.0 && !was_past_start {
            self.was_scrolling = false;
            if transition_to_pulldown
                && self.bounce_at_end
                && bounce_velocity < 0.0
                && !matches!(self.scroll_state, ScrollState::Pulldown { .. })
            {
                // A fling reaching the end bounces there too, seeded with the
                // remaining momentum.
                self.scroll_state = ScrollState::Pulldown {
                    next_frame: cx.new_next_frame(),
                    x0: 0.0,
                    v0: -bounce_velocity,
                    clock: FrameClock::default(),
                    at_start: false,
                    touch,
                };
            } else {
                self.scroll_state = ScrollState::Stopped;
            }
        }
        self.stretching = fingers_down
            && (self.is_past_start() || self.bounce_overshoot > 0.0);
        self.update_scroll_bar(cx);
    }

    /// Whether the list is pulled past its start edge, beyond where it rests.
    fn is_past_start(&self) -> bool {
        self.first_id == self.range_start && self.first_scroll > self.resting_gap
    }

    /// Returns `true` if currently at the end of the list.
    pub fn is_at_end(&self) -> bool {
        self.at_end
    }

    /// Returns how far the end of the list is past the end of the viewport, in pixels.
    ///
    /// This is `0.0` once the end of the list is on screen. Items that haven't been drawn yet
    /// count with the average size of the ones that have, so it's an estimate when such items
    /// are between the viewport and the end. Returns `None` before the first draw.
    pub fn distance_to_end(&self, cx: &Cx) -> Option<f64> {
        let end = self.item_top_from_height_tree(self.range_end)?;
        Some((end - self.viewport_size(cx)).max(0.0))
    }

    /// Returns where the item `item_id` starts, from the start of the viewport like [`Self::drawn_slot()`],
    /// even if it isn't on screen: it's negative for an item before the viewport.
    ///
    /// Items that haven't been drawn yet count with the average size of the ones that have,
    /// so it's an estimate when such items are between the viewport and this one.
    /// Returns `None` before the first draw.
    pub fn item_start(&self, item_id: usize) -> Option<f64> {
        self.item_top_from_height_tree(item_id)
    }

    /// Whether the items don't all fit in the viewport, so the list has somewhere to scroll.
    pub fn is_scrollable(&self) -> bool {
        let is_at_start = self.first_id <= self.range_start && self.first_scroll > -0.5;
        self.range_end > self.range_start && !(is_at_start && self.at_end)
    }

    /// Whether a press may drag-scroll this list: a nested scrollable that took the drag keeps
    /// it. A list with nothing to scroll only rubber-bands, so any scrollable around it goes first.
    fn is_drag_scroll_allowed(&self, cx: &mut Cx, digit_id: DigitId) -> bool {
        if self.is_scrollable() {
            cx.is_scroll_drag_owner(digit_id, self.vec_index, self.area)
        } else {
            cx.fingers.scroll_drag_owner(digit_id, self.vec_index).is_none()
        }
    }

    /// Enables or disables auto-tracking the last item in the list.
    pub fn set_tail_range(&mut self, tail_range: bool) {
        self.tail_range = tail_range;
    }

    /// Sets the flow direction, e.g. to switch a list between a vertical
    /// (`Flow::Down`) and horizontal (`Flow::right()`) layout at runtime.
    pub fn set_flow(&mut self, cx: &mut Cx, flow: Flow) {
        if self.layout.flow != flow {
            self.layout.flow = flow;
            // `vec_index` is the axis the list actually lays out along; it's normally
            // derived from `flow` in `on_after_apply`, so keep it in sync here too.
            self.vec_index = if let Flow::Down = flow { Vec2Index::Y } else { Vec2Index::X };
            self.redraw(cx);
        }
    }

    /// Tells the list which items to skip, e.g. the ones in a collapsed group, besides its summary item.
    ///
    /// `ranges` are ranges of item ids, which must be in order with no overlaps. The list skips right over
    /// those items while drawing (so it doesn't keep them around or send them events), and counts
    /// them as taking up no space for scrolling. Items that aren't skipped anymore get an estimated
    /// height again until they're drawn.
    ///
    /// The list still asks for a skipped item in a few cases: a draw always starts at `first_id`, and
    /// the list never skips the first or last item in the range, since drawing those is how it knows
    /// it reached an end. Draw any skipped item it asks for at zero size.
    ///
    /// Call this before drawing any items, e.g. right after [`Self::set_item_range()`].
    /// It's cheap when nothing changed, so it's fine to call it on every draw.
    pub fn set_skipped_ranges(&mut self, ranges: &[Range<usize>]) {
        if ranges != self.skipped.0.as_slice() {
            self.skipped.set(ranges, self.range_start, self.height_tree.as_mut());
        }
    }

    /// Returns the item to draw after `index` on the way down.
    ///
    /// That's the next one that isn't skipped (see [`Self::set_skipped_ranges()`]), but it never
    /// skips past the last item in the range.
    fn next_drawn_after(&self, index: usize) -> usize {
        self.skipped.next_unskipped_after(index).min(self.range_end.saturating_sub(1)).max(index + 1)
    }

    /// Returns the item to draw before `index` on the way up.
    ///
    /// That's the last one before `index` that isn't skipped, but it never skips past the first
    /// item in the range.
    fn prev_drawn_before(&self, index: usize) -> usize {
        self.skipped.prev_unskipped_before(index).max(self.range_start)
    }

    /// Returns where to draw the item at `index` along the list, if the item after it starts at `next_start`.
    ///
    /// We only know how large an item is once it's drawn, so this expects it to be as large as last time,
    /// and `end()` moves it if it isn't. We could also draw every item above in the same place and move it later,
    /// but then cached views in it can't tell that they'll end up in a new place, so they wouldn't redraw.
    fn expected_start(&self, index: usize, next_start: f64, list_bottom: Option<f64>, viewport_size: f64) -> f64 {
        let size = self.height_tree.as_ref().map_or(0.0, |tree| tree.point_query(index - self.range_start));
        // `end()` moves everything down by this much if the list ends above the bottom of the viewport.
        let moved_down = list_bottom.map_or(0.0, |bottom| (viewport_size - bottom).max(0.0));
        next_start + moved_down - size
    }

    /// Sets the first visible item and scroll offset.
    pub fn set_first_id_and_scroll(&mut self, first_id: usize, first_scroll: f64) {
        self.set_first_id_and_scroll_in_place(first_id, first_scroll);
        // The list was repositioned by code, so showing the start/end now is
        // news again (e.g. a list re-purposed for other content).
        self.forget_reached_edges();
        // The new position is meant for the viewport we'll draw next, not the last one.
        self.last_viewport_size = 0.0;
    }

    /// Sets the first visible item and scroll offset to keep showing the same content.
    ///
    /// This is for when the items changed but the view shouldn't move, e.g. after items got added
    /// above the first one. Unlike [`Self::set_first_id_and_scroll()`], a start or end of the list
    /// that's already on screen doesn't get announced again (see [`PortalListAction::ReachedStart`]).
    pub fn set_first_id_and_scroll_in_place(&mut self, first_id: usize, first_scroll: f64) {
        self.first_id = first_id;
        // A positive offset on the first item means a gap above the start edge;
        // when that edge doesn't bounce, pin to it rather than letting a
        // programmatic reposition conjure overscroll no gesture could create.
        self.first_scroll = if first_id == self.range_start && !self.bounce_at_start {
            first_scroll.min(self.resting_gap)
        } else {
            first_scroll
        };
    }

    /// Forget that we already announced the start/end being on screen, so the
    /// next draw that shows one announces it again.
    fn forget_reached_edges(&mut self) {
        self.told_reached_start = false;
        self.told_reached_end = false;
    }

    /// Returns the number of items that are currently visible in the viewport.
    pub fn visible_items(&self) -> usize {
        self.visible_items
    }

    /// The item currently shown first. A list whose content shrank under it
    /// needs this to notice that its viewport is now past the end.
    /// One past the last item id set by `set_item_range`.
    pub fn range_end(&self) -> usize {
        self.range_end
    }

    /// The current scroll offset of `first_id`'s top relative to the
    /// viewport start (paired with [`Self::set_first_id_and_scroll`] for
    /// programmatic nudges; the draw pass renormalizes and clamps).
    pub fn first_scroll(&self) -> f64 {
        self.first_scroll
    }

    pub fn first_id(&self) -> usize {
        self.first_id
    }

    /// Returns the viewport's length along the list, inside its padding.
    ///
    /// `end()` uses this same size when it moves the bottom of the list to the bottom of the viewport.
    fn viewport_size(&self, cx: &Cx) -> f64 {
        let vi = self.vec_index;
        (self.area.rect(cx).size.index(vi) - self.layout.padding.size().index(vi)).max(0.0)
    }

    /// Computes the top position of `target_id` relative to the viewport top
    /// using `first_id`, `first_scroll`, and the height tree.
    ///
    /// Returns `None` if the height tree is not yet available (before the first draw).
    /// A return value of `0.0` means the item's top is exactly at the viewport top;
    /// negative means it is above the viewport, positive means below.
    fn item_top_from_height_tree(&self, target_id: usize) -> Option<f64> {
        let tree = self.height_tree.as_ref()?;
        let first_idx = self.first_id.saturating_sub(self.range_start);
        let target_idx = target_id.saturating_sub(self.range_start);

        let prefix = |i: usize| if i > 0 { tree.prefix_sum(i - 1) } else { 0.0 };

        if target_id >= self.first_id {
            Some(self.first_scroll + prefix(target_idx) - prefix(first_idx))
        } else {
            Some(self.first_scroll - (prefix(first_idx) - prefix(target_idx)))
        }
    }

    /// Initiates a smooth scrolling animation to the specified target item.
    ///
    /// If the target item's top is already visible within the viewport, no scrolling
    /// occurs and [`PortalListAction::SmoothScrollReached`] is emitted immediately.
    ///
    /// Otherwise, the list animates until the target item's top edge is positioned at
    /// `top_offset` pixels below the viewport's top edge, or as close as the start or end
    /// of the list lets it get. A value of `0.0` places the item flush with the viewport
    /// top; `20.0` leaves a 20 px margin. Negative values are clamped to `0.0`.
    /// This also stops the list from following its end (see `set_tail_range()`). If `auto_tail`
    /// is on, the list follows its end again once it's scrolled back to the end.
    pub fn smooth_scroll_to(
        &mut self,
        cx: &mut Cx,
        target_id: usize,
        speed: f64,
        max_items_to_show: Option<usize>,
        top_offset: f64,
    ) {
        self.start_smooth_scroll(cx, target_id, speed, max_items_to_show, top_offset, false);
    }

    /// Starts a smooth scroll to the top of `target_id`, or to the end of the list if `to_end`.
    fn start_smooth_scroll(
        &mut self,
        cx: &mut Cx,
        target_id: usize,
        speed: f64,
        max_items_to_show: Option<usize>,
        top_offset: f64,
        to_end: bool,
    ) {
        if self.items.is_empty() {
            return;
        }
        if target_id < self.range_start || target_id > self.range_end {
            return;
        }

        // Check if the target item's top is already visible in the viewport.
        // Compute the target's top position relative to viewport using first_id,
        // first_scroll, and the height_tree — this avoids relying on widget rects
        // which may be clipped for partially-visible items.
        let viewport_size = self.viewport_size(cx);
        let item_top = self.item_top_from_height_tree(target_id);
        if viewport_size > 0.0 {
            if let Some(item_top) = item_top {
                // A scroll to the end is already done if the list is at its end,
                // even if the last item is tall and its top is above the viewport.
                let settled = if to_end {
                    self.at_end
                } else {
                    item_top >= 0.0 && item_top < viewport_size
                };
                if settled {
                    // Stop any earlier smooth scroll that's still heading somewhere else,
                    // or it'd carry the list right past this target.
                    if matches!(self.scroll_state, ScrollState::ScrollingTo { target_id: id, to_end: was_to_end, .. }
                        if id != target_id || was_to_end != to_end)
                    {
                        self.scroll_state = ScrollState::Stopped;
                        self.was_scrolling = false;
                    }
                    // The list is already at its end, so follow its end from now on. Don't wait for the
                    // next draw to check: if new items were just added, that draw won't be at the end.
                    if self.at_end && self.auto_tail {
                        self.tail_range = true;
                    }
                    cx.widget_action(self.widget_uid(), PortalListAction::SmoothScrollReached);
                    return;
                }
            }
        }

        let max_items_to_show = max_items_to_show.unwrap_or(SMOOTH_SCROLL_MAXIMUM_WINDOW);

        // Determine scroll direction from the item's actual pixel position
        // relative to the viewport, not from index comparison alone.
        // When first_scroll is very negative, items with target_id > first_id
        // can still be above the viewport.
        let scroll_direction: f64 = if let Some(item_top) = item_top {
            if item_top < 0.0 {
                1.0
            } else {
                -1.0
            }
        } else {
            // Height tree unavailable; fall back to index comparison.
            if target_id > self.first_id {
                -1.0
            } else {
                1.0
            }
        };

        let starting_id: Option<usize>;
        if target_id > self.first_id {
            starting_id = ((target_id.saturating_sub(self.first_id)) > max_items_to_show)
                .then_some(target_id.saturating_sub(max_items_to_show));
        } else {
            starting_id = ((self.first_id.saturating_sub(target_id)) > max_items_to_show)
                .then_some(target_id + max_items_to_show);
        }

        if let Some(start) = starting_id {
            self.first_id = start;
        }
        // A programmatic scroll stops every other kind of motion first, so a
        // leftover fling, bounce, or OS momentum stream can't fight or resume
        // after it finishes.
        self.stop_all_scroll_motion();
        // Scrolling to anywhere but the end also stops the list from following its end,
        // otherwise each draw would pull the list right back down to the end.
        if !to_end {
            self.tail_range = false;
            self.tail_adjustment_needed = 0.0;
            self.detect_tail_in_draw = false;
        }
        self.scroll_state = ScrollState::ScrollingTo {
            target_id,
            delta: speed.abs() * scroll_direction,
            next_frame: cx.new_next_frame(),
            top_offset,
            to_end,
        };
    }

    /// Triggers a scrolling animation to the end of the list.
    ///
    /// The scroll ends with the bottom of the last item at the bottom of the viewport (even if that
    /// item is taller than the viewport). With `auto_tail`, the list follows its end from then on.
    pub fn smooth_scroll_to_end(
        &mut self,
        cx: &mut Cx,
        speed: f64,
        max_items_to_show: Option<usize>,
    ) {
        if self.items.is_empty() {
            return;
        }
        // `range_end` is exclusive, so the last item is one before it.
        let target_id = self.range_end.saturating_sub(1);
        // `speed` is a per-frame pixel delta. Scale it to the distance so the
        // animation takes the same time from anywhere in the list. Measure from the bottom
        // of the list to the bottom of the viewport, since that's where this scroll stops.
        let viewport_size = self.viewport_size(cx);
        let speed = match self.item_top_from_height_tree(self.range_end) {
            Some(bottom) => ((bottom - viewport_size).abs() / SMOOTH_SCROLL_TO_END_FRAMES).max(speed),
            None => speed,
        };
        // By default, scroll the whole way instead of jumping to within a few items of the end first,
        // since that jump would be most of the distance and the scroll wouldn't look smooth.
        self.start_smooth_scroll(
            cx,
            target_id,
            speed,
            max_items_to_show.or(Some(usize::MAX)),
            0.0,
            true,
        );
    }

    /// Returns whether this PortalList is currently filling the viewport.
    pub fn is_filling_viewport(&self) -> bool {
        !self.not_filling_viewport
    }

    /// Returns where the item `item_id` was in the list's last draw, if it got drawn.
    ///
    /// Unlike [`Self::position_of_item()`], this doesn't need a `Cx`, and it goes from the start of the
    /// viewport like [`Self::first_scroll()`] does. So passing its `start` to [`Self::set_first_id_and_scroll()`]
    /// puts the item right back where it was drawn, e.g. to keep it in place when items get added above it.
    pub fn drawn_slot(&self, item_id: usize) -> Option<DrawnSlot> {
        let vi = self.vec_index;
        self.draw_align_list.iter()
            .find(|item| item.index == item_id)
            .map(|item| DrawnSlot { start: item.shift, size: item.size.index(vi) })
    }

    /// Returns the "start" position of the item with the given `entry_id`.
    pub fn position_of_item(&self, cx: &Cx, entry_id: usize) -> Option<f64> {
        const ZEROED: Rect = Rect {
            pos: Vec2d { x: 0.0, y: 0.0 },
            size: Vec2d { x: 0.0, y: 0.0 },
        };

        if let Some(item) = self.items.get(&entry_id) {
            let item_rect = item.widget.area().rect(cx);
            if item_rect == ZEROED {
                return None;
            }
            let self_rect = self.area.rect(cx);
            if self_rect == ZEROED {
                return None;
            }
            let vi = self.vec_index;
            Some(item_rect.pos.index(vi) - self_rect.pos.index(vi))
        } else {
            None
        }
    }

    // ---- Cross-boundary text selection methods ----

    /// Check if we have an active selection
    pub fn has_selection(&self) -> bool {
        self.selection_anchor.is_some() && self.selection_cursor.is_some()
    }

    /// Clear the selection state
    pub fn clear_selection(&mut self, cx: &mut Cx) {
        self.selection_anchor = None;
        self.selection_cursor = None;
        self.is_selecting = false;
        self.select_scroll_state = None;

        // Clear selection on all items
        for item in self.items.values() {
            item.widget.selection_clear();
        }
        cx.hide_clipboard_actions();
        self.area.redraw(cx);
    }

    /// Get the selection range (start_item, start_char) to (end_item, end_char) in sorted order
    /// Find which item and character index is at the given absolute position
    fn hit_test_selection(&self, cx: &Cx, abs: DVec2) -> Option<(usize, usize)> {
        let vi = self.vec_index;
        let mouse_pos = abs.index(vi);
        if self.items.is_empty() {
            return None;
        }

        // Get the PortalList's own rect to check viewport bounds
        let list_rect = self.area.rect(cx);
        let list_top = list_rect.pos.index(vi);
        let list_bottom = list_top + list_rect.size.index(vi);

        // Find visible items (those with non-zero rects) and their bounds
        // Items in the map may include non-visible items with zero rects
        let mut first_visible_id: Option<usize> = None;
        let mut last_visible_id: Option<usize> = None;
        let mut bottom_edge = list_top;

        for (&item_id, item) in self.items.iter() {
            let rect = item.widget.area().rect(cx);
            // Only consider items with valid (non-zero) rects
            if rect.size.index(vi) > 0.0 {
                if first_visible_id.is_none() || item_id < first_visible_id.unwrap() {
                    first_visible_id = Some(item_id);
                }
                if last_visible_id.is_none() || item_id > last_visible_id.unwrap() {
                    last_visible_id = Some(item_id);
                }
                let item_bottom = rect.pos.index(vi) + rect.size.index(vi);
                if item_bottom > bottom_edge {
                    bottom_edge = item_bottom;
                }
            }
        }

        let first_id = first_visible_id.unwrap_or(self.first_id);
        let last_id = last_visible_id.unwrap_or(self.first_id);

        // Check if mouse is above or below the viewport
        if mouse_pos < list_top {
            return Some((first_id, 0));
        } else if mouse_pos > list_bottom {
            let text_len = self
                .items
                .get(&last_id)
                .map(|item| item.widget.selection_text_len())
                .unwrap_or(0);
            return Some((last_id, text_len));
        }

        // Mouse is within the viewport - find which item contains this position
        for (item_id, item) in self.items.iter() {
            let item_rect = item.widget.area().rect(cx);
            if item_rect.contains(abs) {
                // Found the item, now get char index
                let char_idx = item.widget.selection_point_to_char_index(cx, abs);
                if let Some(char_idx) = char_idx {
                    return Some((*item_id, char_idx));
                }
            }
        }
        // Mouse is inside viewport but not in any item (gap between items or empty space)
        // Find the closest item boundary and snap to it

        // Snap to end of last item if below all items
        if mouse_pos > bottom_edge {
            let text_len = self
                .items
                .get(&last_id)
                .map(|item| item.widget.selection_text_len())
                .unwrap_or(0);
            return Some((last_id, text_len));
        }

        // Mouse is in a gap between items - find the item directly above
        // For selection purposes, gaps belong to the item above (snap to end of that item)
        let mut item_above: Option<(usize, f64)> = None; // (item_id, bottom_edge)

        for (item_id, item) in self.items.iter() {
            let item_rect = item.widget.area().rect(cx);
            let item_top = item_rect.pos.index(vi);
            let item_bottom = item_top + item_rect.size.index(vi);

            // Skip items with zero-size rects (not currently visible)
            if item_rect.size.index(vi) <= 0.0 {
                continue;
            }

            // Item is above the mouse position
            if item_bottom <= mouse_pos {
                if item_above.is_none() || item_bottom > item_above.unwrap().1 {
                    item_above = Some((*item_id, item_bottom));
                }
            }
        }

        // Snap to end of item above
        if let Some((above_id, _)) = item_above {
            let text_len = self
                .items
                .get(&above_id)
                .map(|item| item.widget.selection_text_len())
                .unwrap_or(0);
            return Some((above_id, text_len));
        }

        // No item above - snap to start of first item
        Some((first_id, 0))
    }

    fn get_selection_range(&self) -> Option<((usize, usize), (usize, usize))> {
        let anchor = self.selection_anchor?;
        let cursor = self.selection_cursor?;

        // Sort by item_id first, then by char_index
        if anchor.0 < cursor.0 || (anchor.0 == cursor.0 && anchor.1 <= cursor.1) {
            Some((anchor, cursor))
        } else {
            Some((cursor, anchor))
        }
    }

    /// Collect selected text from all items in the selection range
    pub fn get_selected_text(&self) -> String {
        let Some((start, end)) = self.get_selection_range() else {
            return String::new();
        };

        let mut result = String::new();

        // Iterate through items in order
        for item_id in start.0..=end.0 {
            if let Some(item) = self.items.get(&item_id) {
                let text = if item_id == start.0 && item_id == end.0 {
                    // Single item selection
                    item.widget.selection_get_text_for_range(start.1, end.1)
                } else if item_id == start.0 {
                    // First item - from start char to end
                    item.widget
                        .selection_get_text_for_range(start.1, item.widget.selection_text_len())
                } else if item_id == end.0 {
                    // Last item - from beginning to end char
                    item.widget.selection_get_text_for_range(0, end.1)
                } else {
                    // Middle item - full text
                    item.widget.selection_get_full_text()
                };

                if !result.is_empty() && !text.is_empty() {
                    result.push('\n');
                }
                result.push_str(&text);
            }
        }

        result
    }

    fn selection_clipboard_rect(&self, cx: &Cx) -> Rect {
        let Some((start, end)) = self.get_selection_range() else {
            return self.area.rect(cx);
        };

        let mut out: Option<Rect> = None;
        for item_id in start.0..=end.0 {
            if let Some(item) = self.items.get(&item_id) {
                let rect = item.widget.area().rect(cx);
                if rect.size.x <= 0.0 || rect.size.y <= 0.0 {
                    continue;
                }
                out = Some(if let Some(acc) = out {
                    let x0 = acc.pos.x.min(rect.pos.x);
                    let y0 = acc.pos.y.min(rect.pos.y);
                    let x1 = (acc.pos.x + acc.size.x).max(rect.pos.x + rect.size.x);
                    let y1 = (acc.pos.y + acc.size.y).max(rect.pos.y + rect.size.y);
                    Rect {
                        pos: dvec2(x0, y0),
                        size: dvec2((x1 - x0).max(1.0), (y1 - y0).max(1.0)),
                    }
                } else {
                    rect
                });
            }
        }

        out.unwrap_or_else(|| self.area.rect(cx))
    }

    fn select_all_visible(&mut self, cx: &mut Cx) {
        let Some((&first_id, _)) = self.items.iter().min_by_key(|(id, _)| *id) else {
            return;
        };
        let Some((&last_id, last_item)) = self.items.iter().max_by_key(|(id, _)| *id) else {
            return;
        };

        self.selection_anchor = Some((first_id, 0));
        self.selection_cursor = Some((last_id, last_item.widget.selection_text_len()));
        self.update_item_selections(cx);
        self.area.redraw(cx);
    }

    /// Update selection visuals on TextFlow items based on current selection state
    fn update_item_selections(&mut self, cx: &mut Cx) {
        let Some((start, end)) = self.get_selection_range() else {
            return;
        };
        for (item_id, item) in self.items.iter() {
            let item_id = *item_id;
            if item_id < start.0 || item_id > end.0 {
                // Not in selection range
                item.widget.selection_clear();
            } else if item_id == start.0 && item_id == end.0 {
                // Single item selection
                item.widget.selection_set(start.1, end.1);
            } else if item_id == start.0 {
                // First item - from start char to end of text
                let len = item.widget.selection_text_len();
                item.widget.selection_set(start.1, len);
            } else if item_id == end.0 {
                // Last item - from beginning to end char
                item.widget.selection_set(0, end.1);
            } else {
                // Middle item - select all
                item.widget.selection_select_all();
            }
            // Required for cached item templates (e.g. View with new_batch),
            // where selection mutations do not automatically invalidate draw caches.
            item.widget.redraw(cx);
        }

        self.area.redraw(cx);
    }

    /// Check if a point hits any interactive widget (link, button, etc.) in any of the visible items.
    fn point_hits_interactive_item(&self, cx: &Cx, abs: DVec2) -> bool {
        for (item_id, item) in self.items.iter() {
            if !self.is_parked(*item_id)
                && item
                    .widget
                    .find_interactive_widget_from_point(cx, abs)
                    .is_some()
            {
                return true;
            }
        }
        false
    }

    /// Returns whether `keep_nearby_items` kept this item alive without drawing it last time.
    fn is_parked(&self, item_id: usize) -> bool {
        self.parked_items.binary_search_by_key(&item_id, |parked| parked.item_id).is_ok()
    }
}

impl WidgetNode for PortalList {
    fn widget_uid(&self) -> WidgetUid {
        self.uid
    }
    fn walk(&mut self, _cx: &mut Cx) -> Walk {
        self.walk
    }

    fn area(&self) -> Area {
        self.area
    }

    fn redraw(&mut self, cx: &mut Cx) {
        self.area.redraw(cx);
    }

    fn children(&self, visit: &mut dyn FnMut(LiveId, WidgetRef)) {
        for (item_id, item) in self.items.iter() {
            visit(LiveId(*item_id as u64), item.widget.clone());
        }
    }

    fn cancel_children_impl(&self, visit: &mut dyn FnMut(LiveId, WidgetRef)) -> bool {
        let Some(last) = self.last_visible_id else { return true };
        let first = self.first_id.max(self.range_start);
        for row in &self.draw_align_list {
            if (first..=last).contains(&row.index) {
                if let Some(item) = self.items.get(&row.index) {
                    visit(LiveId(row.index as u64), item.widget.clone());
                }
            }
        }
        true
    }

    fn skip_widget_tree_search(&self) -> bool {
        self.skip_widget_tree_search
    }

    fn find_widgets_from_point(&self, cx: &Cx, point: DVec2, found: &mut dyn FnMut(&WidgetRef)) {
        for (item_id, item) in self.items.iter() {
            if !self.is_parked(*item_id) {
                item.widget.find_widgets_from_point(cx, point, found);
            }
        }
    }
}

impl Widget for PortalList {
    fn handle_event(&mut self, cx: &mut Cx, event: &Event, scope: &mut Scope) {
        let uid = self.widget_uid();

        // Selection autoscroll is driven by next-frame ticks. If pointer-up happens outside
        // hit testing, selection can get "stuck" and keep scheduling frames. Clear it on
        // global release/wheel-without-button as a safety net.
        if self.is_selecting {
            let clear_selection_autoscroll = match event {
                Event::MouseUp(_) => true,
                Event::TouchUpdate(e) => e
                    .touches
                    .iter()
                    .any(|touch| matches!(touch.state, TouchState::Stop | TouchState::Cancel | TouchState::Stable)),
                Event::Scroll(_) => cx.fingers.first_mouse_button.is_none(),
                _ => false,
            };
            if clear_selection_autoscroll {
                self.is_selecting = false;
                self.select_scroll_state = None;
            }
        }

        let mut scroll_to = None;
        let bar_pos_before = self.scroll_bar.get_scroll_pos();
        self.scroll_bar
            .handle_event_with(cx, event, &mut |_cx, action| {
                if let ScrollBarAction::Scroll {
                    scroll_pos,
                    view_total,
                    view_visible,
                } = action
                {
                    scroll_to = Some((scroll_pos, scroll_pos + 0.5 >= view_total - view_visible));
                }
            });

        if let Some((scroll_to, at_end)) = scroll_to {
            // A momentum fling / programmatic scroll owns `first_scroll` directly and updates the
            // scroll bar only to reflect itself (via `set_scroll_pos_no_action`). The bar can still
            // emit a Scroll action whose height-tree position is quantized to the nearest item/offset;
            // honoring it here snaps `first_scroll` back by up to ~1px every frame, fighting the
            // animation. At the slow end of a flick — where the real per-frame motion is sub-pixel —
            // that snap-back dominates and the content shakes in place instead of gliding to a stop.
            // So ignore bar-driven scroll resets while an animation owns the position; honor them only
            // for genuine user scroll-bar drags (when no such animation is active).
            let animation_owns_scroll = matches!(
                self.scroll_state,
                ScrollState::Flick { parked: false, .. }
                    | ScrollState::Pulldown { .. }
                    | ScrollState::ScrollingTo { .. }
                    | ScrollState::Tailing { .. }
            );
            if !animation_owns_scroll {
                // Set tail_range based on whether we're at the end
                self.tail_range = at_end && self.auto_tail;

                // Use height_tree to map scroll position to item + offset
                if let Some(ref tree) = self.height_tree {
                    let (item_idx, offset) = tree.find_position(scroll_to);
                    self.first_id = self.range_start + item_idx;
                    // first_scroll is negative when scrolled into the item
                    self.first_scroll = -offset;
                } else {
                    // Fallback to old integer-based calculation
                    self.first_id = ((scroll_to / self.scroll_bar.get_scroll_view_visible())
                        * self.view_window as f64) as usize;
                    self.first_scroll = 0.0;
                }

                // Bar-driven movement doesn't pass through `delta_top_scroll`,
                // so account for it here.
                self.user_scroll_travel -= scroll_to - bar_pos_before;

                // A scroll-bar drag stops every other kind of motion, so a leftover
                // fling, bounce, or OS momentum stream can't resume from wherever
                // the drag lands.
                self.stop_all_scroll_motion();
                self.area.redraw(cx);
            }
        }

        // When selectable, we handle mouse/touch events at PortalList level for cross-item selection.
        // However, we need to pass through events to interactive items (links, buttons, etc.)
        // so they can be clicked. We check if the event point hits any interactive item.
        //
        // Hover events (FingerHoverIn/Out/Over) are ALWAYS passed through so interactive items
        // can properly show/hide their hover states.
        let mut pass_through_to_children = true;

        // Suppress all interaction events to children when:
        // - A committed drag scroll is active (finger/mouse moved past threshold), or
        // - The current gesture started as a tap-to-stop-scroll (user tapped while
        //   a flick animation was in progress).
        // Hover events are not suppressed so widgets can still update their hover state.
        //
        // For down events (MouseDown/TouchStart), we also check whether the scroll
        // is currently animating. This is needed because `suppress_child_events` is
        // set in hit processing which runs *after* child event forwarding.
        // Catch-suppression lives for exactly one gesture: it is armed by a press that
        // stops a moving list and must always end with that press, so reset it on the
        // raw mouse-up rather than relying on a FingerUp hit (which depends on capture
        // state and can be missed, leaving the flag stuck and eating the next click).
        if let Event::MouseUp(e) = event {
            if e.button.is_primary() {
                self.suppress_child_events = false;
            }
        }

        // A live trackpad coast moves the list while `scroll_state` is `Stopped`, so it
        // counts as animating too. A press during any motion — including the pulldown
        // bounce, via `motion_live` — only stops the motion, never reaching a child;
        // the bounce spring itself keeps settling through it.
        let coasting_now = match event {
            Event::MouseDown(e) => self.motion_live(e.time) || self.press_is_catch(e.time),
            Event::MouseMove(e) => self.momentum.is_live(e.time),
            Event::TouchUpdate(e) => self.momentum.is_live(e.time)
                || (e.touches.iter().any(|t| t.state == TouchState::Start) && self.motion_live(e.time)),
            _ => false,
        };
        let is_scroll_animating = matches!(
            self.scroll_state,
            ScrollState::Flick { parked: false, .. }
                | ScrollState::ScrollingTo { .. }
                | ScrollState::Tailing { .. }
        ) || coasting_now;
        if self.suppress_child_events || is_scroll_animating {
            match event {
                // Suppress in-progress interactions so children don't react to
                // a gesture that the list is handling as part of a "scroll" action.
                Event::MouseDown(_) | Event::MouseMove(_) => {
                    pass_through_to_children = false;
                }
                // Don't suppress touch events if a touch-stop occurred (finger was released).
                // Without this, a child widget in this list that captured `FingerDown`
                // (e.g. a button that has been pressed/hovered) will never see the FingerUp,
                // meaning it'll get stuck in that old pressed/hovered state.
                Event::TouchUpdate(e) => {
                    let has_release = e
                        .touches
                        .iter()
                        .any(|t| matches!(t.state, TouchState::Stop | TouchState::Cancel));
                    if !has_release {
                        pass_through_to_children = false;
                    }
                }
                // Note: MouseUp should pass through just like "touch stop" (finger releases) above.
                _ => {}
            }
        }

        // The selectable logic can only further restrict pass-through, never override
        // the drag-scroll suppression above.
        if self.selectable && pass_through_to_children {
            match event {
                // Always pass hover events through for proper hover state management
                Event::MouseMove(_) => {
                    // MouseMove generates hover events - always pass through
                    pass_through_to_children = true;
                }
                // For click/drag events, only pass through if over an interactive item
                Event::MouseDown(e) => {
                    pass_through_to_children =
                        !self.is_selecting && self.point_hits_interactive_item(cx, e.abs);
                }
                Event::MouseUp(e) => {
                    pass_through_to_children =
                        !self.is_selecting && self.point_hits_interactive_item(cx, e.abs);
                }
                Event::TouchUpdate(e) => {
                    if self.is_selecting {
                        pass_through_to_children = false;
                    } else if let Some(t) = e.touches.first() {
                        pass_through_to_children = self.point_hits_interactive_item(cx, t.abs);
                    }
                }
                _ => {}
            }
        }

        // A pointer move only matters to items when the pointer is over the
        // list, or just left it (so the last hovered item still sees its
        // hover-out). One rect test here guards the entire item subtree
        // from high-rate mouse-move fan-out — but ONLY while no button is
        // held: with a button down a captured child may be mid-drag, and
        // its FingerMoves must keep flowing wherever the pointer (or a
        // scrub pin's virtual abs) goes. Gating those dropped every move
        // once a drag left the list rect — the "scrubbing goes lossy when
        // the pointer leaves the panel" bug.
        if let Event::MouseMove(e) = event {
            let inside = self.area.is_valid(cx) && self.area.clipped_rect(cx).contains(e.abs);
            if !inside
                && !self.pointer_was_inside
                && cx.fingers.first_mouse_button.is_none()
            {
                pass_through_to_children = false;
            }
            self.pointer_was_inside = inside;
        }

        // An item's list that can't scroll leaves a scroll to this one when it can take it.
        let is_scroll_container = matches!(event, Event::Scroll(_))
            && self.is_scrollable()
            && matches!(event.hits(cx, self.area), Hit::FingerScroll(_));
        let container_axes = match self.vec_index {
            Vec2Index::X => [is_scroll_container, is_scroll_container && self.use_vertical_finger_scroll],
            Vec2Index::Y => [false, is_scroll_container],
        };
        // Parked items left the viewport without seeing their hover-outs or finger-ups,
        // so we clear their hovers the same way closing an overlay does.
        for parked in self.parked_items.iter_mut().filter(|parked| parked.needs_clear_hover) {
            parked.needs_clear_hover = false;
            let Some(item) = self.items.get_mut(&parked.item_id) else { continue };
            let item_uid = item.widget.widget_uid();
            parked.frame_gate.deliver_event(cx, &Event::ClearHover, false, |cx| {
                cx.group_widget_actions(uid, item_uid, |cx| {
                    item.widget.handle_event(cx, &Event::ClearHover, scope);
                });
            });
        }
        cx.begin_scroll_container(container_axes);
        if pass_through_to_children {
            // Iterate in visual order (by item_id) for deterministic event handling.
            // Walk the live ids themselves rather than everything between the smallest and
            // largest one, which can be far apart with a long skipped range between them.
            let mut item_ids = std::mem::take(&mut self.event_item_ids);
            item_ids.clear();
            item_ids.extend(self.items.keys().copied());
            item_ids.sort_unstable();
            // Hidden views still get finger-ups, long presses and drops, but parked items can't,
            // since a texture-cached subtree's areas stay valid at their old spot.
            let is_pointer_event = event.requires_visibility()
                || matches!(event, Event::MouseUp(_) | Event::LongPress(_) | Event::Drag(_) | Event::Drop(_));
            let is_next_frame = matches!(event, Event::NextFrame(_));
            for &item_id in &item_ids {
                let Some(item) = self.items.get_mut(&item_id) else { continue };
                let item_uid = item.widget.widget_uid();
                let mut deliver = |cx: &mut Cx| cx.group_widget_actions(uid, item_uid, |cx| {
                    item.widget.handle_event(cx, event, scope);
                });
                match self.parked_items.binary_search_by_key(&item_id, |parked| parked.item_id) {
                    Ok(_) if is_pointer_event => {}
                    Ok(index) => {
                        let frame_gate = &mut self.parked_items[index].frame_gate;
                        frame_gate.deliver_event(cx, event, false, deliver);
                        // Off screen, an animation would just redraw the whole list every frame,
                        // so it waits until the item is drawn again, which gets it a catch-up frame.
                        if is_next_frame {
                            frame_gate.withhold_frames();
                        }
                    }
                    Err(_) => deliver(cx),
                }
            }
            self.event_item_ids = item_ids;
        }
        cx.end_scroll_container(container_axes);

        // Handle auto-scroll during selection
        if let Some(mut scroll_state) = self.select_scroll_state.take() {
            if scroll_state.next_frame.is_event(event).is_some() {
                let rect = self.area.rect(cx);
                let vi = self.vec_index;
                let scroll_margin = 20.0;

                let top_edge = rect.pos.index(vi);
                let bottom_edge = rect.pos.index(vi) + rect.size.index(vi);
                let mouse_pos = scroll_state.last_abs.index(vi);

                if mouse_pos < top_edge + scroll_margin {
                    // Mouse above viewport - scroll up (only if not already at top).
                    // Selection auto-scroll clips at the edges instead of stretching
                    // the rubber band: nothing would spring a selection's stretch back.
                    if self.first_id > self.range_start || self.first_scroll < 0.0 {
                        let distance = (top_edge + scroll_margin - mouse_pos).max(1.0);
                        let scroll_speed = (5.0 + distance * 0.5).clamp(5.0, 50.0);
                        self.delta_top_scroll(cx, scroll_speed, true, false, 0.0, false, true);
                        self.area.redraw(cx);
                    }
                } else if mouse_pos > bottom_edge - scroll_margin {
                    // Mouse below viewport - scroll down (only if not already at end)
                    if !self.at_end {
                        let distance = (mouse_pos - (bottom_edge - scroll_margin)).max(1.0);
                        let scroll_speed = -(5.0 + distance * 0.5).clamp(5.0, 50.0);
                        self.delta_top_scroll(cx, scroll_speed, true, false, 0.0, false, true);
                        self.area.redraw(cx);
                    }
                }
                // Always request next frame while selecting
                scroll_state.next_frame = cx.new_next_frame();
            }
            // Keep scroll state alive while is_selecting is true
            self.select_scroll_state = Some(scroll_state);
        }

        match &mut self.scroll_state {
            ScrollState::ScrollingTo {
                target_id,
                delta,
                next_frame,
                top_offset,
                to_end,
            } => {
                if next_frame.is_event(event).is_some() {
                    // Copy values out of the borrow so we can call &self methods.
                    let target_id = *target_id;
                    let delta_val = *delta;
                    let top_offset = *top_offset;
                    let to_end = *to_end;

                    // Going to the end lines up the bottom of the list with the bottom of the viewport.
                    let (aligned_id, goal) = if to_end {
                        (self.range_end, self.viewport_size(cx))
                    } else {
                        (target_id, top_offset.max(0.0))
                    };
                    let step = match self.item_top_from_height_tree(aligned_id) {
                        // An empty list has nowhere to scroll, so stop instead of stepping forever.
                        _ if self.range_start >= self.range_end => None,
                        // Each frame, head for the goal from whichever side the target is on,
                        // since items can turn out taller or shorter than estimated once drawn.
                        Some(aligned_top) => smooth_scroll_step(
                            aligned_top,
                            goal,
                            delta_val.abs(),
                            self.first_id == self.range_start && self.first_scroll >= self.resting_gap,
                            self.at_end,
                        ),
                        // With no heights to go by, scrolling down stops once it hits the end.
                        None if delta_val < 0.0 && self.at_end && target_id > self.first_id => None,
                        None => {
                            // If first_id has scrolled past target_id, snap it back so the
                            // item gets drawn.
                            let distance_to_target = target_id as isize - self.first_id as isize;
                            if distance_to_target.signum() == delta_val.signum() as isize {
                                self.first_id = target_id;
                            }
                            Some(delta_val)
                        }
                    };

                    if let Some(step) = step {
                        if let ScrollState::ScrollingTo { next_frame, .. } = &mut self.scroll_state
                        {
                            *next_frame = cx.new_next_frame();
                        }
                        self.delta_top_scroll(cx, step, true, false, 0.0, false, false);
                        self.area.redraw(cx);
                    } else {
                        self.was_scrolling = false;
                        self.scroll_state = ScrollState::Stopped;
                        // With `auto_tail`, a list that ended up at its end follows its end again,
                        // even if the scroll was headed for an earlier item. If a scroll to the end
                        // or the last item didn't get the list there yet, the next draw checks again.
                        if self.at_end && self.auto_tail {
                            self.tail_range = true;
                        } else if to_end || target_id + 1 >= self.range_end {
                            self.detect_tail_in_draw = true;
                        }
                        cx.widget_action(uid, PortalListAction::SmoothScrollReached);
                    }
                }
            }
            ScrollState::Flick { fling, next_frame, .. } => {
                if let Some(ne) = next_frame.is_event(event) {
                    // A fling keeps moving after the finger lifts, so it keeps the display fast too.
                    cx.boost_frame_rate();
                    // The scroll animation lives in `scroll_motion::Fling`, shared with
                    // ScrollBar. Both the touch-drag flick and the trackpad deceleration tail
                    // self-decay; they differ only in decay rate and edge behavior.
                    match fling.step(ne.time) {
                        None => {
                            // First fling frame: time baseline established, no movement yet.
                            *next_frame = cx.new_next_frame();
                        }
                        Some(displacement) => {
                            let min_velocity =
                                self.flick_scroll_minimum * PER_FRAME_TO_PER_SECOND;
                            if fling.is_active(min_velocity) {
                                *next_frame = cx.new_next_frame();
                                // A touch flick may overscroll into the pulldown bounce; a trackpad
                                // tail clips at the edges like a wheel.
                                let ov = fling.allows_overscroll();
                                let fling_velocity = fling.velocity;
                                let before = (self.first_id, self.first_scroll);
                                self.delta_top_scroll(cx, displacement, !ov, ov, fling_velocity, true, false);
                                let moved = (self.first_id, self.first_scroll) != before;
                                if let ScrollState::Flick { parked, .. } =
                                    &mut self.scroll_state
                                {
                                    if displacement != 0.0 && !moved {
                                        // Pinned at a non-bouncing edge: park the fling.
                                        // It keeps decaying silently and presses are
                                        // ordinary clicks, but if content grows past the
                                        // edge (e.g. pagination prepending items), the
                                        // next step moves the list again and the flick
                                        // continues naturally.
                                        if !*parked {
                                            *parked = true;
                                            self.was_scrolling = false;
                                        }
                                    } else {
                                        if *parked && moved {
                                            *parked = false;
                                        }
                                        self.area.redraw(cx);
                                    }
                                } else {
                                    // The delta handed the motion to the pulldown bounce.
                                    self.area.redraw(cx);
                                }
                            } else {
                                self.was_scrolling = false;
                                self.momentum = MomentumStream::Idle;
                                self.scroll_state = ScrollState::Stopped;
                            }
                        }
                    }
                }
            }
            ScrollState::Pulldown { next_frame, x0, v0, clock, at_start, touch } => {
                if let Some(ne) = next_frame.is_event(event) {
                    // The rubber-band bounce, seeded with the velocity that remained
                    // when the edge was reached: iOS's spring for a finger on the
                    // screen, Chrome's macOS curve for trackpad (see `scroll_motion`).
                    // The bounce may never travel farther than the drag stretch can
                    // reach, however fast the fling that hit the edge was: the seed
                    // velocity is softened against the headroom (huge flicks compress,
                    // gentle ones keep their feel), and the clamp below is a backstop.
                    let max_overscroll =
                        self.area.rect(cx).size.index(self.vec_index) * RUBBER_BAND_TOUCH_RANGE;
                    if clock.not_started() {
                        *v0 = soften_bounce_velocity(*v0, *x0, max_overscroll, *touch);
                    }
                    let t = clock.advance(ne.time);
                    let (x, past_peak) = rubber_band_bounce(*x0, *v0, t, *touch);
                    let x = x.min(max_overscroll);
                    // The overshoot ramps up from zero first, so only settle once the
                    // spring is past its peak and back near the edge.
                    let settled = x <= 0.5 && (past_peak || (*v0 <= 0.0 && *x0 <= 0.5));
                    let at_start_edge = *at_start;
                    if settled {
                        if at_start_edge {
                            self.first_scroll = self.resting_gap;
                            // If the items all fit, the pull may have moved the end out of view.
                            self.detect_tail_in_draw = true;
                        }
                        self.bounce_overshoot = 0.0;
                        self.stretching = false;
                        self.was_scrolling = false;
                        self.scroll_state = ScrollState::Stopped;
                    } else {
                        if at_start_edge {
                            self.first_scroll = self.resting_gap + x.max(0.0);
                        } else {
                            self.bounce_overshoot = x.max(0.0);
                        }
                        *next_frame = cx.new_next_frame();
                    }
                    self.area.redraw(cx);
                }
            }
            ScrollState::Tailing {
                next_frame,
                velocity,
            } => {
                if next_frame.is_event(event).is_some() {
                    if self.tail_adjustment_needed > 0.5 || velocity.abs() > 0.5 {
                        // Spring-damper animation for smooth, natural-feeling scroll
                        // This creates momentum that absorbs rapid content additions gracefully

                        // Spring constant - how strongly we're pulled toward target
                        // Higher = faster response, lower = more gradual
                        let spring_k = self.smooth_tail_speed * 0.15;

                        // Damping ratio - prevents oscillation
                        // 1.0 = critically damped (no overshoot), <1 = underdamped (bouncy)
                        let damping = 0.85;

                        // Calculate spring force toward target
                        let spring_force = self.tail_adjustment_needed * spring_k;

                        // Apply spring force to velocity, then apply damping
                        *velocity = (*velocity + spring_force) * damping;

                        // Clamp velocity to reasonable bounds
                        let max_velocity = 60.0; // pixels per frame
                        *velocity = velocity.clamp(0.0, max_velocity);

                        // Apply velocity to scroll position
                        let step = *velocity;
                        if step > 0.1 {
                            self.first_scroll -= step;
                            self.tail_adjustment_needed =
                                (self.tail_adjustment_needed - step).max(0.0);
                        }

                        // Continue animation if still moving or not at target
                        if self.tail_adjustment_needed > 0.5 || velocity.abs() > 0.5 {
                            *next_frame = cx.new_next_frame();
                        } else {
                            self.tail_adjustment_needed = 0.0;
                            *velocity = 0.0;
                            self.scroll_state = ScrollState::Stopped;
                        }
                        self.area.redraw(cx);
                    } else {
                        self.tail_adjustment_needed = 0.0;
                        self.scroll_state = ScrollState::Stopped;
                    }
                }
            }
            _ => (),
        }

        let vi = self.vec_index;
        let is_scroll = matches!(event, Event::Scroll(_));
        if self.scroll_bar.is_area_captured(cx) {
            self.scroll_state = ScrollState::Stopped;
        }

        if !self.scroll_bar.is_area_captured(cx) || is_scroll {
            let hit = event.hits_with_capture_overload(cx, self.area, self.capture_overload);
            if let Event::Scroll(e) = event {
                // The innermost scrollable under the pointer takes the whole gesture, even
                // at its limits, so no ancestor ever moves along with it.
                let is_over = matches!(hit, Hit::FingerScroll(_));
                // With nothing to scroll, it still takes it (to rubber-band and count travel),
                // unless a scrollable around it can.
                let is_candidate = is_over && (self.is_scrollable() || !cx.is_inside_scroll_container(vi));
                let is_owner = cx.is_scroll_owner(e, self.area, vi, is_candidate);
                let mut delta = if is_owner { -e.scroll.index(vi) } else { 0.0 };
                // Only a list that can scroll takes vertical scrolls sideways,
                // so a horizontal list that fits leaves them to whatever's around it.
                let is_vertical_owner = self.use_vertical_finger_scroll
                    && vi == Vec2Index::X
                    && cx.is_scroll_owner(e, self.area, Vec2Index::Y, is_over && self.is_scrollable());
                if is_vertical_owner {
                    delta -= e.scroll.y;
                }
                if is_owner || is_vertical_owner || (is_over && e.phase == ScrollPhase::Touched) {
                    self.handle_scroll(cx, e, delta);
                }
            }
            match hit {
                Hit::KeyDown(ke) => {
                    // Keyboard navigation instantly stops every kind of scroll
                    // motion and owns the viewport from a resting state.
                    if matches!(
                        ke.key_code,
                        KeyCode::Home
                            | KeyCode::End
                            | KeyCode::PageUp
                            | KeyCode::PageDown
                            | KeyCode::ArrowUp
                            | KeyCode::ArrowDown
                    ) {
                        self.stop_all_scroll_motion();
                    }
                    match ke.key_code {
                    KeyCode::Home => {
                        self.first_id = 0;
                        self.first_scroll = 0.0;
                        self.tail_range = false;
                        self.update_scroll_bar(cx);
                        self.area.redraw(cx);
                    }
                    KeyCode::End => {
                        self.first_id = self.range_end.max(1) - 1;
                        self.first_scroll = 0.0;
                        if self.auto_tail {
                            self.tail_range = true;
                        }
                        self.update_scroll_bar(cx);
                        self.area.redraw(cx);
                    }
                    KeyCode::PageUp => {
                        self.first_id = self.first_id.max(self.view_window) - self.view_window;
                        self.first_scroll = 0.0;
                        self.tail_range = false;
                        self.update_scroll_bar(cx);
                        self.area.redraw(cx);
                    }
                    KeyCode::PageDown => {
                        self.first_id += self.view_window;
                        self.first_scroll = 0.0;
                        if self.first_id >= self.range_end.max(1) {
                            self.first_id = self.range_end.max(1) - 1;
                        }
                        self.detect_tail_in_draw = true;
                        self.update_scroll_bar(cx);
                        self.area.redraw(cx);
                    }
                    KeyCode::ArrowDown => {
                        self.first_id = self.next_drawn_after(self.first_id);
                        if self.first_id >= self.range_end.max(1) {
                            self.first_id = self.range_end.max(1) - 1;
                        }
                        self.detect_tail_in_draw = true;
                        self.first_scroll = 0.0;
                        self.update_scroll_bar(cx);
                        self.area.redraw(cx);
                    }
                    KeyCode::ArrowUp => {
                        if self.first_id > 0 {
                            self.first_id = self.prev_drawn_before(self.first_id);
                            self.first_scroll = 0.0;
                            self.area.redraw(cx);
                            self.tail_range = false;
                            self.update_scroll_bar(cx);
                        }
                    }
                    KeyCode::KeyA => {
                        if self.selectable && ke.modifiers.is_primary() {
                            self.select_all_visible(cx);
                            let selection_rect = self.selection_clipboard_rect(cx);
                            cx.show_clipboard_actions(true, selection_rect, cx.keyboard_shift);
                        }
                    }
                    _ => (),
                    }
                }
                // While we hold a press, we also get every other finger that lands, wherever it lands, so we leave those be.
                Hit::FingerDown(fe) if cx.fingers.find_digit_for_captured_area(self.area).is_some_and(|digit| digit != fe.digit_id) => {}
                Hit::FingerDown(fe) => {
                    // A touch waits until it's a tap, so a drag that scrolls us keeps the keyboard up.
                    if self.grab_key_focus && !fe.device.is_touch() {
                        cx.set_key_focus(self.area);
                    }
                    // A press that doesn't end up moving us off the end shouldn't stop
                    // tailing, so let the next draw re-arm it like the scroll paths do.
                    self.tail_range = false;
                    self.detect_tail_in_draw = true;
                    self.was_scrolling = match &self.scroll_state {
                        ScrollState::Drag { samples, .. } => samples.len() > 1,
                        // A press while anything moves the list (a coast, active finger
                        // scrolling, the bounce) or whose own touch just stopped motion
                        // is a stop, not a click. The bounce spring itself keeps settling.
                        _ => self.motion_live(fe.time) || self.press_is_catch(fe.time),
                    };
                    // Stopping us is part of scrolling, so it keeps the keyboard up like our drags do.
                    if self.was_scrolling && !self.hide_keyboard_on_scroll {
                        cx.fingers.mark_press_as_keeping_key_focus(fe.digit_id);
                    }
                    // One press consumes the catch; later presses are ordinary clicks.
                    self.touch_caught_motion_at = None;

                    // If the list was animating (flick, pulldown, etc.) when the user
                    // tapped/clicked, suppress forwarding this entire gesture to children.
                    // The tap should only stop the scroll, not activate a child widget.
                    // If the list was NOT scrolling, clear any previous suppression.
                    self.suppress_child_events = self.was_scrolling;

                    // A press stops an active momentum fling or pulldown bounce, the "press to
                    // catch the scroll" behavior that iOS, Android, and macOS all have. It runs
                    // before the selection and drag branches below so it works even when the
                    // list is `selectable`: on a selectable list a tap on text takes the
                    // selection branch, which would otherwise leave the fling running. `Drag`
                    // below still supersedes `Stopped` for drag-scroll, and `suppress_child_events`
                    // (set above from `was_scrolling`) keeps this press from also activating a child.
                    // A press kills the momentum stream outright, so a still-live trackpad
                    // stream (e.g. a mouse click during a trackpad coast) can't restart
                    // motion. A pulldown bounce is left running: stopping it would freeze
                    // the list with an open gap at the top, and it settles on its own.
                    self.momentum = MomentumStream::Idle;
                    if let ScrollState::Flick { fling, parked, .. } = &self.scroll_state {
                        // A quick re-flick adds the caught speed back.
                        self.caught_fling = (!parked).then(|| fling.caught_at(fe.time));
                        self.scroll_state = ScrollState::Stopped;
                    }

                    // Handle selection when selectable, but not if clicking on interactive items
                    let on_interactive = self.point_hits_interactive_item(cx, fe.abs);
                    if self.selectable && fe.is_primary_hit() && !on_interactive {
                        let hit = self.hit_test_selection(cx, fe.abs);
                        if let Some((item_id, char_idx)) = hit {
                            cx.set_key_focus(self.area);
                            if fe.device.is_touch() {
                                cx.hide_clipboard_actions();
                            }
                            self.selection_anchor = Some((item_id, char_idx));
                            self.selection_cursor = Some((item_id, char_idx));
                            self.is_selecting = true;
                            self.select_scroll_state = Some(SelectScrollState {
                                next_frame: cx.new_next_frame(),
                                last_abs: fe.abs,
                            });
                            self.update_item_selections(cx);
                        }
                    } else if self.drag_scrolling && fe.is_primary_hit()
                        && (!fe.device.is_mouse() || cx.fingers.can_mouse_drag_scroll())
                        && cx.is_scrolling_allowed_within(&self.area)
                        && self.is_drag_scroll_allowed(cx, fe.digit_id)
                    {
                        // Always enter drag state to enable drag-to-scroll even over
                        // interactive widgets (buttons, links, etc.). The drag threshold
                        // prevents micro-scrolling during taps/clicks, and child widgets
                        // use `was_tap()` to distinguish taps from drags on FingerUp.
                        self.scroll_state = ScrollState::Drag {
                            samples: vec![ScrollSample {
                                abs: fe.abs.index(vi),
                                time: fe.time,
                            }],
                            // When on interactive items, require a drag threshold before
                            // committing to scroll (for both touch and mouse).
                            // For non-interactive areas, commit immediately since
                            // there's no ambiguity.
                            committed: !on_interactive,
                            has_traveled: false,
                        };
                    }
                }
                Hit::FingerMove(e) => {
                    // Handle selection when selecting
                    if self.is_selecting {
                        cx.set_cursor(MouseCursor::Text);

                        // Update last_abs for auto-scroll
                        if let Some(state) = &mut self.select_scroll_state {
                            state.last_abs = e.abs;
                        }

                        // Update cursor position
                        let hit = self.hit_test_selection(cx, e.abs);
                        if let Some((item_id, char_idx)) = hit {
                            self.selection_cursor = Some((item_id, char_idx));
                            self.update_item_selections(cx);
                        }
                    } else {
                        // Only update cursor for mouse — skip the expensive
                        // interactive-widget hit test for touch events entirely.
                        if !e.device.is_touch() && !self.point_hits_interactive_item(cx, e.abs) {
                            cx.set_cursor(MouseCursor::Default);
                        }
                        // A list that only rubber-bands yields its drag to a scrollable around it.
                        if matches!(self.scroll_state, ScrollState::Drag { .. })
                            && !cx.is_scroll_drag_owner(e.digit_id, vi, self.area)
                        {
                            self.scroll_state = ScrollState::Stopped;
                        } else if let ScrollState::Drag {
                            samples,
                            committed,
                            has_traveled,
                        } = &mut self.scroll_state
                        {
                            let travel = e.abs - e.abs_start;
                            // A drag we share with a scroller along the other axis keeps to the way it started out.
                            match cx.lock_scroll_drag(e.digit_id, travel) {
                                None => return,
                                Some(direction) if !direction.allows(vi) => {
                                    self.scroll_state = ScrollState::Stopped;
                                    return;
                                }
                                Some(_) => {}
                            }
                            let new_abs = e.abs.index(vi);
                            let old_sample = *samples.last().unwrap();
                            push_sample(samples, new_abs, e.time);
                            if self.caught_fling.is_some_and(|caught| caught.is_stopped(samples)) {
                                self.caught_fling = None;
                            }
                            // It's a scroll once it goes the tap distance along our axis, in a direction
                            // `take_over_press` lets us take, so a sloppy tap on an item still clicks it.
                            *has_traveled |= travel.index(vi).abs() >= TAP_COUNT_DISTANCE
                                && ScrollDirection::from_travel(travel).is_some_and(|direction| direction.allows(vi));

                            // Check if the drag threshold has been exceeded.
                            if !*committed {
                                if *has_traveled {
                                    *committed = true;
                                    self.suppress_child_events = true;
                                    // It's a drag now, not a tap on an item, so the item gets a sweep instead,
                                    // and the press only keeps the key focus if we mark it again.
                                    cx.take_over_press(e.digit_id, vi, self.area, travel);
                                } else {
                                    // Still under threshold, so don't apply the scroll delta yet.
                                    return;
                                }
                            }
                            if *has_traveled && !self.hide_keyboard_on_scroll {
                                cx.fingers.mark_press_as_keeping_key_focus(e.digit_id);
                            }

                            // Android keeps sending moves for a still finger.
                            if new_abs != old_sample.abs {
                                // A draw before the drag got going may have found us still at the end, so moving away
                                // from it stops following it, and a later draw that finds us there follows it again.
                                if new_abs > old_sample.abs {
                                    self.tail_range = false;
                                }
                                self.detect_tail_in_draw = true;
                                self.delta_top_scroll(cx, new_abs - old_sample.abs, false, false, 0.0, true, true);
                                self.area.redraw(cx);
                            }
                        }
                    }
                }
                Hit::FingerUp(fe) if fe.is_primary_hit() => {
                    // A tap that only stopped us is part of scrolling, so it leaves the key focus be.
                    if self.grab_key_focus && fe.device.is_touch() && fe.is_over && fe.was_tap()
                        && !self.was_scrolling
                        && !cx.fingers.is_press_keeping_key_focus(fe.digit_id)
                    {
                        cx.set_key_focus(self.area);
                    }
                    if fe.is_sweep {
                        self.stop_all_scroll_motion();
                        self.is_selecting = false;
                        self.select_scroll_state = None;
                        self.suppress_child_events = false;
                        if self.first_id == self.range_start {
                            self.first_scroll = self.first_scroll.min(self.resting_gap);
                        }
                        self.area.redraw(cx);
                        return;
                    }
                    // The press's release settles the fate of any fling it caught:
                    // only a quick re-flick below adds it back.
                    // A tap or a slow lift discards it — a catch stays a stop.
                    let caught_fling = self.caught_fling.take();

                    // End selection if we were selecting
                    if self.is_selecting {
                        self.is_selecting = false;
                        self.select_scroll_state = None;
                    }

                    if self.selectable && fe.device.is_touch() {
                        let has_selection = self.has_selection();
                        if has_selection {
                            let selection_rect = self.selection_clipboard_rect(cx);
                            cx.show_clipboard_actions(true, selection_rect, cx.keyboard_shift);
                        } else {
                            cx.hide_clipboard_actions();
                        }
                    }

                    // Always clear touch drag scrolling active flag on finger up.
                    self.suppress_child_events = false;
                    // The fingers are off the screen, so no stretch is being held
                    // (mirrors the trackpad ScrollPhase::Ended clear); the Pulldown
                    // seeds below own any remaining overscroll from here.
                    self.stretching = false;

                    if let ScrollState::Drag {
                        samples, committed, ..
                    } = &mut self.scroll_state
                    {
                        // If the drag was never committed (finger didn't move past
                        // threshold), just stop — this was a tap, not a scroll.
                        if !*committed {
                            self.was_scrolling = false;
                            self.scroll_state = ScrollState::Stopped;
                        } else {
                            // Estimate the release velocity (pixels/second) like a native
                            // VelocityTracker (see `scroll_motion`): oldest→newest of the last
                            // ~4 finger positions. `abs` is the finger position along the scroll
                            // axis in the same pixel units as `first_scroll`, so this is
                            // directly a scroll velocity.
                            let (release_velocity, total_delta) =
                                estimate_release_velocity(samples);
                            // Cap to a sane maximum flick speed (px/s). `flick_scroll_maximum`
                            // is a per-frame value; ×60 converts it to per-second.
                            let max_velocity = self.flick_scroll_maximum * PER_FRAME_TO_PER_SECOND;
                            let release_velocity = if rested_before_release(samples, fe.time) {
                                0.0
                            } else {
                                release_velocity.clamp(-max_velocity, max_velocity)
                            };
                            // Minimum release speed (px/s) below which a lift is treated as a stop,
                            // not a fling. `flick_scroll_minimum` is per-frame; ×60 → per-second.
                            let min_velocity = self.flick_scroll_minimum * PER_FRAME_TO_PER_SECOND;
                            if self.bounce_at_start && self.is_past_start() {
                                self.scroll_state = ScrollState::Pulldown {
                                    next_frame: cx.new_next_frame(),
                                    x0: self.first_scroll - self.resting_gap,
                                    v0: release_velocity,
                                    clock: FrameClock::default(),
                                    at_start: true,
                                    touch: true,
                                };
                            } else if self.bounce_at_end && self.bounce_overshoot > 0.0 {
                                // The lift velocity carries into the bounce here too:
                                // positive into the overscroll, so a flick released
                                // mid-stretch springs farther before returning.
                                self.scroll_state = ScrollState::Pulldown {
                                    next_frame: cx.new_next_frame(),
                                    x0: self.bounce_overshoot,
                                    v0: -release_velocity,
                                    clock: FrameClock::default(),
                                    at_start: false,
                                    touch: true,
                                };
                            } else if total_delta.abs() > FLING_MIN_TOTAL_DELTA
                                && release_velocity.abs() > min_velocity
                            {
                                self.scroll_state = ScrollState::Flick {
                                    fling: Fling::new_boosted(
                                        release_velocity, caught_fling, fe.time, max_velocity, self.fling_decel,
                                    ),
                                    next_frame: cx.new_next_frame(),
                                    parked: false,
                                };
                            } else {
                                self.was_scrolling = false;
                                self.scroll_state = ScrollState::Stopped;
                            }
                        }
                    }
                }
                Hit::FingerHoverIn(fhe) | Hit::FingerHoverOver(fhe) if self.selectable => {
                    // Only set Text cursor if not over an interactive item
                    // (interactive items like links will set their own cursor, e.g., Hand)
                    if !self.point_hits_interactive_item(cx, fhe.abs) {
                        cx.set_cursor(MouseCursor::Text);
                    }
                }
                Hit::KeyFocus(_) => {}
                Hit::KeyFocusLost(_) => {
                    // Clear selection when losing focus (if selectable)
                    if self.selectable && self.has_selection() {
                        self.clear_selection(cx);
                    }
                }
                Hit::TextCopy(tc) => {
                    // Handle copy when selectable
                    if self.selectable && self.has_selection() {
                        let text = self.get_selected_text();
                        if !text.is_empty() {
                            *tc.response.borrow_mut() = Some(text);
                        }
                    }
                }
                Hit::TextCut(tc) => {
                    // Non-editable text: treat cut as copy.
                    if self.selectable && self.has_selection() {
                        let text = self.get_selected_text();
                        if !text.is_empty() {
                            *tc.response.borrow_mut() = Some(text);
                        }
                    }
                }
                _ => (),
            }
        }
    }

    fn draw_walk(&mut self, cx: &mut Cx2d, _scope: &mut Scope, walk: Walk) -> DrawStep {
        if self.draw_state.begin(cx, ListDrawState::Begin) {
            self.begin(cx, walk);
            return DrawStep::make_step();
        }
        if self.draw_state.get().is_some() {
            self.end(cx);
            self.draw_state.end();
        }
        DrawStep::done()
    }
}

impl PortalListRef {
    /// See [`PortalList::set_skipped_ranges()`].
    pub fn set_skipped_ranges(&self, ranges: &[Range<usize>]) {
        if let Some(mut inner) = self.borrow_mut() {
            inner.set_skipped_ranges(ranges);
        }
    }

    /// Sets the first item to be shown and its scroll offset.
    pub fn set_first_id_and_scroll(&self, id: usize, s: f64) {
        if let Some(mut inner) = self.borrow_mut() {
            inner.set_first_id_and_scroll(id, s);
        }
    }

    /// Stops any fling or smooth scroll, e.g., before jumping somewhere with `set_first_id_and_scroll()`.
    pub fn stop_scrolling(&self) {
        if let Some(mut inner) = self.borrow_mut() {
            inner.stop_all_scroll_motion();
        }
    }

    /// See [`PortalList::set_first_id_and_scroll_in_place()`].
    pub fn set_first_id_and_scroll_in_place(&self, first_id: usize, first_scroll: f64) {
        if let Some(mut inner) = self.borrow_mut() {
            inner.set_first_id_and_scroll_in_place(first_id, first_scroll);
        }
    }

    /// Sets the first item to be shown by this PortalList to the item with the given `id`.
    pub fn set_first_id(&self, id: usize) {
        if let Some(mut inner) = self.borrow_mut() {
            inner.first_id = id;
            // The list was repositioned by code; announce the edges again.
            inner.forget_reached_edges();
        }
    }

    /// Returns the ID of the item currently shown as the first item in this PortalList.
    pub fn first_id(&self) -> usize {
        if let Some(inner) = self.borrow() {
            inner.first_id
        } else {
            0
        }
    }

    /// Enables whether the PortalList auto-tracks the last item in the list.
    pub fn set_tail_range(&self, tail_range: bool) {
        if let Some(mut inner) = self.borrow_mut() {
            inner.tail_range = tail_range;
        }
    }

    /// See [`PortalList::set_flow`].
    pub fn set_flow(&self, cx: &mut Cx, flow: Flow) {
        if let Some(mut inner) = self.borrow_mut() {
            inner.set_flow(cx, flow);
        }
    }

    /// See [`PortalList::is_at_end()`].
    pub fn is_at_end(&self) -> bool {
        let Some(inner) = self.borrow() else {
            return false;
        };
        inner.is_at_end()
    }

    /// See [`PortalList::distance_to_end()`].
    pub fn distance_to_end(&self, cx: &Cx) -> Option<f64> {
        self.borrow()?.distance_to_end(cx)
    }

    /// See [`PortalList::item_start()`].
    pub fn item_start(&self, item_id: usize) -> Option<f64> {
        self.borrow()?.item_start(item_id)
    }

    /// See [`PortalList::visible_items()`].
    pub fn visible_items(&self) -> usize {
        let Some(inner) = self.borrow() else { return 0 };
        inner.visible_items()
    }

    /// Returns whether this PortalList was scrolling when the most recent finger hit occurred.
    pub fn was_scrolling(&self) -> bool {
        self.borrow().is_some_and(|inner| inner.was_scrolling)
    }

    /// Returns whether the given `actions` contain an action indicating that this PortalList
    /// was scrolled. Emitted only when the list opts in via `emit_scroll_actions`.
    pub fn scrolled(&self, actions: &Actions) -> bool {
        actions
            .filter_widget_actions(self.widget_uid())
            .any(|item| matches!(item.cast(), PortalListAction::Scroll))
    }

    /// Returns whether the given `actions` say the start of this PortalList's range just
    /// came into view (see [`PortalListAction::ReachedStart`]).
    pub fn reached_start(&self, actions: &Actions) -> bool {
        actions
            .filter_widget_actions(self.widget_uid())
            .any(|item| matches!(item.cast(), PortalListAction::ReachedStart))
    }

    /// Returns whether the given `actions` say the end of this PortalList's range just
    /// came into view (see [`PortalListAction::ReachedEnd`]).
    pub fn reached_end(&self, actions: &Actions) -> bool {
        actions
            .filter_widget_actions(self.widget_uid())
            .any(|item| matches!(item.cast(), PortalListAction::ReachedEnd))
    }

    /// Returns the current scroll offset of this PortalList.
    pub fn scroll_position(&self) -> f64 {
        let Some(inner) = self.borrow() else {
            return 0.0;
        };
        inner.first_scroll
    }

    /// Returns the running total of all user-driven scrolling of this list, in pixels.
    ///
    /// This sums every scroll delta the *user* requested: wheel and trackpad
    /// deltas (including OS momentum), touch drags, scroll-bar drags, and
    /// selection auto-scroll. A positive delta moves the view towards the start
    /// of the range (revealing lower-index items), a negative one towards the
    /// end. A delta absorbed at a clamped edge still counts. Movement the list
    /// performs on its own (smooth scrolling, fling coasting, bounce-back,
    /// tail-following) is excluded.
    ///
    /// Sample it at two points in time and subtract to learn whether the user
    /// scrolled the list in between, and in which direction, even while the
    /// list is also moving programmatically. Unlike comparing [`Self::first_id()`],
    /// this is unaffected by items being inserted or removed, since it measures
    /// movement rather than position.
    pub fn user_scroll_travel(&self) -> f64 {
        let Some(inner) = self.borrow() else {
            return 0.0;
        };
        inner.user_scroll_travel
    }

    /// Returns a compact debug line with the current animated scroll state.
    pub fn debug_scroll_state_line(&self) -> String {
        let Some(inner) = self.borrow() else {
            return "state=detached".to_string();
        };

        let mut state = "Stopped";
        let mut delta = 0.0;
        let mut velocity = 0.0;
        let mut target_id: Option<usize> = None;
        let mut drag_samples = 0usize;

        match &inner.scroll_state {
            ScrollState::Stopped => {}
            ScrollState::Drag { samples, .. } => {
                state = "Drag";
                drag_samples = samples.len();
            }
            ScrollState::Flick { fling, .. } => {
                state = "Flick";
                delta = fling.velocity;
            }
            ScrollState::Pulldown { .. } => {
                state = "Pulldown";
            }
            ScrollState::ScrollingTo {
                target_id: tid,
                delta: d,
                ..
            } => {
                state = "ScrollingTo";
                target_id = Some(*tid);
                delta = *d;
            }
            ScrollState::Tailing { velocity: v, .. } => {
                state = "Tailing";
                velocity = *v;
            }
        }

        let bar_pos = inner.scroll_bar.get_scroll_pos();
        let bar_total = inner.scroll_bar.get_scroll_view_total();
        let bar_visible = inner.scroll_bar.get_scroll_view_visible();

        format!(
            "state={} first_id={} first_scroll={:.2} delta={:.2} velocity={:.2} target={:?} drag_samples={} tail_range={} tail_adjust={:.2} at_end={} not_fill={} auto_tail={} smooth_tail={} select_auto={} was_scrolling={} detect_tail={} bar={:.2}/{:.2} vis={:.2}",
            state,
            inner.first_id,
            inner.first_scroll,
            delta,
            velocity,
            target_id,
            drag_samples,
            inner.tail_range,
            inner.tail_adjustment_needed,
            inner.at_end,
            inner.not_filling_viewport,
            inner.auto_tail,
            inner.smooth_tail,
            inner.select_scroll_state.is_some(),
            inner.was_scrolling,
            inner.detect_tail_in_draw,
            bar_pos,
            bar_total,
            bar_visible
        )
    }

    /// See [`PortalList::item()`].
    pub fn item(&self, cx: &mut Cx, entry_id: usize, template: LiveId) -> WidgetRef {
        if let Some(mut inner) = self.borrow_mut() {
            inner.item(cx, entry_id, template)
        } else {
            WidgetRef::empty()
        }
    }

    /// See [`PortalList::item_with_existed()`].
    pub fn item_with_existed(
        &self,
        cx: &mut Cx,
        entry_id: usize,
        template: LiveId,
    ) -> (WidgetRef, bool) {
        if let Some(mut inner) = self.borrow_mut() {
            inner.item_with_existed(cx, entry_id, template)
        } else {
            (WidgetRef::empty(), false)
        }
    }

    /// See [`PortalList::get_item()`].
    pub fn get_item(&self, entry_id: usize) -> Option<(LiveId, WidgetRef)> {
        let Some(inner) = self.borrow() else {
            return None;
        };
        inner.get_item(entry_id)
    }

    pub fn position_of_item(&self, cx: &Cx, entry_id: usize) -> Option<f64> {
        let Some(inner) = self.borrow() else {
            return None;
        };
        inner.position_of_item(cx, entry_id)
    }

    /// See [`PortalList::drawn_slot()`].
    pub fn drawn_slot(&self, item_id: usize) -> Option<DrawnSlot> {
        self.borrow()?.drawn_slot(item_id)
    }

    pub fn items_with_actions(&self, actions: &Actions) -> ItemsWithActions {
        let mut set = Vec::new();
        self.items_with_actions_vec(actions, &mut set);
        set
    }

    fn items_with_actions_vec(&self, actions: &Actions, set: &mut ItemsWithActions) {
        let uid = self.widget_uid();
        if let Some(inner) = self.borrow() {
            for action in actions {
                if let Some(action) = action.as_widget_action() {
                    if let Some(group) = &action.group {
                        if group.group_uid == uid {
                            for (item_id, item) in inner.items.iter() {
                                if group.item_uid == item.widget.widget_uid() {
                                    set.push((*item_id, item.widget.clone()));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    pub fn any_items_with_actions(&self, actions: &Actions) -> bool {
        let uid = self.widget_uid();
        for action in actions {
            if let Some(action) = action.as_widget_action() {
                if let Some(group) = &action.group {
                    if group.group_uid == uid {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Initiates a smooth scrolling animation to the specified target item.
    ///
    /// See [`PortalList::smooth_scroll_to()`] for full documentation.
    pub fn smooth_scroll_to(
        &self,
        cx: &mut Cx,
        target_id: usize,
        speed: f64,
        max_items_to_show: Option<usize>,
        top_offset: f64,
    ) {
        let Some(mut inner) = self.borrow_mut() else {
            return;
        };
        inner.smooth_scroll_to(cx, target_id, speed, max_items_to_show, top_offset);
    }

    /// Returns the ID of the item that is currently being smoothly scrolled to, if any.
    pub fn is_smooth_scrolling(&self) -> Option<usize> {
        let Some(inner) = self.borrow() else {
            return None;
        };
        if let ScrollState::ScrollingTo { target_id, .. } = inner.scroll_state {
            Some(target_id)
        } else {
            None
        }
    }

    /// Returns whether the given `actions` contain an action indicating that this PortalList completed
    /// a smooth scroll, reaching the target.
    pub fn smooth_scroll_reached(&self, actions: &Actions) -> bool {
        actions
            .filter_widget_actions(self.widget_uid())
            .any(|item| matches!(item.cast(), PortalListAction::SmoothScrollReached))
    }

    /// Trigger a scrolling animation to the end of the list.
    pub fn smooth_scroll_to_end(&self, cx: &mut Cx, speed: f64, max_items_to_show: Option<usize>) {
        let Some(mut inner) = self.borrow_mut() else {
            return;
        };
        inner.smooth_scroll_to_end(cx, speed, max_items_to_show);
    }

    /// Immediately jumps to the end of the list without animation.
    pub fn scroll_to_end(&self, cx: &mut Cx) {
        let Some(mut inner) = self.borrow_mut() else {
            return;
        };
        if inner.range_end > 0 {
            inner.first_id = inner.range_end - 1;
            inner.first_scroll = 0.0;
            inner.area.redraw(cx);
        }
    }

    /// Returns whether this PortalList is currently filling the viewport.
    pub fn is_filling_viewport(&self) -> bool {
        let Some(inner) = self.borrow() else {
            return false;
        };
        inner.is_filling_viewport()
    }

    /// It indicates if we have items not displayed towards the end of the list (below).
    pub fn further_items_bellow_exist(&self) -> bool {
        let Some(inner) = self.borrow() else {
            return false;
        };
        !(inner.at_end || inner.not_filling_viewport)
    }
}

type ItemsWithActions = Vec<(usize, WidgetRef)>;

impl PortalListSet {
    pub fn set_first_id(&self, id: usize) {
        for list in self.iter() {
            list.set_first_id(id);
        }
    }

    pub fn items_with_actions(&self, actions: &Actions) -> ItemsWithActions {
        let mut set = Vec::new();
        for list in self.iter() {
            list.items_with_actions_vec(actions, &mut set);
        }
        set
    }
}

#[cfg(test)]
mod height_tree_tests {
    use super::{ranges_minus, SkippedRanges, HeightTree};

    /// Checks every prefix sum against a plain vector of the same heights.
    fn assert_matches(tree: &HeightTree, heights: &[f64]) {
        let mut sum = 0.0;
        for (i, h) in heights.iter().enumerate() {
            sum += h;
            assert!((tree.prefix_sum(i) - sum).abs() < 1e-6, "prefix_sum({i}) = {} != {sum}", tree.prefix_sum(i));
            assert!((tree.point_query(i) - h).abs() < 1e-6, "point_query({i})");
        }
        assert!((tree.total() - sum).abs() < 1e-6, "total {} != {sum}", tree.total());
    }

    #[test]
    fn forgetting_a_height_goes_back_to_the_default() {
        let mut tree = HeightTree::new(4, 20.0);
        tree.update(1, 50.0);
        tree.forget(1);
        assert_matches(&tree, &[20.0; 4]);
        // ...and from then on, item 1 changes along with the default height.
        tree.update_default_height(30.0);
        assert_matches(&tree, &[30.0; 4]);
    }

    #[test]
    fn drawing_jumps_over_whole_skipped_ranges() {
        // Ranges can touch, and empty ones don't count.
        let skipped = SkippedRanges(vec![2..4, 4..6, 8..8, 9..12]);
        assert_eq!([0, 1, 6, 7, 8, 12].map(|id| skipped.next_unskipped_after(id)), [1, 6, 7, 8, 12, 13]);
        assert_eq!([1, 2, 6, 9, 12, 13].map(|id| skipped.prev_unskipped_before(id)), [0, 1, 1, 8, 8, 12]);
        // If every item above is skipped, going up stops at the very first item.
        let skipped = SkippedRanges(vec![0..3, 5..6]);
        assert_eq!([3, 6].map(|id| skipped.prev_unskipped_before(id)), [0, 4]);
    }

    #[test]
    fn skipped_items_take_up_no_space() {
        let mut tree = HeightTree::new(8, 20.0);
        tree.update(2, 50.0);
        tree.update(5, 40.0);
        let mut skipped = SkippedRanges::default();
        skipped.set(&[1..3, 5..7], 0, Some(&mut tree));
        assert_matches(&tree, &[20.0, 0.0, 0.0, 20.0, 20.0, 0.0, 0.0, 20.0]);
        // When item 2 stops being skipped, it goes back to the default height, not its old 50...
        skipped.set(&[1..2, 4..7], 0, Some(&mut tree));
        assert_matches(&tree, &[20.0, 0.0, 20.0, 20.0, 0.0, 0.0, 0.0, 20.0]);
        // ...and then changes along with the default height, while skipped items stay at zero.
        tree.update_default_height(30.0);
        assert_matches(&tree, &[30.0, 0.0, 30.0, 30.0, 0.0, 0.0, 0.0, 30.0]);
        // The tree's first item can be a later one in the list.
        let mut tree = HeightTree::new(4, 20.0);
        SkippedRanges::default().set(&[1..3, 5..9], 2, Some(&mut tree));
        assert_matches(&tree, &[0.0, 20.0, 20.0, 0.0]);
    }

    #[test]
    fn skipped_items_stay_skipped_as_the_tree_grows_or_shrinks() {
        // Ranges can be set before the tree has their items.
        // Those items take up no space once the tree grows to include them.
        let mut skipped = SkippedRanges::default();
        skipped.set(&[1..2, 3..6], 0, None);
        let mut tree = HeightTree::new(0, 20.0);
        skipped.resize_tree(&mut tree, 0, 4);
        assert_matches(&tree, &[20.0, 0.0, 20.0, 0.0]);
        skipped.resize_tree(&mut tree, 0, 8);
        assert_matches(&tree, &[20.0, 0.0, 20.0, 0.0, 0.0, 0.0, 20.0, 20.0]);
        // Shrinking starts the tree over, but what's skipped stays skipped...
        tree.update(2, 50.0);
        skipped.resize_tree(&mut tree, 0, 5);
        assert_matches(&tree, &[20.0, 0.0, 20.0, 0.0, 0.0]);
        // ...and those items still go back to the default height when they stop being skipped.
        skipped.set(&[0..1, 4..5], 0, Some(&mut tree));
        assert_matches(&tree, &[0.0, 20.0, 20.0, 20.0, 0.0]);
    }

    #[test]
    fn editing_heights_in_place_gives_each_one_and_sums_them_back_up() {
        let heights: Vec<f64> = (0..37).map(|i| (i * 7 % 13) as f64 * 10.0).collect();
        let mut tree = HeightTree::new(heights.len(), 20.0);
        for (i, &height) in heights.iter().enumerate() {
            tree.update(i, height);
        }
        tree.edit_heights(|seen, _| assert!(seen.iter().zip(&heights).all(|(a, b)| (a - b).abs() < 1e-6)));
        assert_matches(&tree, &heights);
        // Starting over puts every item at the default height before `edit` changes any.
        tree.reset(5, |seen, measured| {
            assert!(seen.iter().all(|&height| height == 20.0) && !measured.contains(&true));
            seen[1] = 0.0;
            measured[1] = true;
        });
        assert_matches(&tree, &[20.0, 0.0, 20.0, 20.0, 20.0]);
        HeightTree::new(0, 20.0).edit_heights(|seen, measured| assert!(seen.is_empty() && measured.is_empty()));
    }

    #[test]
    fn moving_lots_of_skipped_ranges_rebuilds_the_tree_the_same() {
        // Like items getting added before every skipped range, which moves them all.
        let mut heights = vec![20.0; 64];
        let mut tree = HeightTree::new(64, 20.0);
        for i in (0..64).step_by(5) {
            heights[i] = 30.0 + i as f64;
            tree.update(i, heights[i]);
        }
        let old_ranges: Vec<_> = (0..60).step_by(10).map(|start| start + 1..start + 4).collect();
        let mut skipped = SkippedRanges::default();
        skipped.set(&old_ranges, 0, Some(&mut tree));
        for range in &old_ranges {
            heights[range.clone()].fill(0.0);
        }
        assert_matches(&tree, &heights);
        let new_ranges: Vec<_> = old_ranges.iter().map(|range| range.start + 3..range.end + 3).collect();
        skipped.set(&new_ranges, 0, Some(&mut tree));
        // Items that aren't skipped anymore go back to the default height, like when they change one at a time.
        for range in ranges_minus(&old_ranges, &new_ranges) {
            heights[range].fill(20.0);
        }
        for range in &new_ranges {
            heights[range.clone()].fill(0.0);
        }
        assert_matches(&tree, &heights);
        tree.update_default_height(40.0);
        let unmeasured = |i: usize| !i.is_multiple_of(5) && !new_ranges.iter().any(|range| range.contains(&i));
        for (_, height) in heights.iter_mut().enumerate().filter(|&(i, _)| unmeasured(i)) {
            *height = 40.0;
        }
        assert_matches(&tree, &heights);
        // A small change updates just those items, the same way.
        skipped.set(&new_ranges[..new_ranges.len() - 1], 0, Some(&mut tree));
        heights[new_ranges[new_ranges.len() - 1].clone()].fill(40.0);
        assert_matches(&tree, &heights);
    }

    #[test]
    fn ranges_minus_cuts_out_overlaps() {
        assert_eq!(ranges_minus(&[0..10, 12..14], &[2..4, 6..7, 13..20]), vec![0..2, 4..6, 7..10, 12..13]);
        assert_eq!(ranges_minus(&[0..3, 5..8, 10..12], &[2..6, 11..20]), vec![0..2, 6..8, 10..11]);
        assert!(ranges_minus(&[3..5, 6..7], &[0..10, 11..12]).is_empty());
        assert_eq!(ranges_minus(&[3..5, 6..7], &[]), vec![3..5, 6..7]);
    }

    /// Growing the tree must keep every height measured before the growth.
    #[test]
    fn resize_keeps_measured_heights() {
        for (old_size, new_size) in [(50, 100), (20, 70), (100, 150), (127, 128), (5, 8), (5, 6), (9, 10), (1, 2), (3, 1000)] {
            let mut tree = HeightTree::new(old_size, 80.0);
            let mut heights = vec![80.0; old_size];
            for i in (0..old_size).step_by(3) {
                heights[i] = 20.0 + i as f64;
                assert!(tree.update(i, heights[i]));
            }
            tree.resize(new_size);
            heights.resize(new_size, 80.0);
            assert_matches(&tree, &heights);

            // Measuring after the growth still lands on the right item.
            let i = new_size - 1;
            heights[i] = 200.0;
            tree.update(i, 200.0);
            assert_matches(&tree, &heights);
            assert_eq!(tree.find_position(heights[..i].iter().sum::<f64>() + 1.0).0, i);
        }
    }

    #[test]
    fn resize_shrink_rebuilds_with_the_default() {
        let mut tree = HeightTree::new(10, 30.0);
        tree.update(2, 100.0);
        tree.resize(4);
        assert_matches(&tree, &[30.0; 4]);
    }
}

#[cfg(test)]
mod smooth_scroll_tests {
    use super::{smooth_scroll_step, SMOOTH_SCROLL_TOLERANCE};

    /// Returns the target's top at the start and after each frame of a smooth scroll from `top` to `goal`.
    fn tops(mut top: f64, goal: f64, speed: f64) -> Vec<f64> {
        let mut tops = vec![top];
        while let Some(step) = smooth_scroll_step(top, goal, speed, false, false) {
            assert!(step.abs() <= speed);
            top += step;
            tops.push(top);
            assert!(tops.len() < 1000, "never got from {} to {goal}", tops[0]);
        }
        tops
    }

    #[test]
    fn a_smooth_scroll_lands_right_on_its_goal() {
        // Targets start below their goal (scrolling down the list) or above it (scrolling up).
        for (start, goal, speed) in [
            (1234.5, 10.0, 50.0),
            (60.25, 10.0, 50.0),
            (-987.3, 10.0, 50.0),
            (-3.0, 0.0, 90.0),
            (77.7, 33.3, 13.0),
        ] {
            let tops = tops(start, goal, speed);
            let last = *tops.last().unwrap();
            assert!((last - goal).abs() < 1e-9, "{start} -> {goal} stopped at {last}");
            // It never goes past the goal, so it never has to come back.
            assert!(
                tops.iter().all(|&top| (top - goal) * (start - goal) >= -1e-9),
                "{start} -> {goal} went past it: {tops:?}"
            );
            assert_eq!(tops.len() - 1, ((start - goal).abs() / speed).ceil() as usize);
        }
    }

    #[test]
    fn a_target_already_there_needs_no_scrolling() {
        assert_eq!(smooth_scroll_step(10.0, 10.0, 50.0, false, false), None);
        let close = 10.0 - SMOOTH_SCROLL_TOLERANCE / 2.0;
        assert_eq!(smooth_scroll_step(close, 10.0, 50.0, false, false), None);
        // A top that's only off by float drift (from adding up heights) counts as there too.
        assert_eq!(smooth_scroll_step(9.999999999999986, 10.0, 50.0, false, false), None);
    }

    #[test]
    fn a_target_past_its_goal_comes_back() {
        // E.g., the items scrolled over turned out shorter or taller than estimated.
        assert_eq!(smooth_scroll_step(-20.0, 10.0, 50.0, false, false), Some(30.0));
        assert_eq!(smooth_scroll_step(45.5, 10.0, 50.0, false, false), Some(-35.5));
    }

    #[test]
    fn the_ends_of_the_list_stop_it_short() {
        // At the end, a target near the bottom of the list can't come up any further...
        assert_eq!(smooth_scroll_step(300.0, 10.0, 50.0, false, true), None);
        // ...but the list can still move away from the end.
        assert_eq!(smooth_scroll_step(-300.0, 10.0, 50.0, false, true), Some(50.0));
        // Same at the start, for a target near the top of the list.
        assert_eq!(smooth_scroll_step(4.0, 10.0, 50.0, true, false), None);
        assert_eq!(smooth_scroll_step(300.0, 10.0, 50.0, true, false), Some(-50.0));
    }
}
