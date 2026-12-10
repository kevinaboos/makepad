use crate::{event::{TouchPoint, TouchState}, makepad_draw::*, scroll_bar::*};

script_mod! {
    use mod.prelude.widgets_internal.*

    mod.widgets.ScrollBarsBase = #(ScrollBars::script_component(vm))

    mod.widgets.ScrollBarsTabs = mod.widgets.ScrollBarsBase {
        show_scroll_x: true
        show_scroll_y: true
        scroll_bar_x: mod.widgets.ScrollBarTabs {}
        scroll_bar_y: mod.widgets.ScrollBarTabs {}
    }

    mod.widgets.ScrollBars = set_type_default() do mod.widgets.ScrollBarsBase {
        show_scroll_x: true
        show_scroll_y: true
        scroll_bar_x: mod.widgets.ScrollBar {}
        scroll_bar_y: mod.widgets.ScrollBar {}
    }
}

#[derive(Script, ScriptHook)]
pub struct ScrollBars {
    #[live]
    show_scroll_x: bool,
    #[live]
    show_scroll_y: bool,
    #[live(false)]
    ignore_scroll_input: bool,
    /// Whether to draw the bars just outside of the view's right and bottom edges, instead of on top
    /// of its content. They take up no layout space, so the view needs empty space around it for them.
    #[live(false)]
    bars_outside_view: bool,
    #[live]
    scroll_bar_x: ScrollBar,
    #[live]
    scroll_bar_y: ScrollBar,
    #[rust]
    nav_scroll_index: Option<NavScrollIndex>,
    #[rust]
    scroll: Vec2d,
    #[rust]
    area: Area,
    /// The size of the content, for bars that are waiting for the view's turtle to end.
    #[rust]
    pending_outside_view_total: Option<Vec2d>,
}

pub enum ScrollBarsAction {
    ScrollX(f64),
    ScrollY(f64),
    None,
}

impl ScrollBars {
    pub fn set_scroll_x(&mut self, _cx: &mut Cx, value: f64) {
        self.scroll.x = value;
    }

    pub fn set_scroll_y(&mut self, _cx: &mut Cx, value: f64) {
        self.scroll.y = value;
    }

    pub fn get_scroll_pos(&self) -> Vec2d {
        self.scroll
    }

    /// The scroll position without any rubber-band stretch past either end, like `set_scroll_pos` takes.
    pub fn get_unstretched_scroll_pos(&self) -> Vec2d {
        dvec2(self.scroll_bar_x.get_scroll_pos(), self.scroll_bar_y.get_scroll_pos())
    }

    /// The furthest that `set_scroll_pos` can scroll the view, as of its last draw.
    pub fn get_max_scroll_pos(&self) -> Vec2d {
        let max = |is_shown: bool, bar: &ScrollBar| if is_shown {
            (bar.get_scroll_view_total() - bar.get_scroll_view_visible()).max(0.0)
        } else {
            0.0
        };
        dvec2(max(self.show_scroll_x, &self.scroll_bar_x), max(self.show_scroll_y, &self.scroll_bar_y))
    }

    /// Whether a shown bar scrolls its view when a finger or the mouse drags the content.
    pub fn has_drag_scrolling(&self) -> bool {
        (self.show_scroll_x && self.scroll_bar_x.drag_scrolling())
            || (self.show_scroll_y && self.scroll_bar_y.drag_scrolling())
    }

    pub fn handle_event(
        &mut self,
        cx: &mut Cx,
        event: &Event,
        scope: &mut Scope,
    ) -> Vec<ScrollBarsAction> {
        let mut actions = Vec::new();
        self.handle_main_event(cx, event, scope, &mut actions);
        self.handle_scroll_event(cx, event, scope, &mut actions);
        actions
    }

    pub fn handle_main_event(
        &mut self,
        cx: &mut Cx,
        event: &Event,
        _scope: &mut Scope,
        actions: &mut Vec<ScrollBarsAction>,
    ) {
        if let Event::Trigger(te) = event {
            if let Some(triggers) = te.triggers.get(&self.area) {
                if let Some(trigger) = triggers.iter().find(|t| t.id == live_id!(scroll_focus_nav))
                {
                    let self_rect = self.area.rect(cx);
                    self.scroll_into_view(
                        cx,
                        trigger
                            .from
                            .rect(cx)
                            .translate(-self_rect.pos + self.scroll)
                            .add_margin(dvec2(5.0, 5.0)),
                    );
                }
            }
        }

        // A press that something outside us already holds (like an overlay drawn over us) is never ours to join.
        if self.has_drag_scrolling() {
            match event {
                Event::MouseDown(e) if !e.handled.get().is_empty() => {
                    cx.fingers.mark_press_as_held_outside(live_id!(mouse).into(), self.area);
                }
                Event::TouchUpdate(e) => {
                    for touch in e.touches.iter().filter(|t| t.state == TouchState::Start && !t.handled.get().is_empty()) {
                        cx.fingers.mark_press_as_held_outside(live_id_num!(touch, touch.uid).into(), self.area);
                    }
                }
                _ => {}
            }
        }

        if self.show_scroll_x {
            let mut ret_x = None;
            self.scroll_bar_x
                .handle_event_with(cx, event, &mut |_cx, action| match action {
                    ScrollBarAction::Scroll { scroll_pos, .. } => {
                        ret_x = Some(scroll_pos);
                        actions.push(ScrollBarsAction::ScrollX(scroll_pos))
                    }
                    _ => (),
                });
            if let Some(x) = ret_x {
                self.scroll.x = x;
                self.redraw(cx);
            }
        }
        if self.show_scroll_y {
            let mut ret_y = None;
            self.scroll_bar_y
                .handle_event_with(cx, event, &mut |_cx, action| match action {
                    ScrollBarAction::Scroll { scroll_pos, .. } => {
                        ret_y = Some(scroll_pos);
                        actions.push(ScrollBarsAction::ScrollY(scroll_pos))
                    }
                    _ => (),
                });
            if let Some(y) = ret_y {
                self.scroll.y = y;
                self.redraw(cx);
            }
        }
    }

    /// The axes (x, y) these bars could take `event` along, if it's a scroll
    /// (see [`Cx::begin_scroll_container`]).
    pub fn scroll_container_axes(&self, cx: &mut Cx, event: &Event) -> [bool; 2] {
        let Event::Scroll(e) = event else {
            return [false; 2];
        };
        let mut axes = [false; 2];
        if self.ignore_scroll_input {
            return axes;
        }
        let bars = [(self.show_scroll_x, &self.scroll_bar_x), (self.show_scroll_y, &self.scroll_bar_y)];
        for (is_shown, bar) in bars {
            if is_shown {
                let [x, y] = bar.scroll_container_axes(cx, e, self.area);
                axes = [axes[0] || x, axes[1] || y];
            }
        }
        axes
    }

    pub fn handle_scroll_event(
        &mut self,
        cx: &mut Cx,
        event: &Event,
        _scope: &mut Scope,
        actions: &mut Vec<ScrollBarsAction>,
    ) {
        if !self.ignore_scroll_input {
            if self.show_scroll_x {
                let mut ret_x = None;
                self.scroll_bar_x
                    .handle_scroll_event(cx, event, self.area, &mut |_cx, action| match action {
                        ScrollBarAction::Scroll { scroll_pos, .. } => {
                            ret_x = Some(scroll_pos);
                            actions.push(ScrollBarsAction::ScrollX(scroll_pos))
                        }
                        _ => (),
                    });
                if let Some(x) = ret_x {
                    self.scroll.x = x;
                    self.redraw(cx);
                }
            }
            if self.show_scroll_y {
                let mut ret_y = None;
                self.scroll_bar_y
                    .handle_scroll_event(cx, event, self.area, &mut |_cx, action| match action {
                        ScrollBarAction::Scroll { scroll_pos, .. } => {
                            ret_y = Some(scroll_pos);
                            actions.push(ScrollBarsAction::ScrollY(scroll_pos))
                        }
                        _ => (),
                    });
                if let Some(y) = ret_y {
                    self.scroll.y = y;
                    self.redraw(cx);
                }
            }
        }
    }

    /// Stop an in-progress momentum fling on either bar when a press lands inside the
    /// scrollable content, the "press to catch the scroll" behavior that iOS, Android, and
    /// macOS all have. It applies on any tap, click, or touch, independent of `drag_scrolling`
    /// or finger count. Returns `true` if a fling was caught, in which case the containing view
    /// treats the press as consumed and does not forward it to children, so catching a runaway
    /// scroll never also activates a widget under the finger.
    ///
    /// It tests the raw press event against the content rect rather than `event.hits`, so it
    /// fires even when a child would otherwise capture the press, and it must run before the
    /// view dispatches the event to its children.
    pub fn catch_fling_on_press(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let area_rect = self.area.rect(cx);
        let is_press = |t: &TouchPoint| t.state == TouchState::Start && area_rect.contains(t.abs);
        // The press time also gates the coast check below, so a momentum stream that
        // silently stopped reaching this view can't leave it eating presses.
        let press_time = match event {
            Event::MouseDown(e) if area_rect.contains(e.abs) => e.time,
            Event::TouchUpdate(e) if e.touches.iter().any(is_press) => e.time,
            _ => return false,
        };
        // Use `|` so both bars' catch markers are consumed by this one press.
        let is_x_caught = self.show_scroll_x
            && (self.scroll_bar_x.take_press_catch(press_time) | self.scroll_bar_x.is_motion_live(press_time));
        let is_y_caught = self.show_scroll_y
            && (self.scroll_bar_y.take_press_catch(press_time) | self.scroll_bar_y.is_motion_live(press_time));
        if !is_x_caught && !is_y_caught {
            return false;
        }
        // Stop both axes: a single press catches a 2D fling on both bars. The press
        // is consumed in every motion case, even ones with nothing to stop (the
        // bounce spring keeps settling on its own).
        if self.show_scroll_x {
            self.scroll_bar_x.stop_fling(press_time);
        }
        if self.show_scroll_y {
            self.scroll_bar_y.stop_fling(press_time);
        }
        // Stopping a scroll is part of scrolling, so it keeps the keyboard up like a drag of ours would.
        if (is_x_caught && !self.scroll_bar_x.hide_keyboard_on_scroll)
            || (is_y_caught && !self.scroll_bar_y.hide_keyboard_on_scroll)
        {
            match event {
                Event::MouseDown(_) => cx.fingers.mark_press_as_keeping_key_focus(live_id!(mouse).into()),
                Event::TouchUpdate(e) => {
                    for touch in e.touches.iter().filter(|t| is_press(t)) {
                        cx.fingers.mark_press_as_keeping_key_focus(live_id_num!(touch, touch.uid).into());
                    }
                }
                _ => {}
            }
        }
        true
    }

    /// See [`ScrollBar::stop_motion`].
    pub fn stop_motion(&mut self) {
        self.scroll_bar_x.stop_motion();
        self.scroll_bar_y.stop_motion();
    }

    pub fn set_scroll_pos(&mut self, cx: &mut Cx, pos: Vec2d) -> bool {
        //let view_area = Area::DrawList(DrawListArea{draw_list_id:draw_list_id, redraw_id:cx.redraw_id});
        let mut changed = false;
        if self.show_scroll_x {
            if self.scroll_bar_x.set_scroll_pos(cx, pos.x) {
                changed = true;
            }
            let scroll_pos = self.scroll_bar_x.get_scroll_pos();
            self.set_scroll_x(cx, scroll_pos);
        }
        if self.show_scroll_y {
            if self.scroll_bar_y.set_scroll_pos(cx, pos.y) {
                changed = true;
            }
            let scroll_pos = self.scroll_bar_y.get_scroll_pos();
            self.set_scroll_y(cx, scroll_pos);
        }
        changed
    }

    pub fn set_scroll_pos_no_clip(&mut self, cx: &mut Cx, pos: Vec2d) -> bool {
        let mut changed = false;
        if self.show_scroll_x {
            if self.scroll_bar_x.set_scroll_pos_no_clip(cx, pos.x) {
                changed = true;
            }
            self.set_scroll_x(cx, pos.x);
        }
        if self.show_scroll_y {
            if self.scroll_bar_y.set_scroll_pos_no_clip(cx, pos.y) {
                changed = true;
            }
            self.set_scroll_y(cx, pos.y);
        }
        changed
    }

    pub fn get_scroll_view_total(&mut self) -> Vec2d {
        Vec2d {
            x: if self.show_scroll_x {
                self.scroll_bar_x.get_scroll_view_total()
            } else {
                0.
            },
            y: if self.show_scroll_y {
                self.scroll_bar_y.get_scroll_view_total()
            } else {
                0.
            },
        }
    }

    pub fn get_scroll_view_visible(&mut self) -> Vec2d {
        Vec2d {
            x: if self.show_scroll_x {
                self.scroll_bar_x.get_scroll_view_visible()
            } else {
                0.
            },
            y: if self.show_scroll_y {
                self.scroll_bar_y.get_scroll_view_visible()
            } else {
                0.
            },
        }
    }

    pub fn get_viewport_rect(&mut self, _cx: &mut Cx) -> Rect {
        let pos = self.get_scroll_pos();
        let size = self.get_scroll_view_visible();
        Rect { pos, size }
    }

    pub fn scroll_into_view(&mut self, cx: &mut Cx, rect: Rect) {
        if self.show_scroll_x {
            self.scroll_bar_x
                .scroll_into_view(cx, rect.pos.x, rect.size.x, true);
        }
        if self.show_scroll_y {
            self.scroll_bar_y
                .scroll_into_view(cx, rect.pos.y, rect.size.y, true);
        }
    }

    pub fn scroll_into_view_no_smooth(&mut self, cx: &mut Cx, rect: Rect) {
        if self.show_scroll_x {
            self.scroll_bar_x
                .scroll_into_view(cx, rect.pos.x, rect.size.x, false);
        }
        if self.show_scroll_y {
            self.scroll_bar_y
                .scroll_into_view(cx, rect.pos.y, rect.size.y, false);
        }
    }

    pub fn scroll_into_view_abs(&mut self, cx: &mut Cx, rect: Rect) {
        let self_rect = self.area.rect(cx);
        if self.show_scroll_x {
            self.scroll_bar_x
                .scroll_into_view(cx, rect.pos.x - self_rect.pos.x, rect.size.x, true);
        }
        if self.show_scroll_y {
            self.scroll_bar_y
                .scroll_into_view(cx, rect.pos.y - self_rect.pos.y, rect.size.y, true);
        }
    }

    pub fn set_scroll_target(&mut self, cx: &mut Cx, pos: Vec2d) {
        if self.show_scroll_x {
            self.scroll_bar_x.set_scroll_target(cx, pos.x);
        }
        if self.show_scroll_y {
            self.scroll_bar_y.set_scroll_target(cx, pos.y);
        }
    }

    /// See [`ScrollBar::smooth_scroll_to`].
    pub fn smooth_scroll_to(&mut self, cx: &mut Cx, pos: Vec2d) {
        if self.show_scroll_x {
            self.scroll_bar_x.smooth_scroll_to(cx, pos.x);
        }
        if self.show_scroll_y {
            self.scroll_bar_y.smooth_scroll_to(cx, pos.y);
        }
    }

    // all in one scrollbar api

    pub fn begin(&mut self, cx: &mut Cx2d, walk: Walk, layout: Layout) {
        cx.begin_turtle(walk, layout.with_scroll(self.scroll));
        self.begin_nav_area(cx);
    }

    pub fn end(&mut self, cx: &mut Cx2d) {
        self.draw_scroll_bars(cx);
        // this needs to be a rect_area
        cx.end_turtle_with_area(&mut self.area);
        self.draw_scroll_bars_outside_view(cx);
        self.end_nav_area(cx);
    }

    pub fn end_with_shift(&mut self, cx: &mut Cx2d) {
        self.draw_scroll_bars(cx);
        // this needs to be a rect_area
        cx.end_turtle_with_area(&mut self.area);
        self.draw_scroll_bars_outside_view(cx);
        self.end_nav_area(cx);
    }
    // separate API

    pub fn begin_nav_area(&mut self, cx: &mut Cx2d) {
        self.nav_scroll_index = Some(cx.add_begin_scroll());
    }

    pub fn end_nav_area(&mut self, cx: &mut Cx2d) {
        if !self.area.is_valid(cx) {
            error!("Call set area before end_nav_area");
            return;
        }
        cx.add_end_scroll(self.nav_scroll_index.take().unwrap(), self.area);
    }

    pub fn draw_scroll_bars(&mut self, cx: &mut Cx2d) {
        // The turtle's used size starts at its origin, so it covers the padding before the content,
        // but not the padding after it. We add that, so we can scroll that padding into view too,
        // just like a `Fit` view that isn't limited by its max size includes it.
        let padding = cx.turtle().padding();
        let view_total = cx.turtle().used() + dvec2(padding.right, padding.bottom);
        if self.bars_outside_view {
            self.pending_outside_view_total = Some(view_total);
            return;
        }
        let mut rect_now = cx.turtle().rect();

        // The turtle's rect might be `NaN` if either size dimension is `Fit`,
        // so we look at each dimension's max value to ensure that it can be scrollable.
        if rect_now.size.y.is_nan() {
            rect_now.size.y = cx
                .current_turtle_max_height()
                .map_or(view_total.y, |max| view_total.y.min(max));
        }
        if rect_now.size.x.is_nan() {
            rect_now.size.x = cx
                .current_turtle_max_width()
                .map_or(view_total.x, |max| view_total.x.min(max));
        }

        let track = Rect { pos: Vec2d::default(), size: rect_now.size };
        self.draw_scroll_bars_along(cx, track, rect_now.size, view_total);
    }

    /// Draws the bars of a `bars_outside_view` view, once its turtle has ended and its area is set.
    /// This has to wait until then, since the view's clip would cut off anything drawn outside of it.
    pub fn draw_scroll_bars_outside_view(&mut self, cx: &mut Cx2d) {
        let Some(view_total) = self.pending_outside_view_total.take() else { return };
        let view_rect = self.area.rect(cx);
        let track = Rect {
            // A bar is positioned relative to the unscrolled origin of the turtle it's drawn in, now our parent.
            pos: view_rect.pos - cx.turtle().origin() - cx.turtle().scroll(),
            size: view_rect.size + dvec2(self.scroll_bar_y.bar_size, self.scroll_bar_x.bar_size),
        };
        self.draw_scroll_bars_along(cx, track, view_rect.size, view_total);
    }

    fn draw_scroll_bars_along(&mut self, cx: &mut Cx2d, track: Rect, view_visible: Vec2d, view_total: Vec2d) {
        let laid_out_at = self.get_unstretched_scroll_pos();
        if self.show_scroll_x {
            let scroll_pos = self.scroll_bar_x
                .draw_scroll_bar_along(cx, ScrollAxis::Horizontal, track, view_visible, view_total);
            self.set_scroll_x(cx, scroll_pos);
        }
        if self.show_scroll_y {
            let scroll_pos = self.scroll_bar_y
                .draw_scroll_bar_along(cx, ScrollAxis::Vertical, track, view_visible, view_total);
            self.set_scroll_y(cx, scroll_pos);
        }
        // Content that got shorter (or a view that got bigger) can leave us scrolled past the end. The bars just
        // pulled us back, but only after the content was laid out at the old offset, so we lay it out once more.
        if self.get_unstretched_scroll_pos() != laid_out_at {
            cx.redraw_area_in_draw(self.area);
        }
    }

    pub fn set_area(&mut self, area: Area) {
        self.area = area;
    }

    pub fn area(&self) -> Area {
        self.area
    }

    pub fn redraw(&self, cx: &mut Cx) {
        self.area.redraw(cx);
    }
}

#[cfg(test)]
mod style_reapply_tests {
    use super::*;
    use crate::desktop_style::{install, DesktopStyle, StyleSheet};

    /// Scroll offsets are runtime (`#[rust]`) state on both the bar pair and
    /// each bar; re-walking the template on a style change must not move them.
    #[test]
    fn style_reapply_preserves_scroll_offset() {
        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.with_vm(|vm| {
            crate::script_mod(vm);
            let original = crate::script_eval!(vm, {use mod.widgets.* ScrollBars{}});
            let mut bars = ScrollBars::script_from_value(vm, original);
            vm.with_cx_mut(|cx| {
                assert!(bars.set_scroll_pos_no_clip(cx, dvec2(0.0, 120.0)));
            });
            assert_eq!(bars.get_scroll_pos(), dvec2(0.0, 120.0));
            for (style, dark) in [(DesktopStyle::NextStep, false), (DesktopStyle::Windows, true), (DesktopStyle::Omarchy, false)] {
                install(vm, StyleSheet::load_with_appearance(style, dark));
                vm.with_reload(crate::script_mod);
                bars.script_apply(vm, &Apply::ScriptReapply, &mut Scope::empty(), original);
                assert_eq!(bars.get_scroll_pos(), dvec2(0.0, 120.0), "{}", style.id());
                assert_eq!(bars.scroll_bar_y.get_scroll_pos(), 120.0, "{}", style.id());
                assert_eq!(bars.scroll_bar_x.get_scroll_pos(), 0.0, "{}", style.id());
            }
        });
    }
}
