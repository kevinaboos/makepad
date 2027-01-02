use crate::{
    makepad_derive_widget::*,
    makepad_draw::*,
    makepad_platform::KeyCode,
    view::*,
    widget::*,
};

script_mod! {
    use mod.prelude.widgets_internal.*
    use mod.widgets.*

    mod.widgets.ModalBase = #(Modal::register_widget(vm))

    // No `width`/`height`: a modal is an overlay and claims NO slot in its
    // parent's layout — `Modal::on_after_apply` pins the walk it reports
    // upward to `Walk::empty()`, and the overlay itself is sized by the pass
    // (see `Modal::draw_walk`). Declaring `Fill` here made the modal a
    // *deferred fill* of its parent, which took a share of the parent's
    // spare length whether or not the modal ever drew.
    mod.widgets.Modal = mod.widgets.ModalBase{
        flow: Overlay
        align: Center

        draw_bg +: {
            pixel: fn() {
                return vec4(0. 0. 0. 0.0)
            }
        }

        bg_view := View{
            width: Fill
            height: Fill
            show_bg: true
            draw_bg +: {
                color: uniform(#000000B3)
                pixel: fn() {
                    return self.color
                }
            }
        }

        content := View{
            width: Fit
            height: Fit
            flow: Down
        }
    }
}

#[derive(Clone, Debug, Default)]
pub enum ModalAction {
    Dismissed,
    #[default]
    None,
}

impl ModalAction {
    /// Sent directly through a closing host's descendants, unlike the
    /// widget-tagged dismissal action observed by the application.
    pub(crate) fn is_dismissal(event: &Event) -> bool {
        matches!(event, Event::Actions(actions) if actions.iter().any(|action|
            matches!(action.downcast_ref::<Self>(), Some(Self::Dismissed))))
    }
}

#[derive(Script, Widget)]
pub struct Modal {
    #[source]
    source: ScriptObjectRef,

    #[deref]
    view: View,

    #[rust]
    draw_list: Option<DrawList2d>,

    #[live]
    draw_bg: DrawQuad,

    #[rust]
    is_open: bool,
    /// Held while open, so an Escape belongs to this modal rather than to whatever
    /// it was opened in front of. Kept even when `can_dismiss` is false: the modal
    /// still owns the press, it just declines to act on it.
    #[rust]
    cancel_scope: Option<CancelScope>,
    #[rust]
    opening_click: OpeningClick,
    /// Whether the modal can be dismissed via an external interaction, including:
    /// clicking outside the content view, pressing Escape, or performing
    /// the back navigational gesture (e.g., on Android).
    #[live(true)]
    can_dismiss: bool,
    /// Whether content with a `Fill` height shrinks to stay above the soft keyboard, and only pans up
    /// once it's down to its minimum height.
    #[live]
    keyboard_resize: bool,
}

impl ScriptHook for Modal {
    fn on_after_new(&mut self, vm: &mut ScriptVm) {
        self.draw_list = Some(DrawList2d::script_new(vm));
    }

    fn on_after_apply(
        &mut self,
        vm: &mut ScriptVm,
        _apply: &Apply,
        _scope: &mut Scope,
        _value: ScriptValue,
    ) {
        // A modal occupies NO space in the layout that holds it. `draw_walk`
        // opens its own overlay draw list on a root turtle for the pass and
        // never walks the parent's turtle, so the walk this widget reports
        // upward must claim nothing.
        //
        // It used to report `Fill`/`Fill` — the size of the overlay it paints
        // inside its own pass, which is not a request the parent can honour.
        // A `Fill` child of a `flow: Down` parent is a *deferred fill*: the
        // parent hands it an equal share of the column's spare height at
        // resolve time, whether or not the child then draws a single pixel.
        // Three closed modals parked beside a `height: Fill` sibling split
        // that column four ways — on the VJ DJ page 856pt of spare height
        // became 214pt each, and the content under the fill was laid out
        // with a negative height and never drawn at all.
        //
        // Forced here rather than only left out of the DSL, so that an
        // instance writing `Modal{height: Fill}` cannot bring the bug back.
        self.view.walk = Walk::empty();
        vm.with_cx_mut(|cx| {
            if let Some(draw_list) = &self.draw_list {
                draw_list.redraw(cx);
            }
        });
    }
}

impl Widget for Modal {
    fn visit_cancel(&self, visit: &mut dyn FnMut(LiveId, WidgetRef)) -> bool {
        self.is_open && self.cancel_children_impl(visit)
    }

    fn handle_event(&mut self, cx: &mut Cx, event: &Event, scope: &mut Scope) {
        if !self.is_open || self.opening_click.takes(cx, event, self.draw_bg.area()) {
            return;
        }
        if ModalAction::is_dismissal(event) {
            self.close(cx);
            return;
        }

        // Forward the event to the inner `content` view.
        let content = self.view.widget(cx, ids!(content));
        content.handle_event(cx, event, scope);

        // Proactively consume any hit that occurred in the bg area, which prevents the hit
        // from being handled by any views underneath this modal.
        let bg_area = self.draw_bg.area();
        let bg_area_hit = event.hits(cx, bg_area);

        let owns_cancel = self.cancel_scope.as_ref().is_some_and(|s| cx.owns_cancel(s));
        // This needs to be done here such that a non-dismissable modal (`can_dismiss` = false)
        // will still block back-navigation handling for widgets that are behind it.
        let back_pressed = owns_cancel && event.back_pressed();

        if self.can_dismiss {
            // Close the modal if any of the following conditions occur:
            // * If this modal owns the back navigational action/gesture (e.g., on Android),
            // * If an `Escape` press this modal owns was released. Ownership, not key
            //   focus, is what keeps a widget behind the modal from acting on the press.
            // * If this modal owns a click of the mouse's back button, the desktop
            //   equivalent of that gesture.
            // * If there was a click/tap in the background area, outside of the inner `content` view.
            let should_close = back_pressed
                || match bg_area_hit {
                    Hit::FingerUp(fe) => !content.area().rect(cx).contains(fe.abs),
                    _ => false,
                }
                || (owns_cancel && (
                    matches!(event, Event::KeyUp(key) if key.key_code == KeyCode::Escape)
                    || matches!(event, Event::MouseUp(e) if e.button.is_back())
                ));
            if should_close {
                // Tagged with the MODAL's uid: `ModalRef::dismissed` looks the
                // action up by `self.widget_uid()`, so the content view's uid
                // never matched and every caller's dismiss branch was dead.
                let uid = self.widget_uid();
                cx.widget_action(uid, ModalAction::Dismissed);
                self.close(cx);
            }
        }
    }

    /// The incoming `walk` is deliberately ignored: a modal is not laid out by
    /// its parent at all. It paints over the whole pass, on a root turtle
    /// sized by the pass, so its geometry comes from `Walk::fill()` against
    /// that root — never from the slot a parent thought it was handing over.
    fn draw_walk(&mut self, cx: &mut Cx2d, scope: &mut Scope, _walk: Walk) -> DrawStep {
        let draw_list = self.draw_list.as_mut().unwrap();
        draw_list.begin_overlay_reuse(cx);
        cx.begin_root_turtle_for_pass(self.view.layout);

        let ime_area = cx.ime_area();
        let keyboard_shift = cx.keyboard_shift;
        let mut shrinkable_height = 0.0;
        let mut pan = 0.0;
        // Even an invisible `draw_bg` costs the GPU a full-window pass every frame,
        // so a closed modal leaves its overlay empty.
        if self.is_open {
            let content = self.view.widget(cx, ids!(content));
            let mut content_walk = content.walk(cx);
            let height = cx.turtle().inner_rect().size.y - content_walk.margin.height();
            if let Size::Fill { min, .. } = &mut content_walk.height {
                // In a window that's lower than this minimum, our content scrolls (if it can) instead of getting cut off.
                *min = min.map(|min| min.min(height));
                if self.keyboard_resize {
                    shrinkable_height = (height - min.unwrap_or(0.0)).max(0.0);
                }
            }
            let shrunk_height = shrinkable_height.min(keyboard_shift);
            content_walk.margin.bottom += shrunk_height;
            // Our overlay isn't inside the KeyboardView around us, so we pan our content up ourselves
            // to keep a focused text input above the soft keyboard.
            pan = keyboard_shift - shrunk_height;
            let layout = self.view.layout.with_scroll(dvec2(0.0, pan));
            self.draw_bg.begin(cx, Walk::fill(), layout);
            let bg_view = self.view.widget(cx, ids!(bg_view));
            let _ = bg_view.draw_walk(
                cx,
                scope,
                Walk::fill().with_abs_pos(Vec2d { x: 0., y: 0. }),
            );

            // We aren't laid out inside any KeyboardView around us, so our text inputs go to the outermost one,
            // which is the one we pan along with.
            let ime_scope = std::mem::take(&mut cx.ime_scope);
            content.draw_walk_all(cx, scope, content_walk);
            cx.ime_scope = ime_scope;
            self.draw_bg.end(cx);
        }

        cx.end_pass_sized_turtle();
        self.draw_list.as_mut().unwrap().end(cx);

        if self.is_open {
            let content = self.view.widget(cx, ids!(content));
            let content_area = content.area();
            // We must re-set the blocked scrolling area, as it might've changed after each draw.
            cx.block_scrolling_except_within(content_area);
            // If our content includes the focused text input, the KeyboardView around us tries to keep everything
            // from there to the end of our content above the soft keyboard, e.g., the buttons at the bottom.
            if cx.ime_area() != ime_area {
                let bottom_of = |area: Area| {
                    let rect = area.rect(cx);
                    rect.pos.y + rect.size.y + keyboard_shift
                };
                let bottom = bottom_of(content_area);
                // Our content first shrinks as far as it can, which doesn't move the text input yet.
                let input_rect = cx.get_ime_area_rect();
                let input_top = input_rect.pos.y + pan + shrinkable_height;
                let input_bottom = input_top + input_rect.size.y;
                let mut needed_bottom = bottom;
                if shrinkable_height == 0.0 {
                    needed_bottom = input_bottom;
                    content.children(&mut |_, child| if child.visible() {
                        needed_bottom = needed_bottom.max(bottom_of(child.area()));
                    });
                }
                cx.ime_dialog = Some(ImeDialog { input_top, input_bottom, needed_bottom, bottom });
            }
        }
        DrawStep::done()
    }
}

impl Modal {
    pub fn open(&mut self, cx: &mut Cx) {
        self.is_open = true;
        // Assigning drops any previous scope, which matters because `open()` has no
        // already-open guard and callers re-open freely.
        self.cancel_scope = Some(self.begin_cancel_scope(cx));
        self.opening_click = OpeningClick::new(cx);
        // Redraw the overlay draw_list directly so the first open is visible
        // even before the overlay content has refreshed its draw area.
        if let Some(draw_list) = &self.draw_list {
            draw_list.redraw(cx);
        }
        self.draw_bg.redraw(cx);
        let content = self.view.widget(cx, ids!(content));
        cx.set_key_focus(content.area());
        content.set_scroll_pos(cx, Vec2d { x: 0.0, y: 0.0 });
    }

    pub fn close(&mut self, cx: &mut Cx) {
        // Closing an already-closed modal must be a no-op. App code routinely
        // calls `close()` defensively (handlers that dismiss a modal whether
        // or not it happens to be open). Without this guard the
        // `revert_key_focus()` below would still run and yank key focus away
        // from an unrelated widget — e.g. a text field the user just tapped,
        // which on mobile then dismisses the soft keyboard.
        if !self.is_open {
            return;
        }
        if let Some(scope) = self.cancel_scope.take() {
            cx.end_cancel_scope(scope);
        }
        // Inform the inner modal content that its modal is being dismissed.
        let content = self.view.widget(cx, ids!(content));
        content.handle_event(
            cx,
            &Event::Actions(vec![Box::new(ModalAction::Dismissed)]),
            &mut Scope::empty(),
        );
        self.is_open = false;
        // Overlay widgets need their dedicated draw_list invalidated explicitly;
        // a background redraw alone can leave the previous frame visible too long.
        if let Some(draw_list) = &self.draw_list {
            draw_list.redraw(cx);
        }
        self.draw_bg.redraw(cx);
        cx.revert_key_focus();
        cx.unblock_scrolling();
    }

    pub fn dismissed(&self, actions: &Actions) -> bool {
        matches!(
            actions.find_widget_action(self.widget_uid()).cast(),
            ModalAction::Dismissed
        )
    }
}

impl ModalRef {
    /// Returns whether the modal is currently open (displayed).
    pub fn is_open(&self) -> bool {
        if let Some(inner) = self.borrow() {
            inner.is_open
        } else {
            false
        }
    }

    /// Opens (displays) the model.
    #[doc(alias = "show")]
    pub fn open(&self, cx: &mut Cx) {
        if let Some(mut inner) = self.borrow_mut() {
            inner.open(cx);
        }
    }

    /// Closes (hides) the modal.
    #[doc(alias = "hide")]
    pub fn close(&self, cx: &mut Cx) {
        if let Some(mut inner) = self.borrow_mut() {
            inner.close(cx);
        }
    }

    /// If this modal is open, it takes back the Escape key and back gesture,
    /// e.g., from a view beneath it that was shown after this modal was opened.
    pub fn renew_cancel_scope(&self, cx: &mut Cx) {
        if let Some(mut inner) = self.borrow_mut() {
            if inner.is_open {
                inner.cancel_scope = Some(inner.begin_cancel_scope(cx));
            }
        }
    }

    /// Returns `true` if this modal was dismissed by the given `actions`.
    pub fn dismissed(&self, actions: &Actions) -> bool {
        if let Some(inner) = self.borrow() {
            inner.dismissed(actions)
        } else {
            false
        }
    }
}
