//! Web views (react-native-webview). A view lives on the platform thread; the
//! render thread sends it its settings, its box and the commands (`WebCmd`), and the view sends
//! its events back (`Msg::Web`). Two engines:
//!
//! - os.rs: the OS web view as a widget over the scene: wry on Windows and macOS (WebView2,
//!   WKWebView), WebKitGTK on Linux.
//! - wpe.rs (Linux): WPE WebKit renders off screen; its frames go to the render thread, which
//!   draws them in the scene like any other node (web_frames.rs), and sends it the input.
//!
//! Linux has both and loads neither at build time: the first view picks one (`wpe()`).
//!
//! The page API is react-native-webview's:
//! `window.ReactNativeWebView.postMessage(data)` reaches `onMessage`, `postMessage(data)` from
//! the app arrives as a `message` event on `window`.

use serde_json::Value;

use crate::scene::Tag;

#[cfg(all(feature = "winit", target_os = "linux"))]
compile_error!("the web views on Linux need the GTK loop: build the winit loop without them");

/// Linux: a table of C functions taken with dlsym from libraries the engine loaded (the
/// engines are not linked: os/webkitgtk.rs, wpe.rs).
#[cfg(target_os = "linux")]
macro_rules! dl_api {
    ($api:ident { $($name:ident: fn($($arg:ty),*) $(-> $ret:ty)?;)* }) => {
        #[allow(non_snake_case)]
        struct $api {
            $($name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)*
        }

        impl $api {
            /// Each function from the first of `handles` that has it.
            ///
            /// # Safety
            /// `handles` are dlopen handles of the libraries whose functions have the C
            /// signatures above.
            unsafe fn load(handles: &[*mut std::ffi::c_void], library: &str) -> Result<Self, String> {
                Ok(Self {
                    $($name: {
                        let symbol = concat!(stringify!($name), "\0");
                        let p = handles
                            .iter()
                            .map(|h| unsafe { libc::dlsym(*h, symbol.as_ptr().cast()) })
                            .find(|p| !p.is_null())
                            .ok_or_else(|| format!("{library} has no {}", stringify!($name)))?;
                        unsafe {
                            std::mem::transmute::<
                                *mut std::ffi::c_void,
                                unsafe extern "C" fn($($arg),*) $(-> $ret)?,
                            >(p)
                        }
                    },)*
                })
            }
        }
    };
}

/// Linux: dlopen a library (a file name, or a path), or the loader's error. The handle stays
/// open: the views use the library until the process ends.
#[cfg(target_os = "linux")]
fn dlopen(library: &str) -> Result<*mut std::ffi::c_void, String> {
    let name =
        std::ffi::CString::new(library).map_err(|_| format!("{library}: NUL in the name"))?;
    let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if !handle.is_null() {
        return Ok(handle);
    }
    let e = unsafe { libc::dlerror() };
    Err(if e.is_null() {
        format!("{library}: not loaded")
    } else {
        unsafe { std::ffi::CStr::from_ptr(e) }
            .to_string_lossy()
            .into_owned()
    })
}

mod os;
pub use os::WebViews;

#[cfg(wpe)]
mod wpe;
#[cfg(wpe)]
pub use wpe::{ime as wpe_ime, Frame, WebViews as WpeViews};

/// Linux: whether the views are WPE WebKit's (else WebKitGTK's). Chosen once, when the first
/// view is made (the render thread and the platform thread both ask): our WPE build in lib/
/// next to the addon, else the system's WPE WebKit 2.0, else WebKitGTK. The environment
/// variable LINTEL_WEBVIEW_ENGINE (`wpe` or `webkitgtk`) chooses one.
#[cfg(wpe)]
pub fn wpe() -> bool {
    static WPE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *WPE.get_or_init(|| {
        let forced = std::env::var("LINTEL_WEBVIEW_ENGINE").unwrap_or_default();
        if forced == "webkitgtk" {
            eprintln!("[lintel] web views: WebKitGTK (LINTEL_WEBVIEW_ENGINE)");
            return false;
        }
        match wpe::load() {
            Ok(from) => {
                eprintln!("[lintel] web views: WPE WebKit ({from})");
                true
            }
            // The views report why WPE did not load.
            Err(_) if forced == "wpe" => true,
            Err(e) => {
                eprintln!("[lintel] web views: WebKitGTK ({e})");
                false
            }
        }
    })
}

/// Event kinds of `Msg::Web` (and of the `WEB` event to JS: src/renderer/events.js).
pub const WEB_LOAD_START: u32 = 1;
pub const WEB_LOAD: u32 = 2;
pub const WEB_MESSAGE: u32 = 3;
pub const WEB_ERROR: u32 = 4;

pub enum WebCmd {
    /// New settings (`webConfig` JSON) for the view of a node; makes the view.
    Config {
        tag: Tag,
        json: String,
    },
    /// The node's box in window coordinates (logical px), whether it shows, and the window's
    /// device scale.
    Bounds {
        tag: Tag,
        rect: [f32; 4],
        visible: bool,
        #[cfg_attr(not(wpe), allow(dead_code))]
        scale: f32,
    },
    /// A ref method: goBack, goForward, reload, stopLoading, postMessage, injectJavaScript,
    /// requestFocus, clearHistory.
    Command {
        tag: Tag,
        name: String,
        strs: Vec<String>,
    },
    Remove {
        tag: Tag,
    },
    /// WPE: the render thread's EGL display (0: none, the offscreen backend) and its channel.
    /// The views are made once these are known; they do not need a window.
    #[cfg(wpe)]
    Gpu {
        egl_display: usize,
        tx: crossbeam_channel::Sender<crate::render::Msg>,
    },
    /// WPE: a pointer event the scene's hit test gave to a view (`platform::PHASE_*`), at
    /// (x, y) in the view (logical px). `id`: 0 the mouse, 1 and up a touch.
    #[cfg(wpe)]
    Pointer {
        tag: Tag,
        phase: u32,
        id: u32,
        x: f32,
        y: f32,
        mods: u32,
    },
    /// WPE: a middle or secondary button (`platform::BUTTON_*`) down or up over a view.
    #[cfg(wpe)]
    Button {
        tag: Tag,
        button: u32,
        down: bool,
        x: f32,
        y: f32,
        mods: u32,
    },
    /// WPE: a wheel or touchpad scroll over a view, in logical px (positive: down, right).
    #[cfg(wpe)]
    Wheel {
        tag: Tag,
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        mods: u32,
    },
    /// WPE: the view that takes the keys, or none.
    #[cfg(wpe)]
    Focus(Option<Tag>),
    /// WPE: a key for the focused view (an X keysym), from the render thread: a key that
    /// reached it, not the platform loop (`injectKey`).
    #[cfg(wpe)]
    Key {
        keysym: u32,
        pressed: bool,
    },
    /// WPE: an input method preedit or commit for the page field that takes it (`injectIme`).
    #[cfg(wpe)]
    Ime(crate::text_input::Ime),
    /// WPE: the render thread submitted a frame with the newest image of the view (`view`: the
    /// id in `Msg::WebFrame`). The view may draw the next one; `release` is the exported image
    /// the render thread no longer uses.
    #[cfg(wpe)]
    Shown {
        tag: Tag,
        view: u64,
        release: usize,
    },
}

#[derive(Default, PartialEq)]
pub struct Config {
    uri: Option<String>,
    html: Option<String>,
    user_agent: Option<String>,
    javascript: bool,
    before_load: String,
    /// The view takes pointer input; else the pointer reaches the scene under it.
    pub input: bool,
}

impl Config {
    pub fn parse(json: &str) -> Config {
        let v: Value = serde_json::from_str(json).unwrap_or(Value::Null);
        let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
        Config {
            uri: s("uri").filter(|u| !u.is_empty()),
            html: s("html"),
            user_agent: s("userAgent").filter(|u| !u.is_empty()),
            javascript: v
                .get("javaScriptEnabled")
                .and_then(|x| x.as_bool())
                .unwrap_or(true),
            before_load: s("injectedJavaScriptBeforeContentLoaded").unwrap_or_default(),
            input: v.get("input").and_then(|x| x.as_bool()).unwrap_or(true),
        }
    }

    /// A change here needs a new view (the engine takes these when it makes one).
    fn same_view(&self, o: &Config) -> bool {
        self.user_agent == o.user_agent
            && self.javascript == o.javascript
            && self.before_load == o.before_load
    }

    /// The bridge, then the app's injected script, before the page's own scripts. `post` is the
    /// engine's function that sends a string to us.
    fn init_script(&self, post: &str) -> String {
        format!(
            "window.ReactNativeWebView = Object.freeze({{ postMessage: (data) => \
             {post}(String(data)) }});\ntry {{ {} }} catch (e) {{}}",
            self.before_load
        )
    }
}

/// The script that delivers the app's `postMessage(data)` to the page. The data comes as
/// JSON text: the page gets the app's value, as with Electron's structured clone. Anything
/// else is sent as a string.
fn post_message_script(arg: &str) -> String {
    let data = serde_json::from_str::<Value>(arg)
        .unwrap_or_else(|_| Value::String(arg.to_string()))
        .to_string();
    format!("window.dispatchEvent(new MessageEvent('message', {{ data: {data} }}))")
}
