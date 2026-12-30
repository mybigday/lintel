//! The web view engine on Linux: WebKitGTK, the GTK 3 API, in the GTK window.
//!
//! The library is loaded with dlopen when the first view is made, not linked: 4.1 (libsoup 3)
//! if the system has it, else 4.0 (libsoup 2, the one that Ubuntu 22.04 installs). The two
//! have the same C API. webkitgtk-6.0 is the GTK 4 API, which cannot load next to our GTK 3.
//! Without either library the views report an error and the rest of the app still runs.
//!
//! The objects are made through GObject (types, properties, signals by name); the few calls
//! that GObject cannot make come from the library with dlsym.

use std::cell::RefCell;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::ptr::null;
use std::rc::Rc;
use std::sync::OnceLock;

use gtk::glib::{self, gobject_ffi, translate::*};
use gtk::prelude::*;

use super::Events;
use crate::webview::Config;

/// The libraries to try, in order.
const LIBRARIES: [&str; 2] = ["libwebkit2gtk-4.1.so.0", "libwebkit2gtk-4.0.so.37"];

/// How the page posts to us: our script message handler.
const POST: &str = "window.webkit.messageHandlers.lintel.postMessage";
const HANDLER: &CStr = c"lintel";
const SIGNAL: &str = "script-message-received::lintel";

/// WebKitUserContentInjectedFrames and WebKitUserScriptInjectionTime.
const TOP_FRAME: c_int = 1;
const AT_START: c_int = 0;
/// WebKitLoadEvent.
const LOAD_STARTED: i32 = 0;
const LOAD_COMMITTED: i32 = 2;
const LOAD_FINISHED: i32 = 3;
/// WEBKIT_AUTOPLAY_ALLOW: media may play with sound without a user gesture, as in Electron.
const AUTOPLAY_ALLOW: i32 = 0;

/// The container the views go in: the window's GtkFixed.
pub type Parent<'p> = &'p gtk::Fixed;

type Obj = *mut c_void;

dl_api! { Api {
    webkit_web_view_get_type: fn() -> glib::ffi::GType;
    webkit_settings_get_type: fn() -> glib::ffi::GType;
    webkit_website_policies_get_type: fn() -> glib::ffi::GType;
    webkit_user_content_manager_new: fn() -> Obj;
    webkit_user_content_manager_register_script_message_handler:
        fn(Obj, *const c_char) -> glib::ffi::gboolean;
    webkit_user_content_manager_add_script: fn(Obj, Obj);
    webkit_user_script_new:
        fn(*const c_char, c_int, c_int, *const *const c_char, *const *const c_char) -> Obj;
    webkit_user_script_unref: fn(Obj);
    webkit_javascript_result_get_js_value: fn(Obj) -> Obj;
    jsc_value_to_string: fn(Obj) -> *mut c_char;
    webkit_web_view_load_uri: fn(Obj, *const c_char);
    webkit_web_view_load_html: fn(Obj, *const c_char, *const c_char);
    webkit_web_view_reload: fn(Obj);
    webkit_web_view_run_javascript: fn(Obj, *const c_char, Obj, Obj, Obj);
    webkit_web_view_get_input_method_context: fn(Obj) -> Obj;
    webkit_input_method_context_set_enable_preedit: fn(Obj, glib::ffi::gboolean);
} }

/// The library, loaded once. The error says what is missing.
fn api() -> Result<&'static Api, String> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(|| {
        let mut errors = Vec::new();
        for library in LIBRARIES {
            match crate::webview::dlopen(library) {
                Ok(handle) => return unsafe { Api::load(&[handle], library) },
                Err(e) => errors.push(e),
            }
        }
        Err(format!(
            "WebKitGTK (libwebkit2gtk-4.1 or 4.0) is not installed: {}",
            errors.join("; ")
        ))
    })
    .as_ref()
    .map_err(Clone::clone)
}

/// A GObject type that the library registers.
fn gtype(get_type: unsafe extern "C" fn() -> glib::ffi::GType) -> glib::Type {
    unsafe { from_glib(get_type()) }
}

/// Sets a property that this WebKitGTK version has; skips one that it has not (some settings
/// came or went between versions).
fn set(obj: &glib::Object, name: &str, value: impl ToValue) {
    if obj.find_property(name).is_some() {
        obj.set_property_from_value(name, &value.to_value());
    }
}

/// The C string of `s`, or an error for a string with a NUL in it.
fn c_string(s: &str) -> Result<CString, String> {
    CString::new(s).map_err(|_| "the string has a NUL character".to_string())
}

pub struct Engine {
    api: &'static Api,
    view: gtk::Widget,
    /// Scripts run before the first page is committed wait here (WebKit drops them).
    pending: Rc<RefCell<Option<Vec<CString>>>>,
}

impl Engine {
    pub fn new(fixed: Parent, config: &Config, events: Events) -> Result<Engine, String> {
        let api = api()?;
        let manager = Self::content_manager(api, config, events.clone())?;

        let settings = glib::Object::with_type(gtype(api.webkit_settings_get_type));
        set(&settings, "enable-javascript", config.javascript);
        set(&settings, "enable-webgl", true);
        set(&settings, "enable-webaudio", true);
        set(&settings, "enable-page-cache", true);
        if let Some(ua) = &config.user_agent {
            set(&settings, "user-agent", ua);
        }

        let view_type = gtype(api.webkit_web_view_get_type);
        let mut builder = glib::Object::builder_with_type(view_type)
            .property("user-content-manager", &manager)
            .property("settings", &settings);
        if let Some(policies) = Self::autoplay(api) {
            builder = builder.property("website-policies", &policies);
        }
        let view = builder
            .build()
            .downcast::<gtk::Widget>()
            .map_err(|_| "WebKitWebView is not a GtkWidget".to_string())?;
        let ptr: Obj = view.as_ptr().cast();

        // As wry does: the input method shows its text in its own window, at the caret.
        unsafe {
            let im = (api.webkit_web_view_get_input_method_context)(ptr);
            if !im.is_null() {
                (api.webkit_input_method_context_set_enable_preedit)(im, 0);
            }
        }
        if let Some(context) = view.property::<Option<glib::Object>>("web-context") {
            set(&context, "use-system-appearance-for-scrollbars", false);
        }

        let engine = Engine {
            api,
            view,
            pending: Rc::new(RefCell::new(Some(Vec::new()))),
        };
        engine.connect(events);
        engine.view.set_size_request(1, 1);
        fixed.put(&engine.view, 0, 0);
        engine.load(config)?;
        Ok(engine)
    }

    /// The content manager: the bridge script, and the handler that the page posts to.
    fn content_manager(
        api: &'static Api,
        config: &Config,
        events: Events,
    ) -> Result<glib::Object, String> {
        let manager: glib::Object = unsafe {
            from_glib_full((api.webkit_user_content_manager_new)() as *mut gobject_ffi::GObject)
        };
        let ptr: Obj = manager.as_ptr().cast();
        let source = c_string(&config.init_script(POST))?;
        unsafe {
            let script =
                (api.webkit_user_script_new)(source.as_ptr(), TOP_FRAME, AT_START, null(), null());
            (api.webkit_user_content_manager_add_script)(ptr, script);
            (api.webkit_user_script_unref)(script);
        }
        // Connected before the handler is registered, as WebKit's documentation asks.
        manager.connect_local(SIGNAL, false, move |args| {
            // (manager, WebKitJavascriptResult)
            let result = unsafe { gobject_ffi::g_value_get_boxed(args[1].to_glib_none().0) };
            if result.is_null() {
                return None;
            }
            let text = unsafe {
                let value = (api.webkit_javascript_result_get_js_value)(result);
                let s = (api.jsc_value_to_string)(value);
                if s.is_null() {
                    return None;
                }
                let text = CStr::from_ptr(s).to_string_lossy().into_owned();
                glib::ffi::g_free(s.cast());
                text
            };
            events.message(text);
            None
        });
        unsafe {
            (api.webkit_user_content_manager_register_script_message_handler)(
                ptr,
                HANDLER.as_ptr(),
            );
        }
        Ok(manager)
    }

    /// The website policies that let media play with sound. `autoplay` is a construct-only
    /// enum property: the value takes the enum type from the property.
    fn autoplay(api: &Api) -> Option<glib::Object> {
        let policies_type = gtype(api.webkit_website_policies_get_type);
        let class = glib::object::ObjectClass::from_type(policies_type)?;
        let pspec = class.find_property("autoplay")?;
        let mut value = glib::Value::from_type(pspec.value_type());
        unsafe { gobject_ffi::g_value_set_enum(value.to_glib_none_mut().0, AUTOPLAY_ALLOW) };
        Some(
            glib::Object::builder_with_type(policies_type)
                .property("autoplay", value)
                .build(),
        )
    }

    /// The load events, and window.close().
    fn connect(&self, events: Events) {
        let api = self.api;
        let pending = self.pending.clone();
        let ev = events.clone();
        self.view.connect_local("load-changed", false, move |args| {
            // (view, WebKitLoadEvent)
            let Ok(view) = args[0].get::<glib::Object>() else {
                return None;
            };
            let uri = || view.property::<Option<String>>("uri").unwrap_or_default();
            match unsafe { gobject_ffi::g_value_get_enum(args[1].to_glib_none().0) } {
                LOAD_STARTED => ev.load_started(uri()),
                LOAD_COMMITTED => {
                    for script in pending.borrow_mut().take().unwrap_or_default() {
                        run(api, view.as_ptr().cast(), &script);
                    }
                }
                LOAD_FINISHED => ev.load_finished(uri()),
                _ => {}
            }
            None
        });
        self.view.connect_local("load-failed", false, move |args| {
            // (view, WebKitLoadEvent, failing URI, GError): main frame only.
            let uri = args[2]
                .get::<Option<String>>()
                .ok()
                .flatten()
                .unwrap_or_default();
            let error = unsafe { gobject_ffi::g_value_get_boxed(args[3].to_glib_none().0) }
                as *const glib::ffi::GError;
            let (code, message) = match unsafe { error.as_ref() } {
                Some(e) if !e.message.is_null() => (
                    e.code,
                    unsafe { CStr::from_ptr(e.message) }
                        .to_string_lossy()
                        .into_owned(),
                ),
                Some(e) => (e.code, String::new()),
                None => (-1, String::new()),
            };
            events.load_failed(code, format!("{message} ({uri})"));
            // Handled: no WebKit error page, the view stays blank as in Electron.
            Some(true.to_value())
        });
        self.view.connect_local("close", false, |args| {
            if let Ok(view) = args[0].get::<gtk::Widget>() {
                unsafe { view.destroy() };
            }
            None
        });
    }

    fn ptr(&self) -> Obj {
        self.view.as_ptr().cast()
    }

    /// The view's GTK widget (the platform raises its window on X11).
    pub fn widget(&self) -> &gtk::Widget {
        &self.view
    }

    pub fn load(&self, config: &Config) -> Result<(), String> {
        match (&config.uri, &config.html) {
            (Some(uri), _) => {
                let uri = c_string(uri)?;
                unsafe { (self.api.webkit_web_view_load_uri)(self.ptr(), uri.as_ptr()) };
            }
            (None, Some(html)) => {
                let html = c_string(html)?;
                unsafe { (self.api.webkit_web_view_load_html)(self.ptr(), html.as_ptr(), null()) };
            }
            (None, None) => unsafe {
                (self.api.webkit_web_view_load_uri)(self.ptr(), c"about:blank".as_ptr())
            },
        }
        Ok(())
    }

    pub fn reload(&self) -> Result<(), String> {
        unsafe { (self.api.webkit_web_view_reload)(self.ptr()) };
        Ok(())
    }

    pub fn eval(&self, js: &str) -> Result<(), String> {
        let script = c_string(js)?;
        match self.pending.borrow_mut().as_mut() {
            Some(waiting) => waiting.push(script),
            None => run(self.api, self.ptr(), &script),
        }
        Ok(())
    }

    pub fn focus(&self) -> Result<(), String> {
        self.view.grab_focus();
        Ok(())
    }

    /// x, y, width, height in logical px, in the window.
    pub fn set_bounds(&self, [x, y, w, h]: [i32; 4]) {
        // The GtkFixed lays the view out, so the box survives its next layout pass.
        self.view.set_size_request(w.max(1), h.max(1));
        if let Some(fixed) = self
            .view
            .parent()
            .and_then(|p| p.downcast::<gtk::Fixed>().ok())
        {
            fixed.move_(&self.view, x, y);
        }
    }

    pub fn set_visible(&self, visible: bool) {
        if visible {
            self.view.show_all();
            // GTK keeps the cached preferred size if the size request changed while hidden.
            self.view.queue_resize();
        } else {
            self.view.hide();
        }
    }

    /// Let the view take pointer input, or pass it to the scene under it: an empty input
    /// shape on its GDK window (X11 then hands the events to the window below, GDK to the
    /// widget below).
    pub fn set_input(&self, input: bool) {
        let apply = move |w: &gtk::gdk::Window| {
            if input {
                // No shape: the whole window (the binding takes no NULL region).
                let raw: *mut gtk::gdk::ffi::GdkWindow = w.to_glib_none().0;
                unsafe { gtk::gdk::ffi::gdk_window_input_shape_combine_region(raw, null(), 0, 0) };
            } else {
                w.input_shape_combine_region(&gtk::cairo::Region::create(), 0, 0);
            }
        };
        if let Some(w) = self.view.window() {
            apply(&w);
        }
        // A view made now gets its window later.
        self.view.connect_realize(move |view| {
            if let Some(w) = view.window() {
                apply(&w);
            }
        });
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // Takes the view out of the GtkFixed and ends its web process.
        unsafe { self.view.destroy() };
    }
}

/// Runs a script in the page; no result.
fn run(api: &Api, view: Obj, script: &CStr) {
    let none: Obj = std::ptr::null_mut();
    unsafe { (api.webkit_web_view_run_javascript)(view, script.as_ptr(), none, none, none) };
}
