//! The platform loop (§2), on the process main thread, on every OS.
//!
//! macOS requires the window event loop on the main thread, so the host takes it everywhere
//! and the app JS runs on another thread (a Node Worker, `src/app.js`). Linux and Windows run
//! the same structure, so what is tested on Linux is the macOS structure. The app thread asks
//! for windows with `UserEvent::CreateWindow`; the loop ends with `UserEvent::Exit`, when the
//! app thread ends.
//!
//! The loop itself is per OS: GTK on Linux (it picks Wayland or X11, and hosts the web
//! WebKitGTK web views on both), winit on Windows and macOS.

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use crossbeam_channel::Sender;

use crate::render::Msg;

// The `winit` feature builds the winit loop on Linux too, to check and test it there.
#[cfg(all(target_os = "linux", not(feature = "winit")))]
#[path = "platform/gtk_loop.rs"]
mod backend;
#[cfg(any(not(target_os = "linux"), feature = "winit"))]
#[path = "platform/winit_loop.rs"]
mod backend;

/// The cursor that a WPE web view under the pointer asks for (a CSS cursor name: `pointer` on a
/// link, `text` on editable text), or `None` for the default. Call on the platform thread.
#[cfg(wpe)]
pub fn web_cursor(name: Option<&'static str>) {
    backend::web_cursor(name);
}

/// A page field in a WPE web view takes the input method, with its caret's box in the window
/// (logical px), or none does. Call on the platform thread.
#[cfg(wpe)]
pub fn web_ime(caret: Option<[f32; 4]>) {
    backend::web_ime(caret);
}

/// WebKit dropped the page field's composition: drop the input method's too.
#[cfg(wpe)]
pub fn web_ime_reset() {
    backend::web_ime_reset();
}

pub struct WindowOptions {
    pub width: f64,
    pub height: f64,
    /// The window's place on the screen (logical px). Not on Wayland: the compositor places it.
    pub position: Option<(i32, i32)>,
    /// Drop `position` when the window would not be wholly on one screen.
    pub keep_on_screen: bool,
    pub maximized: bool,
    /// A title bar and borders from the system. Without them (Electron's `frame: false`), the app
    /// moves the window with `start_window_drag`.
    pub decorations: bool,
    pub title: String,
    pub fullscreen: bool,
}

/// The window's size and place (logical px) when it is neither maximized nor full screen, and
/// whether it is either: what an app saves to open its window the same way next time (as
/// electron-window-state). The platform loop keeps it up to date.
#[derive(Clone, Copy, Default)]
pub struct WindowGeometry {
    pub position: Option<(i32, i32)>,
    pub size: (f64, f64),
    pub maximized: bool,
    pub fullscreen: bool,
}

pub static GEOMETRY: Mutex<WindowGeometry> = Mutex::new(WindowGeometry {
    position: None,
    size: (0.0, 0.0),
    maximized: false,
    fullscreen: false,
});

/// Record the window's state: its size and place (`position` None: unknown, such as on
/// Wayland) are kept only while it is neither maximized nor full screen.
pub fn record_geometry(
    size: (f64, f64),
    position: Option<(i32, i32)>,
    maximized: bool,
    fullscreen: bool,
) {
    let mut g = GEOMETRY.lock().unwrap();
    g.maximized = maximized;
    g.fullscreen = fullscreen;
    if !maximized && !fullscreen {
        g.size = size;
        g.position = position;
    }
}

pub enum UserEvent {
    /// Open the window of a root; its events go to the root's render thread.
    CreateWindow(WindowOptions, Sender<Msg>),
    /// The root is gone: close its window. The loop keeps running. `drawing` is true when
    /// the render thread may still draw into it (it did not end in time): the window is then
    /// only hidden, as its surface must outlive the GL surface made on it.
    CloseWindow { drawing: bool },
    /// A command to the window's web views (from the render thread).
    #[cfg(feature = "webview")]
    Web(crate::webview::WebCmd),
    /// Full screen on or off (`set_fullscreen`).
    Fullscreen(bool),
    /// Show the window and bring it to the front (a second start of the app).
    Focus,
    /// Move the window with the pointer while the mouse button that is down stays down.
    StartDrag,
    /// Show a file or folder picker; the paths go to the reply.
    OpenDialog(crate::dialog::OpenDialog, crate::dialog::Reply),
    /// The app thread ended: leave the loop.
    Exit,
}

pub const PHASE_DOWN: u32 = 1;
pub const PHASE_MOVE: u32 = 2;
pub const PHASE_UP: u32 = 3;
pub const PHASE_CANCEL: u32 = 4;
/// The mouse moves with no button down. Only Rive listeners get it (render.rs).
pub const PHASE_HOVER: u32 = 5;
/// The mouse left the window.
pub const PHASE_LEAVE: u32 = 6;
/// The mouse buttons other than the primary one (`Msg::MouseButton`), numbered as X11 and GTK.
pub const BUTTON_MIDDLE: u32 = 2;
pub const BUTTON_SECONDARY: u32 = 3;

/// The web `KeyboardEvent.code` name of a physical key (`Msg::Keyboard`): winit names keys as
/// the UI Events spec does, but for the Meta keys.
fn code_name(key: winit::keyboard::PhysicalKey) -> String {
    use winit::keyboard::{KeyCode, PhysicalKey};
    match key {
        PhysicalKey::Code(KeyCode::SuperLeft) => "MetaLeft".into(),
        PhysicalKey::Code(KeyCode::SuperRight) => "MetaRight".into(),
        PhysicalKey::Code(c) => format!("{c:?}"),
        PhysicalKey::Unidentified(_) => String::new(),
    }
}

/// The modifier bits of `Msg::Key` from the pressed modifier keys.
fn modifier_bits(shift: bool, control: bool, alt: bool, meta: bool) -> u32 {
    use crate::text_input::{MOD_ALT, MOD_CTRL, MOD_META, MOD_PRIMARY, MOD_SHIFT};
    let primary = if cfg!(target_os = "macos") {
        meta
    } else {
        control
    };
    [
        (shift, MOD_SHIFT),
        (control, MOD_CTRL),
        (alt, MOD_ALT),
        (meta, MOD_META),
        (primary, MOD_PRIMARY),
    ]
    .iter()
    .filter(|(on, _)| *on)
    .fold(0, |bits, (_, b)| bits | b)
}

/// Sends an event to the running loop, from any thread.
type Proxy = Box<dyn Fn(UserEvent) -> Result<(), String> + Send>;

/// The platform loop as the app thread sees it.
enum Loop {
    NotStarted,
    Running(Proxy),
    /// No display (or another OS error): only the offscreen backend works.
    Failed(String),
    Ended,
}

static PROXY: Mutex<Loop> = Mutex::new(Loop::NotStarted);
static PROXY_SET: Condvar = Condvar::new();
/// The exit code the app thread asked for.
static EXIT_CODE: AtomicI32 = AtomicI32::new(0);
/// Set by `request_exit` when there is no loop (headless): `run` waits on it.
static HEADLESS_EXIT: Mutex<bool> = Mutex::new(false);
static HEADLESS_EXIT_SET: Condvar = Condvar::new();

/// Run the platform loop on the calling thread, which must be the process main thread.
/// Returns the exit code when the app thread ends. Without a display (CI, a headless box)
/// there is no loop: only the offscreen backend works, and this waits for the exit.
pub fn run() -> i32 {
    let started = backend::run(|proxy| {
        let mut guard = PROXY.lock().unwrap();
        // The app thread can exit before the loop starts (a second start of a single-instance
        // app): its Exit found no loop. `request_exit` sets the flag before it takes this lock,
        // so either it is seen here, or its send comes after and finds the loop running.
        if EXIT_REQUESTED.load(Ordering::Relaxed) {
            let _ = proxy(UserEvent::Exit);
        }
        *guard = Loop::Running(proxy);
        PROXY_SET.notify_all();
    });
    match started {
        Ok(()) => *PROXY.lock().unwrap() = Loop::Ended,
        Err(e) => {
            eprintln!("[lintel] no platform loop ({e}): only the offscreen backend works");
            *PROXY.lock().unwrap() = Loop::Failed(e);
            PROXY_SET.notify_all();
            let mut done = HEADLESS_EXIT.lock().unwrap();
            while !*done {
                done = HEADLESS_EXIT_SET.wait(done).unwrap();
            }
        }
    }
    EXIT_CODE.load(Ordering::Relaxed)
}

/// Send an event to the loop. Waits up to `wait` for the loop to start: the app thread can
/// reach `createRoot` before the main thread enters `run`.
pub fn send(event: UserEvent, wait: Duration) -> Result<(), String> {
    let guard = PROXY.lock().unwrap();
    let (guard, _) = PROXY_SET
        .wait_timeout_while(guard, wait, |l| matches!(l, Loop::NotStarted))
        .unwrap();
    match &*guard {
        Loop::Running(p) => p(event),
        Loop::Failed(e) => Err(format!("no platform loop: {e}")),
        Loop::Ended => Err("the platform loop has ended".into()),
        Loop::NotStarted => {
            Err("no platform loop: start the app with startApp() from the main thread (§2)".into())
        }
    }
}

/// An edge or corner of a window without a frame, where a press resizes the window (as
/// Electron's frameless windows; the system draws no border to take).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Edge {
    North,
    South,
    East,
    West,
    NorthEast,
    NorthWest,
    SouthEast,
    SouthWest,
}

/// The edge at (x, y) of a `width` × `height` window (one unit for all four, logical or
/// physical with `scale`): 6 (logical) px along the sides and 12 at the corners.
pub fn resize_edge(x: f64, y: f64, width: f64, height: f64, scale: f64) -> Option<Edge> {
    let (side, corner) = (6.0 * scale, 12.0 * scale);
    let (left, right) = (x < side, x >= width - side);
    let (top, bottom) = (y < side, y >= height - side);
    let (near_left, near_right) = (x < corner, x >= width - corner);
    let (near_top, near_bottom) = (y < corner, y >= height - corner);
    Some(match () {
        _ if (top && near_left) || (left && near_top) => Edge::NorthWest,
        _ if (top && near_right) || (right && near_top) => Edge::NorthEast,
        _ if (bottom && near_left) || (left && near_bottom) => Edge::SouthWest,
        _ if (bottom && near_right) || (right && near_bottom) => Edge::SouthEast,
        _ if top => Edge::North,
        _ if bottom => Edge::South,
        _ if left => Edge::West,
        _ if right => Edge::East,
        _ => return None,
    })
}

/// Whether the window is (asked to be) full screen: set when it opens, and by `set_fullscreen`.
pub static FULLSCREEN: AtomicBool = AtomicBool::new(false);

/// Full screen on or off (`on` omitted: toggle). Gives the new state.
pub fn set_fullscreen(on: Option<bool>) -> Result<bool, String> {
    let on = on.unwrap_or(!FULLSCREEN.load(Ordering::Relaxed));
    send(UserEvent::Fullscreen(on), Duration::ZERO)?;
    FULLSCREEN.store(on, Ordering::Relaxed);
    Ok(on)
}

/// Move the window with the pointer until the pressed mouse button is released. Not when full
/// screen (a kiosk): a window manager could take it out of full screen.
pub fn start_window_drag() -> Result<(), String> {
    if FULLSCREEN.load(Ordering::Relaxed) {
        return Ok(());
    }
    send(UserEvent::StartDrag, Duration::ZERO)
}

/// Show a file or folder picker (`dialog::open`).
pub fn open_dialog(
    options: crate::dialog::OpenDialog,
    reply: crate::dialog::Reply,
) -> Result<(), String> {
    send(UserEvent::OpenDialog(options, reply), Duration::ZERO)
}

/// Show the window (also when minimized) and bring it to the front.
pub fn focus_window() -> Result<(), String> {
    send(UserEvent::Focus, Duration::ZERO)
}

static EXIT_REQUESTED: AtomicBool = AtomicBool::new(false);

/// The app thread ended (or asked to quit): leave the loop with `code`.
pub fn request_exit(code: i32) {
    EXIT_REQUESTED.store(true, Ordering::Relaxed);
    EXIT_CODE.store(code, Ordering::Relaxed);
    let _ = send(UserEvent::Exit, Duration::ZERO);
    *HEADLESS_EXIT.lock().unwrap() = true;
    HEADLESS_EXIT_SET.notify_all();
}

/// The app thread's Node environment is torn down. If it did not report its exit code
/// (a crash that skipped the `exit` event), leave the loop with code 1.
pub fn app_thread_gone() {
    if !EXIT_REQUESTED.load(Ordering::Relaxed) {
        CRASHED.store(true, Ordering::Relaxed);
        request_exit(1);
    }
}

static CRASHED: AtomicBool = AtomicBool::new(false);

/// The app thread ended without reporting its exit (`app_thread_gone`): a crash.
pub fn app_thread_crashed() -> bool {
    CRASHED.load(Ordering::Relaxed)
}
