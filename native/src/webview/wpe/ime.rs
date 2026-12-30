//! The input method (IME) for WPE web views. Each view gets a `WebKitInputMethodContext` of our
//! own subclass (WebKit has no input method in WPE). WebKit tells it when the page focuses
//! editable text and where its caret is; the platform loop then feeds the keys to the window's
//! input method (GTK's, as for the scene's text inputs, `platform::web_ime`) and gives its
//! preedit and commits back here (`preedit`, `commit`), which the context sends to WebKit as
//! its signals. WebKit draws the preedit in the page.
//!
//! All of it runs on the platform thread, where the views live.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_uint, c_void, CString};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use gtk::glib::ffi::{g_list_append, g_strdup, gboolean, GList, GType, GFALSE};
use gtk::glib::gobject_ffi::{
    g_object_new, g_signal_emit_by_name, g_type_query, g_type_register_static, GObject,
    GObjectClass, GTypeInfo, GTypeQuery,
};

use super::api;
use crate::scene::Tag;

/// `WebKitInputMethodContextClass` (WebKitInputMethodContext.h, WPE 2.x).
#[repr(C)]
struct Class {
    parent: GObjectClass,
    // Signals
    preedit_started: Option<unsafe extern "C" fn(*mut c_void)>,
    preedit_changed: Option<unsafe extern "C" fn(*mut c_void)>,
    preedit_finished: Option<unsafe extern "C" fn(*mut c_void)>,
    committed: Option<unsafe extern "C" fn(*mut c_void, *const c_char)>,
    delete_surrounding: Option<unsafe extern "C" fn(*mut c_void, c_int, c_uint)>,
    // Virtual functions
    set_enable_preedit: Option<unsafe extern "C" fn(*mut c_void, gboolean)>,
    get_preedit:
        Option<unsafe extern "C" fn(*mut c_void, *mut *mut c_char, *mut *mut GList, *mut c_uint)>,
    filter_key_event: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> gboolean>,
    notify_focus_in: Option<unsafe extern "C" fn(*mut c_void)>,
    notify_focus_out: Option<unsafe extern "C" fn(*mut c_void)>,
    notify_cursor_area: Option<unsafe extern "C" fn(*mut c_void, c_int, c_int, c_int, c_int)>,
    notify_surrounding:
        Option<unsafe extern "C" fn(*mut c_void, *const c_char, c_uint, c_uint, c_uint)>,
    reset: Option<unsafe extern "C" fn(*mut c_void)>,
    reserved: [Option<unsafe extern "C" fn()>; 16],
}

/// One view's context.
struct State {
    tag: Tag,
    /// The page has editable text focused (`notify_focus_in`).
    focused: bool,
    /// The caret's box in the view (`notify_cursor_area`), logical px.
    caret: [f32; 4],
    /// The view's place in the window.
    origin: [f32; 2],
    preedit: String,
    /// The caret in the preedit, in characters.
    cursor: u32,
}

thread_local! {
    /// By context pointer.
    static STATES: RefCell<HashMap<usize, State>> = RefCell::default();
    /// The view with the keyboard focus (`WebViews::set_focus`).
    static FOCUS: Cell<Option<Tag>> = const { Cell::new(None) };
}

/// A page field takes the input method: `injectIme` goes to it (lib.rs).
static ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// Our subclass, registered once. None when this WPE's class is not the one we know.
fn class_type() -> Option<GType> {
    static TYPE: OnceLock<Option<GType>> = OnceLock::new();
    *TYPE.get_or_init(|| unsafe {
        let parent = (api().webkit_input_method_context_get_type)();
        let mut q: GTypeQuery = std::mem::zeroed();
        g_type_query(parent, &mut q);
        if q.class_size as usize != std::mem::size_of::<Class>() {
            eprintln!(
                "[lintel] web views: no input method (WebKitInputMethodContextClass is {} \
                 bytes, expected {})",
                q.class_size,
                std::mem::size_of::<Class>()
            );
            return None;
        }
        let info = GTypeInfo {
            class_size: q.class_size as u16,
            base_init: None,
            base_finalize: None,
            class_init: Some(class_init),
            class_finalize: None,
            class_data: std::ptr::null(),
            instance_size: q.instance_size as u16,
            n_preallocs: 0,
            instance_init: None,
            value_table: std::ptr::null(),
        };
        let t = g_type_register_static(parent, c"LintelWebInputMethod".as_ptr(), &info, 0);
        (t != 0).then_some(t)
    })
}

unsafe extern "C" fn class_init(class: *mut c_void, _data: *mut c_void) {
    let c = &mut *(class as *mut Class);
    c.set_enable_preedit = Some(set_enable_preedit);
    c.get_preedit = Some(get_preedit);
    c.filter_key_event = Some(filter_key_event);
    c.notify_focus_in = Some(focus_in);
    c.notify_focus_out = Some(focus_out);
    c.notify_cursor_area = Some(cursor_area);
    c.notify_surrounding = Some(surrounding);
    c.reset = Some(reset);
}

/// A context for the view `tag`, to give to `webkit_web_view_set_input_method_context`. Null
/// when there is no input method.
pub fn create(tag: Tag) -> *mut c_void {
    let Some(t) = class_type() else {
        return std::ptr::null_mut();
    };
    let ctx = unsafe { g_object_new(t, std::ptr::null::<c_char>()) } as *mut c_void;
    STATES.with(|s| {
        s.borrow_mut().insert(
            ctx as usize,
            State {
                tag,
                focused: false,
                caret: [0.0; 4],
                origin: [0.0; 2],
                preedit: String::new(),
                cursor: 0,
            },
        )
    });
    ctx
}

/// The view of `ctx` is gone (its owner drops the context).
pub fn remove(ctx: *mut c_void) {
    // At process exit the views drop with the thread's other locals, maybe after these.
    if STATES
        .try_with(|s| s.borrow_mut().remove(&(ctx as usize)))
        .is_err()
    {
        return;
    }
    update();
}

/// The view of `ctx` moved in the window.
pub fn place(ctx: *mut c_void, origin: [f32; 2]) {
    let moved = STATES.with(|s| {
        s.borrow_mut()
            .get_mut(&(ctx as usize))
            .is_some_and(|st| std::mem::replace(&mut st.origin, origin) != origin)
    });
    if moved {
        update();
    }
}

/// The keyboard focus moved to the view `tag`, or away from the web views.
pub fn set_focus(tag: Option<Tag>) {
    FOCUS.set(tag);
    update();
}

/// Tell the platform loop whether a page field takes the input method, and where its caret is.
fn update() {
    let focus = FOCUS.get();
    let area = STATES.with(|s| {
        s.borrow()
            .values()
            .find(|st| st.focused && Some(st.tag) == focus)
            .map(|st| {
                let [x, y, w, h] = st.caret;
                [st.origin[0] + x, st.origin[1] + y, w, h]
            })
    });
    ACTIVE.store(area.is_some(), Ordering::Relaxed);
    crate::platform::web_ime(area);
}

/// The context of the page field that takes the input method.
fn active_ctx() -> Option<usize> {
    let focus = FOCUS.get()?;
    STATES.with(|s| {
        s.borrow()
            .iter()
            .find(|(_, st)| st.focused && st.tag == focus)
            .map(|(&ctx, _)| ctx)
    })
}

/// The input method's preedit changed (`cursor`: the caret, in characters).
pub fn preedit(text: &str, cursor: usize) {
    let Some(ctx) = active_ctx() else {
        return;
    };
    // Change the state first: WebKit reads it back (`get_preedit`) while the signal runs.
    let changed = STATES.with(|s| {
        let mut s = s.borrow_mut();
        let st = s.get_mut(&ctx).unwrap();
        let was = !st.preedit.is_empty();
        if !was && text.is_empty() {
            return None;
        }
        st.preedit = text.to_string();
        st.cursor = cursor.min(text.chars().count()) as u32;
        Some((!was && !text.is_empty(), was && text.is_empty()))
    });
    let Some((started, finished)) = changed else {
        return;
    };
    if started {
        emit(ctx, c"preedit-started");
    }
    emit(ctx, c"preedit-changed");
    if finished {
        emit(ctx, c"preedit-finished");
    }
}

/// The input method committed `text`.
pub fn commit(text: &str) {
    let Some(ctx) = active_ctx() else {
        return;
    };
    let Ok(text) = CString::new(text) else {
        return;
    };
    // The commit first: WebKit confirms the composition with its text (`compositionend`
    // carries it). Then the preedit is cleared.
    unsafe {
        g_signal_emit_by_name(ctx as *mut GObject, c"committed".as_ptr(), text.as_ptr());
    }
    let had_preedit = STATES.with(|s| {
        let mut s = s.borrow_mut();
        let st = s.get_mut(&ctx).unwrap();
        st.cursor = 0;
        !std::mem::take(&mut st.preedit).is_empty()
    });
    if had_preedit {
        emit(ctx, c"preedit-changed");
        emit(ctx, c"preedit-finished");
    }
}

fn emit(ctx: usize, signal: &std::ffi::CStr) {
    unsafe { g_signal_emit_by_name(ctx as *mut GObject, signal.as_ptr()) };
}

unsafe extern "C" fn set_enable_preedit(_ctx: *mut c_void, _enabled: gboolean) {}

unsafe extern "C" fn get_preedit(
    ctx: *mut c_void,
    text: *mut *mut c_char,
    underlines: *mut *mut GList,
    cursor: *mut c_uint,
) {
    let (preedit, at) = STATES.with(|s| {
        s.borrow()
            .get(&(ctx as usize))
            .map(|st| (st.preedit.clone(), st.cursor))
            .unwrap_or_default()
    });
    if !text.is_null() {
        let c = CString::new(preedit.as_str()).unwrap_or_default();
        *text = g_strdup(c.as_ptr());
    }
    if !underlines.is_null() {
        *underlines = std::ptr::null_mut();
        let n = preedit.chars().count() as c_uint;
        if n > 0 {
            let u = (api().webkit_input_method_underline_new)(0, n);
            *underlines = g_list_append(std::ptr::null_mut(), u);
        }
    }
    if !cursor.is_null() {
        *cursor = at;
    }
}

/// The platform loop gives the keys to the input method before WebKit sees them.
unsafe extern "C" fn filter_key_event(_ctx: *mut c_void, _event: *mut c_void) -> gboolean {
    GFALSE
}

unsafe extern "C" fn focus_in(ctx: *mut c_void) {
    set(ctx, |st| st.focused = true);
}

unsafe extern "C" fn focus_out(ctx: *mut c_void) {
    set(ctx, |st| {
        st.focused = false;
        st.preedit.clear();
    });
}

unsafe extern "C" fn cursor_area(ctx: *mut c_void, x: c_int, y: c_int, w: c_int, h: c_int) {
    set(ctx, |st| {
        st.caret = [x as f32, y as f32, w as f32, h as f32]
    });
}

unsafe extern "C" fn surrounding(
    _ctx: *mut c_void,
    _text: *const c_char,
    _length: c_uint,
    _cursor: c_uint,
    _selection: c_uint,
) {
}

/// WebKit dropped the composition (a click in the field, a script that changed it).
unsafe extern "C" fn reset(ctx: *mut c_void) {
    set(ctx, |st| st.preedit.clear());
    crate::platform::web_ime_reset();
}

fn set(ctx: *mut c_void, f: impl FnOnce(&mut State)) {
    let found = STATES.with(|s| s.borrow_mut().get_mut(&(ctx as usize)).map(f).is_some());
    if found {
        update();
    }
}
