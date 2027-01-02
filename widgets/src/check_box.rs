use crate::{
    animator::{Animate, Animator, AnimatorAction, AnimatorImpl, Play},
    makepad_derive_widget::*,
    makepad_draw::{text::layouter::LaidoutText, *},
    makepad_script::ScriptFnRef,
    widget::*,
    widget_async::{CxWidgetToScriptCallExt, ScriptAsyncResult},
};

use crate::makepad_draw::DrawSvg;
use std::rc::Rc;

script_mod! {
    use mod.prelude.widgets_internal.*
    use mod.widgets.*

    mod.widgets.CheckBoxBase = #(CheckBox::register_widget(vm))

    mod.widgets.DrawCheckLabel = mod.draw.DrawText{
        /** keyboard-focus mix 0..1 step 0.01 */
        focus: instance(0.0)
        /** pointer-hover mix 0..1 step 0.01 */
        hover: instance(0.0)
        /** pressed mix 0..1 step 0.01 */
        down: instance(0.0)
        /** checked mix 0..1 step 0.01 */
        active: instance(0.0)
        /** disabled mix 0..1 step 0.01 */
        disabled: instance(0.0)

        ink_centered: true

        color: theme.color_label_outer
        color_hover: uniform(theme.color_label_outer_hover)
        color_down: uniform(theme.color_label_outer_down)
        color_focus: uniform(theme.color_label_outer_focus)
        color_active: uniform(theme.color_label_outer_active)
        color_disabled: uniform(theme.color_label_outer_disabled)

        get_color: fn() {
            return self.color
                .mix(self.color_focus, self.focus)
                .mix(self.color_active, self.active)
                .mix(self.color_hover, self.hover)
                .mix(self.color_down, self.down)
                .mix(self.color_disabled, self.disabled)
        }
        text_style: theme.font_regular{
            font_size: theme.font_size_p
        }
    }

    /** The flat checkbox: an inset mark box with a stroked check, plus its label. */
    mod.widgets.CheckBoxFlat = set_type_default() do mod.widgets.CheckBoxBase{
        width: Fit
        height: Fit
        padding: theme.mspace_2
        align: Align{x: 0., y: 0.}

        label_walk: Walk{
            width: Fit
            height: Fit
            margin: theme.mspace_h_1{left: 13.}
        }

        /** The mark box material: an SDF box with a stroked checkmark on top. */
        draw_bg +: {
            /** disabled mix 0..1 step 0.01 */
            disabled: instance(0.0)
            /** pressed mix 0..1 step 0.01 */
            down: instance(0.0)
            /** pointer-hover mix 0..1 step 0.01 */
            hover: instance(0.0)
            /** keyboard-focus mix 0..1 step 0.01 */
            focus: instance(0.0)
            /** checked mix 0..1 step 0.01 */
            active: instance(0.0)
            /** the mark box's offset down from our middle, which lines it up with the label's first line */
            mark_box_offset_y: instance(0.0)

            /** mark box side length in pixels 8..32 step 1 */
            size: uniform(15.0)
            /** bevel border thickness in pixels 0..4 step 0.5 */
            border_size: uniform(theme.beveling)
            /** corner rounding radius, halved for the mark box 0..24 step 0.5 */
            border_radius: uniform(theme.corner_radius)

            color: uniform(theme.color_inset)
            color_hover: uniform(theme.color_inset_hover)
            color_down: uniform(theme.color_inset_down)
            color_active: uniform(theme.color_inset_active)
            color_focus: uniform(theme.color_inset_focus)
            color_disabled: uniform(theme.color_inset_disabled)

            border_color: uniform(theme.color_bevel)
            border_color_hover: uniform(theme.color_bevel_hover)
            border_color_down: uniform(theme.color_bevel_down)
            border_color_active: uniform(theme.color_bevel_active)
            border_color_focus: uniform(theme.color_bevel_focus)
            border_color_disabled: uniform(theme.color_bevel_disabled)

            /** checkmark size as a fraction of the mark box 0..1 step 0.05 */
            mark_size: uniform(0.65)
            /** the check/knob ink, hidden while unchecked */
            mark_color: uniform(theme.color_u_hidden)
            mark_color_hover: uniform(theme.color_u_hidden)
            mark_color_down: uniform(theme.color_u_hidden)
            mark_color_active: uniform(theme.color_mark_active)
            mark_color_active_hover: uniform(theme.color_mark_active_hover)
            mark_color_focus: uniform(theme.color_mark_focus)
            mark_color_disabled: uniform(theme.color_mark_disabled)

            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)

                let sz_px = self.size
                let center_px = vec2(sz_px * 0.5, self.rect_size.y * 0.5 + self.mark_box_offset_y)
                let offset_px = vec2(0., center_px.y - sz_px * 0.5)

                //match self.check_type {
                //    CheckType.Check => {
                        // Draw background box
                        sdf.box(
                            offset_px.x + self.border_size
                            offset_px.y + self.border_size
                            sz_px - self.border_size * 2.
                            sz_px - self.border_size * 2.
                            self.border_radius * /** mark box corner scale 0..1 step 0.05 */ 0.5
                        )

                        let color_fill = self.color
                            .mix(self.color_focus, self.focus)
                            .mix(self.color_active, self.active)
                            .mix(self.color_hover, self.hover)
                            .mix(self.color_down, self.down)
                            .mix(self.color_disabled, self.disabled)

                        let color_stroke = self.border_color
                            .mix(self.border_color_focus, self.focus)
                            .mix(self.border_color_active, self.active)
                            .mix(self.border_color_hover, self.hover)
                            .mix(self.border_color_down, self.down)
                            .mix(self.border_color_disabled, self.disabled)

                        sdf.fill_keep(color_fill)
                        sdf.stroke(color_stroke, self.border_size)

                        // Draw checkmark
                        let mark_padding = /** check inset frac 0.1..0.45 step 0.005 */ 0.275 * self.size
                        sdf.move_to(mark_padding, center_px.y)
                        sdf.line_to(center_px.x, center_px.y + sz_px * 0.5 - mark_padding)
                        sdf.line_to(sz_px - mark_padding, offset_px.y + mark_padding)

                        let mark_color = self.mark_color
                            .mix(self.mark_color_hover, self.hover)
                            .mix(self.mark_color_active, self.active)
                            .mix(self.mark_color_disabled, self.disabled)

                        sdf.stroke(mark_color, self.size * /** check stroke frac 0.02..0.2 step 0.005 */ 0.09)
                //    }

                //    CheckType.None => {
                //        sdf.fill(vec4(0., 0., 0., 0.))
                //    }
                //}
                return sdf.result
            }
        }

        /** The checkbox label ink, state-mixed with the mark box. */
        draw_text: mod.widgets.DrawCheckLabel{}

        icon_walk: Walk{width: 14.0, height: Fit}

        animator: Animator{
            disabled: {
                default: @off
                off: AnimatorState{
                    from: {all: Forward {duration: 0.}}
                    apply: {
                        draw_bg: {disabled: 0.0}
                        draw_text: {disabled: 0.0}
                    }
                }
                on: AnimatorState{
                    from: {all: Forward {duration: 0.2}}
                    apply: {
                        draw_bg: {disabled: 1.0}
                        draw_text: {disabled: 1.0}
                    }
                }
            }
            hover: {
                default: @off
                off: AnimatorState{
                    from: {all: Forward {duration: 0.15}}
                    apply: {
                        draw_bg: {down: snap(0.0), hover: 0.0}
                        draw_text: {down: snap(0.0), hover: 0.0}
                    }
                }
                on: AnimatorState{
                    from: {all: Snap}
                    apply: {
                        draw_bg: {down: snap(0.0), hover: 1.0}
                        draw_text: {down: snap(0.0), hover: 1.0}
                    }
                }
                down: AnimatorState{
                    from: {all: Forward {duration: 0.2}}
                    apply: {
                        draw_bg: {down: snap(1.0), hover: 1.0}
                        draw_text: {down: snap(1.0), hover: 1.0}
                    }
                }
            }
            focus: {
                default: @off
                off: AnimatorState{
                    from: {all: Snap}
                    apply: {
                        draw_bg: {focus: 0.0}
                        draw_text: {focus: 0.0}
                    }
                }
                on: AnimatorState{
                    from: {all: Snap}
                    apply: {
                        draw_bg: {focus: 1.0}
                        draw_text: {focus: 1.0}
                    }
                }
            }
            active: {
                default: @off
                off: AnimatorState{
                    from: {all: Forward {duration: 0.1}}
                    apply: {
                        draw_bg: {active: 0.0}
                        draw_text: {active: 0.0}
                    }
                }
                on: AnimatorState{
                    from: {all: Forward {duration: 0.0}}
                    apply: {
                        draw_bg: {active: 1.0}
                        draw_text: {active: 1.0}
                    }
                }
            }
        }
    }

    mod.widgets.CheckBox = mod.widgets.CheckBoxFlat{
        draw_bg +: {
            border_color: theme.color_bevel_inset_1
            border_color_hover: theme.color_bevel_inset_1_hover
            border_color_down: theme.color_bevel_inset_1_down
            border_color_active: theme.color_bevel_inset_1_active
            border_color_focus: theme.color_bevel_inset_1_focus
            border_color_disabled: theme.color_bevel_inset_1_disabled
        }
    }

    /** The flat toggle: the checkbox retuned as a pill with a sliding knob. */
    mod.widgets.ToggleFlat = mod.widgets.CheckBoxFlat{
        label_walk +: {
            margin: theme.mspace_h_1{left: 27.}
        }

        /** The pill material: a 1.6:1 box whose knob slides and fills on active. */
        draw_bg +: {
            mark_color: theme.color_label_outer
            mark_color_hover: theme.color_label_outer_active
            mark_color_down: theme.color_label_outer_down
            mark_color_active: theme.color_mark_active
            mark_color_active_hover: theme.color_mark_active_hover

            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)

                let sz_px = vec2(self.size * /** pill aspect 1..2.5 step 0.05 */ 1.6, self.size)
                let center_px = vec2(sz_px.x * 0.5, self.rect_size.y * 0.5 + self.mark_box_offset_y)
                let offset_px = vec2(0., center_px.y - sz_px.y * 0.5)

                // Draw background pill
                sdf.box(
                    offset_px.x + self.border_size
                    offset_px.y + self.border_size
                    sz_px.x - self.border_size * 2.
                    sz_px.y - self.border_size * 2.
                    self.border_radius * self.size * /** pill corner scale 0..0.3 step 0.01 */ 0.1
                )

                let color_fill = self.color
                    .mix(self.color_focus, self.focus)
                    .mix(self.color_active, self.active)
                    .mix(self.color_hover, self.hover)
                    .mix(self.color_down, self.down)
                    .mix(self.color_disabled, self.disabled)

                let color_stroke = self.border_color
                    .mix(self.border_color_focus, self.focus)
                    .mix(self.border_color_active, self.active)
                    .mix(self.border_color_hover, self.hover)
                    .mix(self.border_color_down, self.down)
                    .mix(self.border_color_disabled, self.disabled)

                sdf.fill_keep(color_fill)
                sdf.stroke(color_stroke, self.border_size)

                // Draw toggle mark
                let mark_padding = /** knob inset 0..6 step 0.5 */ 1.5
                let mark_size = sz_px.y * 0.5 - self.border_size - mark_padding
                let mark_target_y = sz_px.y - sz_px.x + self.border_size + mark_padding
                let mark_pos_y = sz_px.y * 0.5 + self.border_size - mark_target_y * self.active

                // Draw ring when off, filled circle when on
                sdf.circle(mark_pos_y, center_px.y, mark_size)
                sdf.circle(mark_pos_y, center_px.y, mark_size * /** knob ring hole frac 0.1..0.9 step 0.05 */ 0.45)
                sdf.subtract()

                sdf.circle(mark_pos_y, center_px.y, mark_size)
                sdf.blend(self.active)

                let mark_color = self.mark_color
                    .mix(self.mark_color_hover, self.hover)
                    .mix(self.mark_color_active, self.active)
                    .mix(self.mark_color_disabled, self.disabled)

                sdf.fill(mark_color)
                return sdf.result
            }
        }

        animator +: {
            active: {
                default: @off
                off: AnimatorState{
                    ease: OutQuad
                    from: {all: Forward {duration: 0.1}}
                    apply: {
                        draw_bg: {active: 0.0}
                        draw_text: {active: 0.0}
                    }
                }
                on: AnimatorState{
                    ease: OutQuad
                    from: {all: Forward {duration: 0.1}}
                    apply: {
                        draw_bg: {active: 1.0}
                        draw_text: {active: 1.0}
                    }
                }
            }
        }
    }

    mod.widgets.Toggle = mod.widgets.ToggleFlat{
        draw_bg +: {
            border_color: theme.color_bevel_inset_1
            border_color_hover: theme.color_bevel_inset_1_hover
            border_color_down: theme.color_bevel_inset_1_down
            border_color_active: theme.color_bevel_inset_1_active
            border_color_focus: theme.color_bevel_inset_1_focus
            border_color_disabled: theme.color_bevel_inset_1_disabled
        }
    }

    /** The custom checkbox: no mark box drawn, for a caller-supplied icon. */
    mod.widgets.CheckBoxCustom = mod.widgets.CheckBox{
        width: Fit
        height: Fit
        padding: theme.mspace_2
        align: Align{x: 0., y: 0.5}

        label_walk +: {
            margin: theme.mspace_h_2
        }

        draw_bg +: {
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.fill(vec4(0., 0., 0., 0.))
                return sdf.result
            }
        }
    }
}

#[derive(Script, Widget, Animator)]
pub struct CheckBox {
    #[uid]
    uid: WidgetUid,
    #[source]
    source: ScriptObjectRef,

    #[walk]
    walk: Walk,
    #[layout]
    layout: Layout,
    #[apply_default]
    animator: Animator,

    #[live]
    icon_walk: Walk,
    #[live]
    label_walk: Walk,
    #[live]
    label_align: Align,

    #[redraw]
    #[live]
    draw_bg: DrawQuad,
    #[live]
    draw_text: DrawText,

    #[live]
    draw_icon: DrawSvg,

    #[live]
    text: ArcStringMut,

    #[visible]
    #[live(true)]
    #[apply_state]
    pub visible: bool,

    #[live(None)]
    #[apply_state]
    pub active: Option<bool>,

    #[live]
    on_click: ScriptFnRef,

    #[live]
    bind: String,
    #[action_data]
    #[rust]
    action_data: WidgetActionData,
}

impl ScriptHook for CheckBox {
    fn on_after_new(&mut self, vm: &mut ScriptVm) {
        if let Some(active) = self.active.take() {
            vm.with_cx_mut(|cx| {
                self.animator_toggle(cx, active, Animate::No, ids!(active.on), ids!(active.off));
            });
        }
    }
}

#[derive(Clone, Debug, Default)]
pub enum CheckBoxAction {
    Change(bool),
    #[default]
    None,
}

impl CheckBox {
    pub fn draw_check_box(&mut self, cx: &mut Cx2d, walk: Walk) -> DrawStep {
        self.draw_bg.begin(cx, walk, self.layout);

        self.draw_icon.draw_walk(cx, self.icon_walk);

        draw_label_beside_mark(cx, &mut self.draw_bg, &mut self.draw_text, self.label_walk, self.label_align, self.text.as_ref());
        cx.add_nav_stop(self.draw_bg.area(), NavRole::TextInput, Inset::default());
        DrawStep::done()
    }

    pub fn changed(&self, actions: &Actions) -> Option<bool> {
        if let Some(item) = actions.find_widget_action(self.widget_uid()) {
            if let CheckBoxAction::Change(b) = item.cast() {
                return Some(b);
            }
        }
        None
    }

    pub fn active(&self, cx: &Cx) -> bool {
        self.animator_in_state(cx, ids!(active.on))
    }

    /// Sets the active state.
    ///
    /// Pass `Animate::No` for programmatic state restoration (e.g. after an
    /// `Event::ScriptReapply` reloads the widget tree) — `Animate::Yes`
    /// routes through `animator_play`, which early-outs when the animator's
    /// cached `current_state` already matches the target, leaving the
    /// shader uniform stale. `Animate::No` uses `animator_cut`, which
    /// always re-merges the state's values and re-applies them.
    pub fn set_active(&mut self, cx: &mut Cx, value: bool, animate: Animate) {
        self.animator_toggle(cx, value, animate, ids!(active.on), ids!(active.off));
    }

    pub fn debug_dump_animator(&self, heap: &ScriptHeap) -> String {
        self.animator.debug_dump(heap)
    }
}

/// Returns the room that's left for a `Fit` label after what's before it, like an icon, within our width or max width.
pub(crate) fn room_for_label(cx: &Cx2d, label_walk: Walk) -> Option<f64> {
    if !label_walk.width.is_fit() {
        return None;
    }
    let turtle = cx.turtle();
    let width = Some(turtle.width())
        .filter(|width| !width.is_nan())
        .or_else(|| cx.current_turtle_max_width())?;
    let label_x = turtle.pos().x + cx.turtle_next_walk_offset().x + label_walk.margin.left;
    Some(turtle.origin().x + width - turtle.padding().right - label_x - label_walk.margin.right)
}

/// Lays out a widget's label in just the room that's left for it, if it's `Fit` within a known width.
///
/// DrawText would wrap such a label at our whole inner width (or nowhere, while we're Fit).
pub(crate) fn lay_out_label_in_room(
    cx: &mut Cx2d,
    draw_text: &mut DrawText,
    label_walk: Walk,
    label_align: Align,
    wrap: bool,
    text: &str,
) -> Option<Rc<LaidoutText>> {
    let label_room = room_for_label(cx, label_walk)?;
    let max_width_in_lpxs = label_room.max(0.0) as f32 / draw_text.font_scale.max(0.0001);
    Some(draw_text.layout(
        cx,
        0.0,
        0.0,
        Some(max_width_in_lpxs),
        wrap,
        label_align,
        text,
    ))
}

/// Draws a check box's or radio button's label beside its mark, ends its `draw_bg`,
/// and then lines the mark up with the label's first line.
pub(crate) fn draw_label_beside_mark(
    cx: &mut Cx2d,
    draw_bg: &mut DrawQuad,
    draw_text: &mut DrawText,
    label_walk: Walk,
    label_align: Align,
    text: &str,
) {
    let wrap = matches!(cx.turtle().layout().flow, Flow::Right { wrap: true, .. });
    let laid_out_label = lay_out_label_in_room(cx, draw_text, label_walk, label_align, wrap, text);
    let first_line_center_y = if let Some(laid_out_text) = laid_out_label {
        let first_row_height = laid_out_text.rows.first()
            .map_or(0.0, |row| row.ascender_in_lpxs - row.descender_in_lpxs) * draw_text.font_scale;
        // The first line of a label that shrank stays as far down as usual, so that the mark beside it isn't cut off.
        let usual_center_y = (first_row_height / laid_out_text.shrink_scale * 0.5) as f64;
        let center_y = (first_row_height * 0.5) as f64;
        let mut label_walk = label_walk;
        label_walk.margin.top += usual_center_y - center_y;
        Some(draw_text.draw_walk_laidout(cx, label_walk, &laid_out_text).pos.y + center_y)
    } else {
        draw_text.draw_walk(cx, label_walk, label_align, text);
        None
    };
    draw_bg.end(cx);
    // We line the mark box up with the label's first line, not the middle of a wrapped label.
    if let Some(first_line_center_y) = first_line_center_y {
        let rect = draw_bg.area().rect(cx);
        let mark_box_offset_y = first_line_center_y - (rect.pos.y + rect.size.y * 0.5);
        draw_bg.set_instance_on_area(cx, live_id!(mark_box_offset_y), &[mark_box_offset_y as f32]);
    }
}

impl Widget for CheckBox {
    fn set_disabled(&mut self, cx: &mut Cx, disabled: bool) {
        self.animator_toggle(
            cx,
            disabled,
            Animate::Yes,
            ids!(disabled.on),
            ids!(disabled.off),
        );
    }

    fn disabled(&self, cx: &Cx) -> bool {
        self.animator_in_state(cx, ids!(disabled.on))
    }

    fn script_call(
        &mut self,
        vm: &mut ScriptVm,
        method: LiveId,
        _args: ScriptValue,
    ) -> ScriptAsyncResult {
        if method == live_id!(checked) {
            let is_active = vm.with_cx(|cx| self.animator_in_state(cx, ids!(active.on)));
            return ScriptAsyncResult::Return(ScriptValue::from_bool(is_active));
        }
        ScriptAsyncResult::MethodNotFound
    }

    fn handle_event(&mut self, cx: &mut Cx, event: &Event, _scope: &mut Scope) {
        let uid = self.widget_uid();
        if self.animator_handle_event(cx, event).must_redraw() {
            self.draw_bg.redraw(cx);
        }

        if let Event::ClearHover = event {
            self.animator_cut(cx, ids!(hover.off));
        }

        if self.animator_in_state(cx, ids!(disabled.on)) {
            return;
        }

        match event.hits(cx, self.draw_bg.area()) {
            Hit::KeyFocus(_) => {
                self.animator_play(cx, ids!(focus.on));
            }
            Hit::KeyFocusLost(_) => {
                self.animator_play(cx, ids!(focus.off));
                self.draw_bg.redraw(cx);
            }
            Hit::FingerHoverIn(_) => {
                cx.set_cursor(MouseCursor::Hand);
                self.animator_play(cx, ids!(hover.on));
            }
            Hit::FingerHoverOut(_) => {
                self.animator_play(cx, ids!(hover.off));
            }
            Hit::FingerDown(fe) if fe.is_primary_hit() => {
                self.animator_play(cx, ids!(hover.down));
            }
            Hit::FingerUp(fe) if fe.is_primary_hit() => {
                // Touch never gets a hover-out, so only a hovering pointer stays hovered here.
                if fe.is_over && fe.device.has_hovers() {
                    self.animator_play(cx, ids!(hover.on));
                } else {
                    self.animator_play(cx, ids!(hover.off));
                }
                // We flip on release, so a press dragged off us, or taken over by a scroll, leaves us as we were.
                if fe.is_over {
                    self.set_key_focus(cx);
                    let new_active = if self.animator_in_state(cx, ids!(active.on)) {
                        self.animator_play(cx, ids!(active.off));
                        cx.widget_action_with_data(
                            &self.action_data,
                            uid,
                            CheckBoxAction::Change(false),
                        );
                        false
                    } else {
                        self.animator_play(cx, ids!(active.on));
                        cx.widget_action_with_data(
                            &self.action_data,
                            uid,
                            CheckBoxAction::Change(true),
                        );
                        true
                    };
                    cx.widget_to_script_call(
                        uid,
                        NIL,
                        self.source.clone(),
                        self.on_click.clone(),
                        &[ScriptValue::from_bool(new_active)],
                    );
                }
            }
            Hit::FingerMove(_fe) => {}
            _ => (),
        }
    }

    fn draw_walk(&mut self, cx: &mut Cx2d, _scope: &mut Scope, walk: Walk) -> DrawStep {
        if !self.visible {
            return DrawStep::done();
        }
        self.draw_check_box(cx, walk)
    }

    fn text(&self) -> String {
        self.text.as_ref().to_string()
    }

    fn set_text(&mut self, cx: &mut Cx, v: &str) {
        if self.text.as_ref() == v { return }
        self.text.as_mut_empty().push_str(v);
        self.redraw(cx);
    }
}

impl CheckBoxRef {
    pub fn changed(&self, actions: &Actions) -> Option<bool> {
        self.borrow().and_then(|inner| inner.changed(actions))
    }

    pub fn set_text(&self, text: &str) {
        if let Some(mut inner) = self.borrow_mut() {
            let s = inner.text.as_mut_empty();
            s.push_str(text);
        }
    }

    pub fn active(&self, cx: &Cx) -> bool {
        if let Some(inner) = self.borrow() {
            inner.active(cx)
        } else {
            false
        }
    }

    /// See [`CheckBox::set_active()`].
    pub fn set_active(&self, cx: &mut Cx, value: bool, animate: Animate) {
        if let Some(mut inner) = self.borrow_mut() {
            inner.set_active(cx, value, animate);
        }
    }

    pub fn debug_dump_animator(&self, heap: &ScriptHeap) -> String {
        if let Some(inner) = self.borrow() {
            inner.debug_dump_animator(heap)
        } else {
            "no borrow".to_string()
        }
    }
}
