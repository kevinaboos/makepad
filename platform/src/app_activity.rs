use crate::{cx::Cx, event::Event, thread::SignalToUI, window::WindowId};

#[derive(Default)]
pub(crate) struct AppActivity {
    /// Mobile backends write this directly, with no event, to set the value `Event::Startup` sees.
    pub(crate) is_active: bool,
    /// Desktop windows of ours with keyboard focus; at most a couple.
    focused_windows: Vec<WindowId>,
    /// Desktop: the last focused window lost focus and the next wake decides.
    is_inactive_pending: bool,
}

impl Cx {
    /// Whether the user is using this app right now. It's false in a background launch, and always false
    /// where the backend doesn't report it: web, OpenHarmony, tvOS, Linux DRM and Studio-hosted runs.
    pub fn is_app_active(&self) -> bool {
        self.app_activity.is_active
    }

    /// Mobile backends: the OS changed whether the app is active.
    pub(crate) fn set_app_active(&mut self, is_active: bool) {
        if self.app_activity.is_active != is_active {
            self.app_activity.is_active = is_active;
            self.call_event_handler(&Event::AppActiveChanged(is_active));
        }
    }

    /// Desktop backends: one of our windows gained or lost focus, or closed.
    #[allow(dead_code)] // desktop only
    pub(crate) fn on_window_focus_changed(&mut self, window_id: WindowId, has_focus: bool) {
        self.app_activity.focused_windows.retain(|id| *id != window_id);
        if has_focus {
            self.app_activity.focused_windows.push(window_id);
            self.app_activity.is_inactive_pending = false;
            self.set_app_active(true);
        } else if self.app_activity.focused_windows.is_empty() && self.app_activity.is_active {
            // Focus may be moving to another of our windows, so we decide on the next wake.
            self.app_activity.is_inactive_pending = true;
            SignalToUI::set_internal_signal();
        }
    }

    /// Desktop backends call this on each internal signal.
    #[allow(dead_code)] // desktop only
    pub(crate) fn flush_app_active_change(&mut self) {
        if std::mem::take(&mut self.app_activity.is_inactive_pending) && self.app_activity.focused_windows.is_empty() {
            self.set_app_active(false);
        }
    }
}
