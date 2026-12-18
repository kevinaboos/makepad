use {
    crate::{cx::Cx, event::Event, thread::SignalToUI},
    std::sync::atomic::{AtomicBool, AtomicU8, Ordering::SeqCst},
};

const UNDECIDED: u8 = 0;
const NORMAL: u8 = 1;
const BACKGROUND: u8 = 2;

// Whether this process waits in the background for a UI request; one per process.
static LAUNCH_STATE: AtomicU8 = AtomicU8::new(UNDECIDED);
static IS_UI_REQUESTED: AtomicBool = AtomicBool::new(false);
static IS_QUIT_REQUESTED: AtomicBool = AtomicBool::new(false);

pub(crate) enum BackgroundLaunchStep {
    StartUi,
    Quit,
}

impl Cx {
    /// Brings up this app's UI if the process doesn't have one yet (a background launch).
    /// Safe from any thread, also before a `Cx` exists; does nothing where the OS shows the UI.
    pub fn request_ui() {
        IS_UI_REQUESTED.store(true, SeqCst);
        if LAUNCH_STATE.load(SeqCst) == BACKGROUND {
            SignalToUI::set_internal_signal();
        }
    }

    /// Ends a background launch that never started its UI, as a normal quit would.
    /// Safe from any thread; does nothing once a UI exists, and on iOS and Android.
    pub fn quit_background_launch() {
        IS_QUIT_REQUESTED.store(true, SeqCst);
        if LAUNCH_STATE.load(SeqCst) == BACKGROUND {
            SignalToUI::set_internal_signal();
        }
    }

    /// Sends `Event::Startup` and draws, for a normal start and for a background launch's UI.
    #[allow(dead_code)] // macos, windows, and linux with x11 or wayland only
    pub(crate) fn start_ui(&mut self) {
        self.call_event_handler(&Event::Startup);
        self.redraw_all();
    }
}

/// Records the backend's launch decision and says whether to start the UI now.
#[allow(dead_code)] // macos, windows, and linux with x11 or wayland only
pub(crate) fn begin(is_background: bool) -> bool {
    if !is_background || IS_UI_REQUESTED.load(SeqCst) {
        LAUNCH_STATE.store(NORMAL, SeqCst);
        return true;
    }
    LAUNCH_STATE.store(BACKGROUND, SeqCst);
    // A request that raced the store above gets picked up on the next wake.
    if IS_UI_REQUESTED.load(SeqCst) || IS_QUIT_REQUESTED.load(SeqCst) {
        SignalToUI::set_internal_signal();
    }
    false
}

#[allow(dead_code)] // macos only
pub(crate) fn is_decided() -> bool {
    LAUNCH_STATE.load(SeqCst) != UNDECIDED
}

pub(crate) fn is_waiting_for_ui() -> bool {
    LAUNCH_STATE.load(SeqCst) == BACKGROUND
}

/// What a waiting background launch does next; a UI request wins over a quit.
#[allow(dead_code)] // macos, windows, and linux with x11 or wayland only
pub(crate) fn take_step() -> Option<BackgroundLaunchStep> {
    if !is_waiting_for_ui() {
        return None;
    }
    if IS_UI_REQUESTED.load(SeqCst) {
        LAUNCH_STATE.store(NORMAL, SeqCst);
        return Some(BackgroundLaunchStep::StartUi);
    }
    IS_QUIT_REQUESTED.swap(false, SeqCst).then_some(BackgroundLaunchStep::Quit)
}
