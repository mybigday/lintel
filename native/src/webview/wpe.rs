//! Linux web views on WPE WebKit (2.0 API) with WPEBackend-fdo. WebKit renders off screen and
//! exports each frame: an EGLImage when it renders on the GPU, a shared-memory buffer when it
//! renders in software. The frames go to the render thread (`Msg::WebFrame`), which draws them
//! in the scene like any other node (web_frames.rs) and says when it showed one
//! (`WebCmd::Shown`). Only then may the view draw the next, so pages render at our frame rate
//! and in our frame schedule.
//!
//! Input: the render thread's hit test gives a view its pointer and wheel events
//! (`WebCmd::Pointer`, `WebCmd::Wheel`) and the keyboard focus (`WebCmd::Focus`); the platform
//! loop gives the focused view its keys (`WebViews::key`).
//!
//! Everything here runs on the GTK thread: WPEBackend-fdo serves the web processes from the
//! default GLib main context, which the GTK loop runs.
//!
//! The libraries are loaded with dlopen (`load`), not linked: our WPE build in lib/ next to the
//! addon (design.md §11.11), else the system's (Debian 13, Yocto with meta-webkit). WPE
//! WebKit 2.40 or newer: the 2.0 API.

use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::OnceLock;

use crossbeam_channel::Sender;
use gtk::glib;
use gtk::glib::ffi::{g_free, gboolean, GError, GType, GTRUE};
use gtk::glib::gobject_ffi::{
    g_object_new, g_object_unref, g_signal_connect_data, g_signal_handlers_disconnect_matched,
    GObject, G_SIGNAL_MATCH_DATA,
};

use super::{Config, WebCmd, WEB_ERROR, WEB_LOAD, WEB_LOAD_START, WEB_MESSAGE};

pub mod ime;
use crate::platform::{PHASE_CANCEL, PHASE_DOWN, PHASE_HOVER, PHASE_LEAVE, PHASE_MOVE, PHASE_UP};
use crate::render::Msg;
use crate::scene::Tag;

/// How the page posts to us: a WebKit script message handler.
const POST: &str = "window.webkit.messageHandlers.ipc.postMessage";

/// A frame of a view, for the render thread.
pub enum Frame {
    /// GPU: an EGLImage on the render thread's EGL display. `exported` is the fdo handle that
    /// releases it (`WebCmd::Shown`).
    Egl {
        egl_image: usize,
        exported: usize,
        width: u32,
        height: u32,
    },
    /// Software: a copy of the frame, premultiplied BGRA. The buffer was released already.
    Shm {
        width: i32,
        height: i32,
        stride: usize,
        opaque: bool,
        pixels: Vec<u8>,
    },
}

#[allow(non_camel_case_types)]
mod ffi {
    use std::ffi::c_void;

    pub type Export = unsafe extern "C" fn(*mut c_void, *mut c_void);

    #[repr(C)]
    pub struct EglClient {
        pub export_egl_image: Option<Export>,
        pub export_fdo_egl_image: Option<Export>,
        pub export_shm_buffer: Option<Export>,
        pub reserved0: Option<unsafe extern "C" fn()>,
        pub reserved1: Option<unsafe extern "C" fn()>,
    }

    #[repr(C)]
    pub struct PointerEvent {
        pub kind: u32,
        pub time: u32,
        pub x: i32,
        pub y: i32,
        pub button: u32,
        pub state: u32,
        pub modifiers: u32,
    }

    // libwpe's wpe_input_touch_event_type.
    pub const TOUCH_NULL: u32 = 0;
    pub const TOUCH_DOWN: u32 = 1;
    pub const TOUCH_MOTION: u32 = 2;
    pub const TOUCH_UP: u32 = 3;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct TouchRaw {
        pub kind: u32,
        pub time: u32,
        pub id: i32,
        pub x: i32,
        pub y: i32,
    }

    #[repr(C)]
    pub struct TouchEvent {
        pub touchpoints: *const TouchRaw,
        pub touchpoints_length: u64,
        pub kind: u32,
        pub id: i32,
        pub time: u32,
        pub modifiers: u32,
    }

    #[repr(C)]
    pub struct AxisEvent {
        pub kind: u32,
        pub time: u32,
        pub x: i32,
        pub y: i32,
        pub axis: u32,
        pub value: i32,
        pub modifiers: u32,
    }

    #[repr(C)]
    pub struct Axis2dEvent {
        pub base: AxisEvent,
        pub x_axis: f64,
        pub y_axis: f64,
    }

    #[repr(C)]
    pub struct KeyboardEvent {
        pub time: u32,
        pub key_code: u32,
        pub hardware_key_code: u32,
        pub pressed: bool,
        pub modifiers: u32,
    }

    pub const POINTER_MOTION: u32 = 1;
    pub const POINTER_BUTTON: u32 = 2;
    pub const POINTER_BUTTON1: u32 = 1 << 20;
    /// The five button bits, from `POINTER_BUTTON1`.
    pub const POINTER_BUTTONS: u32 = 0x1f << 20;
    pub const KEY_CONTROL: u32 = 1 << 0;
    pub const KEY_SHIFT: u32 = 1 << 1;
    pub const KEY_ALT: u32 = 1 << 2;
    pub const KEY_META: u32 = 1 << 3;
    pub const AXIS_MOTION_SMOOTH: u32 = 2;
    pub const AXIS_MASK_2D: u32 = 1 << 16;
    pub const STATE_VISIBLE: u32 = 1 << 0;
    pub const STATE_FOCUSED: u32 = 1 << 1;
    pub const STATE_IN_WINDOW: u32 = 1 << 2;
    pub const LOAD_STARTED: u32 = 0;
    pub const LOAD_FINISHED: u32 = 3;
    pub const INJECT_TOP_FRAME: u32 = 1;
    pub const INJECT_ALL_FRAMES: u32 = 0;
    pub const INJECT_AT_DOCUMENT_START: u32 = 0;
    pub const EGL_PLATFORM_SURFACELESS_MESA: u32 = 0x31DD;
    pub const WL_SHM_FORMAT_XRGB8888: u32 = 1;
}

type Obj = *mut c_void;

dl_api! { Api {
    // libwpe
    wpe_loader_init: fn(*const c_char) -> bool;
    wpe_view_backend_dispatch_set_size: fn(Obj, u32, u32);
    wpe_view_backend_dispatch_set_device_scale_factor: fn(Obj, f32);
    wpe_view_backend_add_activity_state: fn(Obj, u32);
    wpe_view_backend_remove_activity_state: fn(Obj, u32);
    wpe_view_backend_dispatch_pointer_event: fn(Obj, *mut ffi::PointerEvent);
    wpe_view_backend_dispatch_axis_event: fn(Obj, *mut ffi::AxisEvent);
    wpe_view_backend_dispatch_touch_event: fn(Obj, *mut ffi::TouchEvent);
    wpe_view_backend_dispatch_keyboard_event: fn(Obj, *mut ffi::KeyboardEvent);

    // WPEBackend-fdo
    wpe_fdo_initialize_for_egl_display: fn(Obj) -> bool;
    wpe_view_backend_exportable_fdo_egl_create: fn(*const ffi::EglClient, Obj, u32, u32) -> Obj;
    wpe_view_backend_exportable_fdo_destroy: fn(Obj);
    wpe_view_backend_exportable_fdo_get_view_backend: fn(Obj) -> Obj;
    wpe_view_backend_exportable_fdo_dispatch_frame_complete: fn(Obj);
    wpe_view_backend_exportable_fdo_egl_dispatch_release_exported_image: fn(Obj, Obj);
    wpe_view_backend_exportable_fdo_egl_dispatch_release_shm_exported_buffer: fn(Obj, Obj);
    wpe_fdo_egl_exported_image_get_width: fn(Obj) -> u32;
    wpe_fdo_egl_exported_image_get_height: fn(Obj) -> u32;
    wpe_fdo_egl_exported_image_get_egl_image: fn(Obj) -> Obj;
    wpe_fdo_shm_exported_buffer_get_shm_buffer: fn(Obj) -> Obj;

    // libwayland-server (the shm buffers fdo exports)
    wl_shm_buffer_get_data: fn(Obj) -> Obj;
    wl_shm_buffer_get_width: fn(Obj) -> i32;
    wl_shm_buffer_get_height: fn(Obj) -> i32;
    wl_shm_buffer_get_stride: fn(Obj) -> i32;
    wl_shm_buffer_get_format: fn(Obj) -> u32;
    wl_shm_buffer_begin_access: fn(Obj);
    wl_shm_buffer_end_access: fn(Obj);

    // EGL (the offscreen backend has no display of its own)
    eglGetPlatformDisplay: fn(u32, Obj, *const isize) -> Obj;
    eglInitialize: fn(Obj, *mut i32, *mut i32) -> u32;

    // WPE WebKit
    webkit_web_view_backend_new: fn(Obj, Option<unsafe extern "C" fn(Obj)>, Obj) -> Obj;
    webkit_web_view_get_type: fn() -> GType;
    webkit_web_context_get_default: fn() -> Obj;
    webkit_web_context_add_path_to_sandbox: fn(Obj, *const c_char, gboolean);
    webkit_settings_new: fn() -> Obj;
    webkit_settings_set_enable_javascript: fn(Obj, gboolean);
    webkit_settings_set_user_agent: fn(Obj, *const c_char);
    webkit_user_content_manager_new: fn() -> Obj;
    webkit_user_script_new:
        fn(*const c_char, u32, u32, *const *const c_char, *const *const c_char) -> Obj;
    webkit_user_script_unref: fn(Obj);
    webkit_user_content_manager_add_script: fn(Obj, Obj);
    webkit_user_content_manager_register_script_message_handler:
        fn(Obj, *const c_char, *const c_char) -> gboolean;
    jsc_value_to_string: fn(Obj) -> *mut c_char;
    webkit_web_view_load_uri: fn(Obj, *const c_char);
    webkit_web_view_load_html: fn(Obj, *const c_char, *const c_char);
    webkit_web_view_get_uri: fn(Obj) -> *const c_char;
    webkit_web_view_reload: fn(Obj);
    webkit_web_view_stop_loading: fn(Obj);
    webkit_web_view_go_back: fn(Obj);
    webkit_web_view_go_forward: fn(Obj);
    webkit_web_view_set_input_method_context: fn(Obj, Obj);
    webkit_input_method_context_get_type: fn() -> GType;
    webkit_input_method_underline_new: fn(u32, u32) -> Obj;
    webkit_hit_test_result_context_is_link: fn(Obj) -> gboolean;
    webkit_hit_test_result_context_is_editable: fn(Obj) -> gboolean;
    webkit_web_view_evaluate_javascript: fn(
        Obj,
        *const c_char,
        isize,
        *const c_char,
        *const c_char,
        Obj,
        Option<unsafe extern "C" fn()>,
        Obj
    );
} }

/// The WebKit and backend libraries of a WPE.
const WEBKIT: &str = "libWPEWebKit-2.0.so.1";
const FDO: &str = "libWPEBackend-fdo-1.0.so.1";

struct Loaded {
    api: Api,
    /// The backend library, for libwpe's loader.
    fdo: CString,
    /// Our build's folder, which the web processes' sandbox must see (it has only the system's
    /// library folders).
    dir: Option<CString>,
    /// Which WPE: for the log.
    from: String,
}

static LOADED: OnceLock<Result<Loaded, String>> = OnceLock::new();

/// Load WPE once: our build in lib/ next to the addon, else the system's. Ok says which.
pub fn load() -> Result<String, String> {
    LOADED
        .get_or_init(|| {
            let mut errors = Vec::new();
            for dir in [bundled_dir(), None] {
                let from = dir
                    .as_ref()
                    .map_or_else(|| "the system's".to_string(), |d| d.display().to_string());
                if dir.as_ref().is_some_and(|d| !d.join(WEBKIT).exists()) {
                    continue;
                }
                let path = |name: &str| {
                    dir.as_ref()
                        .map_or_else(|| name.to_string(), |d| d.join(name).display().to_string())
                };
                let open = || -> Result<Loaded, String> {
                    // WebKit first: its RUNPATH finds the libwpe next to it, which the backend
                    // then shares.
                    let webkit = crate::webview::dlopen(&path(WEBKIT))?;
                    let fdo = crate::webview::dlopen(&path(FDO))?;
                    let egl = crate::webview::dlopen("libEGL.so.1")?;
                    let api = unsafe { Api::load(&[webkit, fdo, egl], "WPE WebKit")? };
                    Ok(Loaded {
                        api,
                        fdo: CString::new(path(FDO)).map_err(|e| e.to_string())?,
                        dir: dir
                            .as_ref()
                            .map(|d| CString::new(d.as_os_str().as_encoded_bytes()))
                            .transpose()
                            .map_err(|e| e.to_string())?,
                        from: from.clone(),
                    })
                };
                match open() {
                    Ok(loaded) => return Ok(loaded),
                    Err(e) => errors.push(format!("{from}: {e}")),
                }
            }
            Err(if errors.is_empty() {
                "WPE WebKit is not installed".into()
            } else {
                format!("WPE WebKit did not load: {}", errors.join("; "))
            })
        })
        .as_ref()
        .map(|l| l.from.clone())
        .map_err(Clone::clone)
}

/// The functions of the WPE that `load` found. Only called once it did (`start`).
fn api() -> &'static Api {
    match LOADED.get() {
        Some(Ok(l)) => &l.api,
        _ => unreachable!("WPE WebKit is not loaded"),
    }
}

/// lib/ in the folder of the addon, where the app ships our WPE build.
fn bundled_dir() -> Option<std::path::PathBuf> {
    crate::os::addon_dir().map(|d| d.join("lib"))
}

/// What the C callbacks of one view need. Boxed: its address is their user data.
struct Hooks {
    tag: Tag,
    /// Tells this view's frames from those of an earlier view of the same node.
    view: u64,
    tx: Sender<Msg>,
    exportable: Cell<*mut c_void>,
    /// The current load failed: as in Electron, it gives onError and no onLoad.
    failed: Cell<bool>,
    /// The cursor of WebKit's hit test (a link, editable text), and the page's CSS `cursor`
    /// under the pointer (`CURSOR_SCRIPT`; `auto` leaves it to the hit test).
    hit_cursor: Cell<Option<&'static str>>,
    css_cursor: Cell<Option<&'static str>>,
}

impl Hooks {
    fn event(&self, kind: u32, a: f64, s: String) {
        let _ = self.tx.send(Msg::Web {
            tag: self.tag,
            kind,
            a,
            s,
        });
    }
}

struct View {
    web: *mut c_void,
    content: *mut c_void,
    backend: *mut c_void,
    hooks: Box<Hooks>,
    /// Its input method context (`ime`), or null.
    ime: *mut c_void,
    config: Config,
    size: (u32, u32),
    /// Its place in the window, logical px.
    origin: [f32; 2],
    scale: f32,
    visible: bool,
    /// The buttons held, as WPE pointer modifiers (`POINTER_BUTTON1 << (n - 1)`).
    buttons: u32,
    /// The touch points down, by slot (pointer id - 1), as libwpe takes them: every point with
    /// each event, as cog keeps them.
    touches: [ffi::TouchRaw; TOUCH_SLOTS],
}

/// Touch points a view follows at once; more fingers than that are left out.
const TOUCH_SLOTS: usize = 10;

#[derive(Default)]
pub struct WebViews {
    /// The render thread's channel (from `Gpu`).
    tx: Option<Sender<Msg>>,
    views: HashMap<Tag, View>,
    /// None until the render thread's `Gpu`; then whether WPE started.
    started: Option<Result<(), String>>,
    /// Commands that came before `Gpu`.
    waiting: Vec<WebCmd>,
    focus: Option<Tag>,
    next_view: u64,
}

impl WebViews {
    /// The views of a render thread that ended (its window closed) go.
    pub fn clear(&mut self) {
        self.views.clear();
        self.focus = None;
        self.tx = None;
        self.started = None;
    }

    pub fn apply(&mut self, cmd: WebCmd) {
        match cmd {
            WebCmd::Gpu { egl_display, tx } => {
                self.clear();
                self.tx = Some(tx);
                self.started = Some(start(egl_display));
                for cmd in std::mem::take(&mut self.waiting) {
                    self.apply(cmd);
                }
            }
            cmd if self.started.is_none() => self.waiting.push(cmd),
            WebCmd::Config { tag, json } => self.config(tag, Config::parse(&json)),
            WebCmd::Bounds {
                tag,
                rect,
                visible,
                scale,
            } => {
                if let Some(v) = self.views.get_mut(&tag) {
                    v.place(rect, visible, scale);
                }
            }
            WebCmd::Command { tag, name, strs } => {
                if let Some(v) = self.views.get(&tag) {
                    v.command(&name, &strs);
                }
            }
            WebCmd::Remove { tag } => {
                self.views.remove(&tag);
                if self.focus == Some(tag) {
                    self.focus = None;
                    ime::set_focus(None);
                }
                // It may have been under the pointer, with its cursor.
                crate::platform::web_cursor(None);
            }
            WebCmd::Pointer {
                tag,
                phase,
                id,
                x,
                y,
                mods,
            } => {
                if let Some(v) = self.views.get_mut(&tag) {
                    if id == 0 {
                        v.pointer(phase, x, y, mods);
                    } else {
                        v.touch(phase, id, x, y, mods);
                    }
                }
            }
            WebCmd::Button {
                tag,
                button,
                down,
                x,
                y,
                mods,
            } => {
                if let Some(v) = self.views.get_mut(&tag) {
                    v.button(button, down, x, y, mods);
                }
            }
            WebCmd::Wheel {
                tag,
                x,
                y,
                dx,
                dy,
                mods,
            } => {
                if let Some(v) = self.views.get(&tag) {
                    v.wheel(x, y, dx, dy, mods);
                }
            }
            WebCmd::Focus(tag) => self.set_focus(tag),
            // `injectIme` while a page field takes the input method (lib.rs).
            WebCmd::Ime(crate::text_input::Ime::Preedit(text, caret)) => {
                // The caret comes in bytes, as for the scene's text inputs.
                let caret = caret.map_or(text.chars().count(), |b| {
                    text.char_indices().take_while(|&(i, _)| i < b).count()
                });
                ime::preedit(&text, caret);
            }
            WebCmd::Ime(crate::text_input::Ime::Commit(text)) => ime::commit(&text),
            WebCmd::Key { keysym, pressed } => {
                self.key(keysym, 0, pressed, 0);
            }
            WebCmd::Shown { tag, view, release } => {
                if let Some(v) = self.views.get(&tag).filter(|v| v.hooks.view == view) {
                    let e = v.hooks.exportable.get();
                    unsafe {
                        if release != 0 {
                            (api().wpe_view_backend_exportable_fdo_egl_dispatch_release_exported_image)(
                                e,
                                release as *mut c_void,
                            );
                        }
                        (api().wpe_view_backend_exportable_fdo_dispatch_frame_complete)(e);
                    }
                }
            }
        }
    }

    /// A key for the focused view: an X keysym, the hardware keycode, WPE modifier bits.
    /// False when no view has the focus.
    pub fn key(&self, keysym: u32, hardware: u32, pressed: bool, modifiers: u32) -> bool {
        let Some(v) = self.focus.and_then(|t| self.views.get(&t)) else {
            return false;
        };
        let mut e = ffi::KeyboardEvent {
            time: now_ms(),
            key_code: keysym,
            hardware_key_code: hardware,
            pressed,
            modifiers,
        };
        unsafe { (api().wpe_view_backend_dispatch_keyboard_event)(v.backend, &mut e) };
        true
    }

    fn set_focus(&mut self, tag: Option<Tag>) {
        if self.focus == tag {
            return;
        }
        if let Some(v) = self.focus.and_then(|t| self.views.get(&t)) {
            unsafe {
                (api().wpe_view_backend_remove_activity_state)(v.backend, ffi::STATE_FOCUSED)
            };
        }
        self.focus = tag.filter(|t| self.views.contains_key(t));
        if let Some(v) = self.focus.and_then(|t| self.views.get(&t)) {
            unsafe { (api().wpe_view_backend_add_activity_state)(v.backend, ffi::STATE_FOCUSED) };
        }
        ime::set_focus(self.focus);
    }

    fn config(&mut self, tag: Tag, config: Config) {
        if let Some(v) = self.views.get_mut(&tag) {
            if v.config == config {
                return;
            }
            if v.config.same_view(&config) {
                if (&v.config.uri, &v.config.html) != (&config.uri, &config.html) {
                    load_page(v.web, &config);
                }
                v.config = config;
                return;
            }
        }
        let old = self.views.remove(&tag);
        let Some(tx) = self.tx.clone() else {
            return;
        };
        if let Some(Err(e)) = &self.started {
            let _ = tx.send(Msg::Web {
                tag,
                kind: WEB_ERROR,
                a: -1.0,
                s: e.clone(),
            });
            return;
        }
        self.next_view += 1;
        let mut v = View::new(tag, self.next_view, tx, config);
        if let Some(old) = old {
            let (w, h) = old.size;
            let [x, y] = old.origin;
            v.place([x, y, w as f32, h as f32], old.visible, old.scale);
        }
        self.views.insert(tag, v);
        if self.focus == Some(tag) {
            self.focus = None;
            self.set_focus(Some(tag));
        }
    }
}

/// Start WPE on `egl_display` (the render thread's), or on a surfaceless display of our own
/// when the render thread has none: the views then render in software.
fn start(egl_display: usize) -> Result<(), String> {
    static STARTED: OnceLock<Result<(), String>> = OnceLock::new();
    STARTED
        .get_or_init(|| unsafe {
            load()?;
            let Some(Ok(loaded)) = LOADED.get() else {
                unreachable!("loaded")
            };
            check_sandbox()?;
            let display = if egl_display != 0 {
                egl_display as *mut c_void
            } else {
                let d = (api().eglGetPlatformDisplay)(
                    ffi::EGL_PLATFORM_SURFACELESS_MESA,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                );
                if d.is_null()
                    || (api().eglInitialize)(d, std::ptr::null_mut(), std::ptr::null_mut()) == 0
                {
                    return Err("WPE: no EGL display".into());
                }
                d
            };
            if let Some(dir) = &loaded.dir {
                let context = (api().webkit_web_context_get_default)();
                (api().webkit_web_context_add_path_to_sandbox)(context, dir.as_ptr(), GTRUE);
            }
            if !(api().wpe_loader_init)(loaded.fdo.as_ptr()) {
                return Err("WPE: WPEBackend-fdo not found".into());
            }
            if !(api().wpe_fdo_initialize_for_egl_display)(display) {
                return Err("WPE: WPEBackend-fdo did not start on the EGL display".into());
            }
            Ok(())
        })
        .clone()
}

/// WebKit runs its web processes in a bubblewrap sandbox, and stops the whole process when
/// bubblewrap cannot start one: where it is missing, or where unprivileged user namespaces are
/// blocked (Docker, a restrictive AppArmor policy). So try bubblewrap first with the
/// namespaces WebKit asks for. If it fails, WebKit does not start: each view reports the reason
/// (`onError`) and stays empty, and the app goes on. The sandbox is never turned off here: an
/// app that accepts web content without it sets WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS itself
/// (WebKit's own switch), before its first web view.
fn check_sandbox() -> Result<(), String> {
    const DISABLE: &str = "WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS";
    if std::env::var_os(DISABLE).is_some() {
        eprintln!("[lintel] web views: no WebKit sandbox ({DISABLE} is set)");
        return Ok(());
    }
    let probe = std::process::Command::new("/usr/bin/bwrap")
        .args([
            "--unshare-uts",
            "--unshare-pid",
            "--unshare-ipc",
            "--unshare-net",
        ])
        .args(["--new-session", "--die-with-parent", "--ro-bind", "/", "/"])
        .args(["--dev", "/dev", "--proc", "/proc", "--", "/bin/true"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .output();
    let failure = match probe {
        Ok(out) if out.status.success() => return Ok(()),
        Ok(out) => String::from_utf8_lossy(&out.stderr).trim().to_string(),
        Err(e) => format!("/usr/bin/bwrap: {e}"),
    };
    let message = format!(
        "WPE: the WebKit sandbox cannot start (bubblewrap: {failure}). Web views stay empty; \
         to run them without the sandbox, set {DISABLE}=1 before the first web view"
    );
    eprintln!("[lintel] web views: {message}");
    Err(message)
}

static CLIENT: ffi::EglClient = ffi::EglClient {
    export_egl_image: None,
    export_fdo_egl_image: Some(on_egl_image),
    export_shm_buffer: Some(on_shm_buffer),
    reserved0: None,
    reserved1: None,
};

impl View {
    fn new(tag: Tag, view: u64, tx: Sender<Msg>, config: Config) -> View {
        let hooks = Box::new(Hooks {
            tag,
            view,
            tx,
            exportable: Cell::new(std::ptr::null_mut()),
            failed: Cell::new(false),
            hit_cursor: Cell::new(None),
            css_cursor: Cell::new(None),
        });
        let data = &*hooks as *const Hooks as *mut c_void;
        let size = (300, 150);
        unsafe {
            let exportable =
                (api().wpe_view_backend_exportable_fdo_egl_create)(&CLIENT, data, size.0, size.1);
            hooks.exportable.set(exportable);
            let backend = (api().wpe_view_backend_exportable_fdo_get_view_backend)(exportable);
            let view_backend =
                (api().webkit_web_view_backend_new)(backend, Some(destroy_exportable), exportable);

            let settings = (api().webkit_settings_new)();
            (api().webkit_settings_set_enable_javascript)(settings, config.javascript as gboolean);
            if let Some(ua) = config.user_agent.as_deref().and_then(c_string) {
                (api().webkit_settings_set_user_agent)(settings, ua.as_ptr());
            }

            let content = (api().webkit_user_content_manager_new)();
            if let Some(src) = c_string(&config.init_script(POST)) {
                let script = (api().webkit_user_script_new)(
                    src.as_ptr(),
                    ffi::INJECT_TOP_FRAME,
                    ffi::INJECT_AT_DOCUMENT_START,
                    std::ptr::null(),
                    std::ptr::null(),
                );
                (api().webkit_user_content_manager_add_script)(content, script);
                (api().webkit_user_script_unref)(script);
            }
            (api().webkit_user_content_manager_register_script_message_handler)(
                content,
                c"ipc".as_ptr(),
                std::ptr::null(),
            );
            let script = (api().webkit_user_script_new)(
                CURSOR_SCRIPT.as_ptr(),
                ffi::INJECT_ALL_FRAMES,
                ffi::INJECT_AT_DOCUMENT_START,
                std::ptr::null(),
                std::ptr::null(),
            );
            (api().webkit_user_content_manager_add_script)(content, script);
            (api().webkit_user_script_unref)(script);
            (api().webkit_user_content_manager_register_script_message_handler)(
                content,
                c"lintelCursor".as_ptr(),
                std::ptr::null(),
            );
            connect(
                content,
                c"script-message-received::lintelCursor",
                on_cursor_message as *const (),
                data,
            );
            connect(
                content,
                c"script-message-received::ipc",
                on_script_message as *const (),
                data,
            );

            let web = g_object_new(
                (api().webkit_web_view_get_type)(),
                c"backend".as_ptr(),
                view_backend,
                c"settings".as_ptr(),
                settings,
                c"user-content-manager".as_ptr(),
                content,
                std::ptr::null::<c_char>(),
            ) as *mut c_void;
            g_object_unref(settings as *mut GObject);
            connect(web, c"load-changed", on_load_changed as *const (), data);
            connect(web, c"load-failed", on_load_failed as *const (), data);
            connect(
                web,
                c"mouse-target-changed",
                on_mouse_target as *const (),
                data,
            );
            let ime = ime::create(tag);
            if !ime.is_null() {
                (api().webkit_web_view_set_input_method_context)(web, ime);
            }
            (api().wpe_view_backend_add_activity_state)(backend, ffi::STATE_IN_WINDOW);
            load_page(web, &config);
            View {
                web,
                content,
                backend,
                hooks,
                ime,
                config,
                size,
                origin: [0.0; 2],
                scale: 1.0,
                visible: false,
                buttons: 0,
                touches: [ffi::TouchRaw::default(); TOUCH_SLOTS],
            }
        }
    }

    fn place(&mut self, rect: [f32; 4], visible: bool, scale: f32) {
        self.origin = [rect[0], rect[1]];
        if !self.ime.is_null() {
            ime::place(self.ime, self.origin);
        }
        let size = (
            (rect[2].round() as u32).max(1),
            (rect[3].round() as u32).max(1),
        );
        let visible = visible && rect[2] >= 1.0 && rect[3] >= 1.0;
        unsafe {
            if scale != self.scale {
                self.scale = scale;
                (api().wpe_view_backend_dispatch_set_device_scale_factor)(self.backend, scale);
            }
            if size != self.size {
                self.size = size;
                (api().wpe_view_backend_dispatch_set_size)(self.backend, size.0, size.1);
            }
            if visible != self.visible {
                self.visible = visible;
                // A hidden view stops rendering, as a hidden browser tab does.
                if visible {
                    (api().wpe_view_backend_add_activity_state)(self.backend, ffi::STATE_VISIBLE);
                } else {
                    (api().wpe_view_backend_remove_activity_state)(
                        self.backend,
                        ffi::STATE_VISIBLE,
                    );
                }
            }
        }
    }

    fn pointer(&mut self, phase: u32, x: f32, y: f32, mods: u32) {
        let mut e = ffi::PointerEvent {
            kind: ffi::POINTER_MOTION,
            time: now_ms(),
            x: x.round() as i32,
            y: y.round() as i32,
            button: 0,
            state: 0,
            modifiers: key_modifiers(mods) | self.buttons,
        };
        match phase {
            PHASE_DOWN => {
                self.send_pointer(&mut e);
                self.press(&mut e, WPE_BUTTON_PRIMARY, true);
            }
            PHASE_MOVE | PHASE_HOVER => self.send_pointer(&mut e),
            PHASE_UP | PHASE_CANCEL => self.press(&mut e, WPE_BUTTON_PRIMARY, false),
            // libwpe has no leave event: a move outside the page gives the page's `mouseleave`
            // and ends `:hover`, and WebKit's hit test (`mouse-target-changed`) the cursor.
            PHASE_LEAVE => {
                e.x = -1;
                e.y = -1;
                self.send_pointer(&mut e);
            }
            _ => {}
        }
    }

    /// A touch (pointer id 1 and up). WebKit gives the page touch events and, for what the page
    /// does not take, its own gestures: a tap clicks, a drag scrolls (with momentum), as in a
    /// browser on a touch screen.
    fn touch(&mut self, phase: u32, id: u32, x: f32, y: f32, mods: u32) {
        let slot = id as usize - 1;
        if slot >= TOUCH_SLOTS {
            return;
        }
        let kind = match phase {
            PHASE_DOWN => ffi::TOUCH_DOWN,
            PHASE_MOVE => ffi::TOUCH_MOTION,
            PHASE_UP | PHASE_CANCEL => ffi::TOUCH_UP,
            _ => return,
        };
        // A move or an end of a point the view did not see go down (it went down elsewhere).
        if kind != ffi::TOUCH_DOWN && self.touches[slot].kind == ffi::TOUCH_NULL {
            return;
        }
        let point = ffi::TouchRaw {
            kind,
            time: now_ms(),
            id: slot as i32,
            x: x.round() as i32,
            y: y.round() as i32,
        };
        self.touches[slot] = point;
        let mut e = ffi::TouchEvent {
            touchpoints: self.touches.as_ptr(),
            touchpoints_length: TOUCH_SLOTS as u64,
            kind,
            id: point.id,
            time: point.time,
            modifiers: key_modifiers(mods),
        };
        unsafe { (api().wpe_view_backend_dispatch_touch_event)(self.backend, &mut e) };
        if kind == ffi::TOUCH_UP {
            self.touches[slot] = ffi::TouchRaw::default();
        }
    }

    /// A middle or secondary button (`platform::BUTTON_*`) down or up.
    fn button(&mut self, button: u32, down: bool, x: f32, y: f32, mods: u32) {
        let button = match button {
            crate::platform::BUTTON_MIDDLE => WPE_BUTTON_MIDDLE,
            crate::platform::BUTTON_SECONDARY => WPE_BUTTON_SECONDARY,
            _ => return,
        };
        let mut e = ffi::PointerEvent {
            kind: ffi::POINTER_MOTION,
            time: now_ms(),
            x: x.round() as i32,
            y: y.round() as i32,
            button: 0,
            state: 0,
            modifiers: key_modifiers(mods) | self.buttons,
        };
        if down {
            self.send_pointer(&mut e);
        }
        self.press(&mut e, button, down);
    }

    /// Send a button event made from the motion event `e`. Its modifiers carry the buttons
    /// held after it, as the DOM's `buttons`.
    fn press(&mut self, e: &mut ffi::PointerEvent, button: u32, down: bool) {
        let bit = ffi::POINTER_BUTTON1 << (button - 1);
        if down {
            self.buttons |= bit;
        } else {
            self.buttons &= !bit;
        }
        e.kind = ffi::POINTER_BUTTON;
        e.button = button;
        e.state = down as u32;
        e.modifiers = e.modifiers & !ffi::POINTER_BUTTONS | self.buttons;
        self.send_pointer(e);
    }

    fn send_pointer(&self, e: &mut ffi::PointerEvent) {
        unsafe { (api().wpe_view_backend_dispatch_pointer_event)(self.backend, e) }
    }

    fn wheel(&self, x: f32, y: f32, dx: f32, dy: f32, mods: u32) {
        // WebKit's wheel deltas point the other way: positive scrolls up and left.
        let mut e = ffi::Axis2dEvent {
            base: ffi::AxisEvent {
                kind: ffi::AXIS_MASK_2D | ffi::AXIS_MOTION_SMOOTH,
                time: now_ms(),
                x: x.round() as i32,
                y: y.round() as i32,
                axis: 0,
                value: 0,
                modifiers: key_modifiers(mods),
            },
            x_axis: -dx as f64,
            y_axis: -dy as f64,
        };
        unsafe { (api().wpe_view_backend_dispatch_axis_event)(self.backend, &mut e.base) };
    }

    fn command(&self, name: &str, strs: &[String]) {
        let arg = strs.first().map(String::as_str).unwrap_or("");
        unsafe {
            match name {
                "goBack" => (api().webkit_web_view_go_back)(self.web),
                "goForward" => (api().webkit_web_view_go_forward)(self.web),
                "reload" => (api().webkit_web_view_reload)(self.web),
                "stopLoading" => (api().webkit_web_view_stop_loading)(self.web),
                "postMessage" => evaluate(self.web, &super::post_message_script(arg)),
                "injectJavaScript" => evaluate(self.web, arg),
                // The keys go to the view that the render thread focused (`WebCmd::Focus`).
                // No engine API clears only the history; react-native-webview's clearHistory is
                // Android-only too.
                _ => {}
            }
        }
    }
}

/// libwpe's button numbers (WebKit's `WebEventFactory`): 1 primary, 2 secondary, 3 middle.
const WPE_BUTTON_PRIMARY: u32 = 1;
const WPE_BUTTON_SECONDARY: u32 = 2;
const WPE_BUTTON_MIDDLE: u32 = 3;

/// The modifier keys (`text_input::MOD_*`) as WPE's.
fn key_modifiers(mods: u32) -> u32 {
    use crate::text_input::{MOD_ALT, MOD_CTRL, MOD_META, MOD_SHIFT};
    [
        (MOD_CTRL, ffi::KEY_CONTROL),
        (MOD_SHIFT, ffi::KEY_SHIFT),
        (MOD_ALT, ffi::KEY_ALT),
        (MOD_META, ffi::KEY_META),
    ]
    .iter()
    .filter(|(m, _)| mods & m != 0)
    .fold(0, |bits, (_, b)| bits | b)
}

impl Drop for View {
    fn drop(&mut self) {
        let data = &*self.hooks as *const Hooks as *mut c_void;
        unsafe {
            for obj in [self.web, self.content] {
                g_signal_handlers_disconnect_matched(
                    obj as *mut GObject,
                    G_SIGNAL_MATCH_DATA,
                    0,
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    data,
                );
            }
            // The view owns its backend, whose notify destroys the exportable.
            g_object_unref(self.web as *mut GObject);
            g_object_unref(self.content as *mut GObject);
            if !self.ime.is_null() {
                ime::remove(self.ime);
                g_object_unref(self.ime as *mut GObject);
            }
        }
    }
}

fn load_page(web: *mut c_void, config: &Config) {
    unsafe {
        match (&config.uri, &config.html) {
            (Some(uri), _) => {
                if let Some(uri) = c_string(uri) {
                    (api().webkit_web_view_load_uri)(web, uri.as_ptr());
                }
            }
            (None, Some(html)) => {
                if let Some(html) = c_string(html) {
                    (api().webkit_web_view_load_html)(web, html.as_ptr(), std::ptr::null());
                }
            }
            (None, None) => (api().webkit_web_view_load_uri)(web, c"about:blank".as_ptr()),
        }
    }
}

unsafe fn evaluate(web: *mut c_void, script: &str) {
    if let Some(script) = c_string(script) {
        (api().webkit_web_view_evaluate_javascript)(
            web,
            script.as_ptr(),
            -1,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null_mut(),
            None,
            std::ptr::null_mut(),
        );
    }
}

/// A C string, or None for text with a NUL in it.
fn c_string(s: &str) -> Option<CString> {
    CString::new(s).ok()
}

fn now_ms() -> u32 {
    (glib::monotonic_time() / 1000) as u32
}

unsafe fn connect(obj: *mut c_void, signal: &CStr, handler: *const (), data: *mut c_void) {
    g_signal_connect_data(
        obj as *mut GObject,
        signal.as_ptr(),
        Some(std::mem::transmute::<*const (), unsafe extern "C" fn()>(
            handler,
        )),
        data,
        None,
        0,
    );
}

unsafe fn hooks<'a>(data: *mut c_void) -> &'a Hooks {
    &*(data as *const Hooks)
}

unsafe extern "C" fn destroy_exportable(exportable: *mut c_void) {
    (api().wpe_view_backend_exportable_fdo_destroy)(exportable);
}

unsafe extern "C" fn on_egl_image(data: *mut c_void, image: *mut c_void) {
    let h = hooks(data);
    let frame = Frame::Egl {
        egl_image: (api().wpe_fdo_egl_exported_image_get_egl_image)(image) as usize,
        exported: image as usize,
        width: (api().wpe_fdo_egl_exported_image_get_width)(image),
        height: (api().wpe_fdo_egl_exported_image_get_height)(image),
    };
    let sent = h.tx.send(Msg::WebFrame {
        tag: h.tag,
        view: h.view,
        frame,
    });
    if sent.is_err() {
        (api().wpe_view_backend_exportable_fdo_egl_dispatch_release_exported_image)(
            h.exportable.get(),
            image,
        );
    }
}

unsafe extern "C" fn on_shm_buffer(data: *mut c_void, buffer: *mut c_void) {
    let h = hooks(data);
    let shm = (api().wpe_fdo_shm_exported_buffer_get_shm_buffer)(buffer);
    let (width, height) = (
        (api().wl_shm_buffer_get_width)(shm),
        (api().wl_shm_buffer_get_height)(shm),
    );
    let stride = (api().wl_shm_buffer_get_stride)(shm) as usize;
    (api().wl_shm_buffer_begin_access)(shm);
    let src = (api().wl_shm_buffer_get_data)(shm) as *const u8;
    let pixels = std::slice::from_raw_parts(src, stride * height.max(0) as usize).to_vec();
    (api().wl_shm_buffer_end_access)(shm);
    let opaque = (api().wl_shm_buffer_get_format)(shm) == ffi::WL_SHM_FORMAT_XRGB8888;
    (api().wpe_view_backend_exportable_fdo_egl_dispatch_release_shm_exported_buffer)(
        h.exportable.get(),
        buffer,
    );
    let _ = h.tx.send(Msg::WebFrame {
        tag: h.tag,
        view: h.view,
        frame: Frame::Shm {
            width,
            height,
            stride,
            opaque,
            pixels,
        },
    });
}

unsafe extern "C" fn on_load_changed(web: *mut c_void, event: u32, data: *mut c_void) {
    let h = hooks(data);
    let uri = || {
        let p = (api().webkit_web_view_get_uri)(web);
        if p.is_null() {
            String::new()
        } else {
            CStr::from_ptr(p).to_string_lossy().into_owned()
        }
    };
    match event {
        ffi::LOAD_STARTED => {
            h.failed.set(false);
            h.event(WEB_LOAD_START, 0.0, uri());
        }
        ffi::LOAD_FINISHED if !h.failed.get() => h.event(WEB_LOAD, 0.0, uri()),
        _ => {}
    }
}

/// libwpe does not give the page's CSS `cursor`: this script sends it, when it changes under
/// the pointer, in every frame. `auto` (the default) leaves it to WebKit's hit test.
const CURSOR_SCRIPT: &CStr = c"(() => {
  const handler = window.webkit && window.webkit.messageHandlers.lintelCursor
  if (!handler) return
  // Again for another element too: the pointer may come back from a frame that sent its own.
  let last = 'auto'
  let lastTarget = null
  addEventListener('mousemove', (e) => {
    let cursor = 'auto'
    try {
      if (e.target instanceof Element) cursor = getComputedStyle(e.target).cursor || 'auto'
    } catch (_) {}
    if (cursor === last && e.target === lastTarget) return
    last = cursor
    lastTarget = e.target
    handler.postMessage(cursor)
  }, { capture: true, passive: true })
})()";

/// The CSS cursor names that the window can show (GDK's names are CSS's). `default` is the
/// arrow even on a link; `auto` and unknown names leave it to the hit test.
const CSS_CURSORS: &[&str] = &[
    "default",
    "none",
    "context-menu",
    "help",
    "pointer",
    "progress",
    "wait",
    "cell",
    "crosshair",
    "text",
    "vertical-text",
    "alias",
    "copy",
    "move",
    "no-drop",
    "not-allowed",
    "grab",
    "grabbing",
    "all-scroll",
    "col-resize",
    "row-resize",
    "n-resize",
    "e-resize",
    "s-resize",
    "w-resize",
    "ne-resize",
    "nw-resize",
    "se-resize",
    "sw-resize",
    "ew-resize",
    "ns-resize",
    "nesw-resize",
    "nwse-resize",
    "zoom-in",
    "zoom-out",
];

/// The page's cursor: its CSS one, else the hit test's.
fn show_cursor(h: &Hooks) {
    crate::platform::web_cursor(h.css_cursor.get().or(h.hit_cursor.get()));
}

unsafe extern "C" fn on_cursor_message(_m: *mut c_void, value: *mut c_void, data: *mut c_void) {
    let h = hooks(data);
    let s = (api().jsc_value_to_string)(value);
    if s.is_null() {
        return;
    }
    // `url(...) 4 4, pointer`: the last name is the fallback, which is what can be shown.
    let text = CStr::from_ptr(s).to_string_lossy().into_owned();
    g_free(s as *mut c_void);
    let name = text.rsplit(',').next().unwrap_or("").trim();
    h.css_cursor
        .set(CSS_CURSORS.iter().find(|c| **c == name).copied());
    show_cursor(h);
}

/// What is under the pointer in the page changed: WebKit's hit test gives the hand on a link and
/// the text cursor on editable text (what CSS `auto` means there).
unsafe extern "C" fn on_mouse_target(
    _web: *mut c_void,
    hit: *mut c_void,
    _modifiers: u32,
    data: *mut c_void,
) {
    let cursor = if hit.is_null() {
        None
    } else if (api().webkit_hit_test_result_context_is_link)(hit) != 0 {
        Some("pointer")
    } else if (api().webkit_hit_test_result_context_is_editable)(hit) != 0 {
        Some("text")
    } else {
        None
    };
    let h = hooks(data);
    h.hit_cursor.set(cursor);
    show_cursor(h);
}

unsafe extern "C" fn on_load_failed(
    _web: *mut c_void,
    _event: u32,
    uri: *const c_char,
    error: *mut GError,
    data: *mut c_void,
) -> gboolean {
    let h = hooks(data);
    h.failed.set(true);
    let uri = if uri.is_null() {
        String::new()
    } else {
        CStr::from_ptr(uri).to_string_lossy().into_owned()
    };
    let (code, message) = if error.is_null() {
        (0, String::new())
    } else {
        let e = &*error;
        (
            e.code,
            CStr::from_ptr(e.message).to_string_lossy().into_owned(),
        )
    };
    h.event(WEB_ERROR, code as f64, format!("{message} ({uri})"));
    // Handled: no WebKit error page, the view stays blank as in Electron.
    GTRUE
}

unsafe extern "C" fn on_script_message(_m: *mut c_void, value: *mut c_void, data: *mut c_void) {
    let h = hooks(data);
    let s = (api().jsc_value_to_string)(value);
    if s.is_null() {
        return;
    }
    let text = CStr::from_ptr(s).to_string_lossy().into_owned();
    g_free(s as *mut c_void);
    h.event(WEB_MESSAGE, 0.0, text);
}
