//! The GTK platform loop (Linux). GTK picks the display server as Electron does: Wayland when
//! it can connect, else X11 (`GDK_BACKEND` overrides it). It works with only one of them.
//!
//! A window is a GtkWindow holding a GtkFixed. Skia draws into a content surface under the
//! GTK widgets, from the render thread:
//! - X11: the native X child window of a GtkDrawingArea, stacked lowest.
//! - Wayland: our own wl_subsurface placed below the window's surface. The window is
//!   transparent where it shows (an RGBA visual, nothing painted).
//!
//! What GTK draws (the WebKitGTK web views, which also get native X windows) stays
//! above Skia. Pointer, keys and the IME (GtkIMContext) arrive on the drawing area.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::{c_void, CString};
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crossbeam_channel::Sender;
use gtk::prelude::*;
use gtk::{gdk, glib};
use raw_window_handle::{RawDisplayHandle, RawWindowHandle, XlibDisplayHandle, XlibWindowHandle};
use winit::keyboard::PhysicalKey;
use winit::platform::scancode::PhysicalKeyExtScancode;

use super::{
    modifier_bits, resize_edge, Edge, Proxy, UserEvent, WindowOptions, BUTTON_MIDDLE,
    BUTTON_SECONDARY, PHASE_CANCEL, PHASE_DOWN, PHASE_HOVER, PHASE_LEAVE, PHASE_MOVE, PHASE_UP,
};
use crate::render::Msg;
use crate::text_input::{Ime, ImeArea};
use crate::window::HostWindow;

thread_local! {
    /// The open window. GTK objects live on the main thread only.
    static WINDOW: RefCell<Option<Rc<Win>>> = const { RefCell::new(None) };
    /// Windows hidden while their render thread may still draw into them (`CloseWindow`).
    static HIDDEN: RefCell<Vec<Rc<Win>>> = const { RefCell::new(Vec::new()) };
}

/// The window, if any; none at process exit, when the views (which call the `web_*` functions
/// as they drop) may drop after this thread's locals.
#[cfg(wpe)]
fn window() -> Option<Rc<Win>> {
    WINDOW.try_with(|w| w.borrow().clone()).ok().flatten()
}

#[cfg(wpe)]
thread_local! {
    /// The WPE web views: they render off screen, so they need no window (the offscreen
    /// backend has them too).
    static WEBS: RefCell<crate::webview::WpeViews> = RefCell::default();
}

static ENDED: AtomicBool = AtomicBool::new(false);

/// Run the loop; `ready` gets the proxy once GTK is up. An error means no display.
pub fn run(ready: impl FnOnce(Proxy)) -> Result<(), String> {
    gtk::init().map_err(|e| e.to_string())?;
    ready(Box::new(|event| {
        if ENDED.load(Ordering::Relaxed) {
            return Err("the platform loop has ended".into());
        }
        // gtk::init holds the default context on this thread, so a call from another thread
        // always queues the closure for the GTK loop. On this thread `invoke` would run it at
        // once: before gtk::main (an exit that came before the loop started), main_quit would do
        // nothing. So queue it here too.
        let context = glib::MainContext::default();
        if context.is_owner() {
            glib::idle_add_local_once(move || handle(event));
        } else {
            context.invoke(move || handle(event));
        }
        Ok(())
    }));
    gtk::main();
    ENDED.store(true, Ordering::Relaxed);
    WINDOW.with(|w| w.borrow_mut().take());
    Ok(())
}

fn handle(event: UserEvent) {
    match event {
        UserEvent::CreateWindow(opts, tx) => {
            super::FULLSCREEN.store(opts.fullscreen, Ordering::Relaxed);
            let win = Win::new(opts, tx);
            WINDOW.with(|w| *w.borrow_mut() = Some(win));
        }
        UserEvent::CloseWindow { drawing } => {
            #[cfg(wpe)]
            WEBS.with(|w| w.borrow_mut().clear());
            if let Some(win) = WINDOW.with(|w| w.borrow_mut().take()) {
                win.window.hide();
                if drawing {
                    HIDDEN.with(|h| h.borrow_mut().push(win));
                } else {
                    win.close();
                }
            }
        }
        #[cfg(feature = "webview")]
        UserEvent::Web(cmd) if crate::webview::wpe() => WEBS.with(|w| w.borrow_mut().apply(cmd)),
        #[cfg(feature = "webview")]
        UserEvent::Web(cmd) => with_window(|w| w.web(cmd)),
        UserEvent::Fullscreen(on) => with_window(|w| {
            if on {
                fullscreen(&w.window);
            } else {
                WANT_FULLSCREEN.store(false, Ordering::Relaxed);
                w.window.unfullscreen();
            }
        }),
        UserEvent::StartDrag => with_window(|w| {
            let mut input = w.input.borrow_mut();
            // The window manager takes the pointer: no release comes to the area.
            if let Some((button, (x, y), time)) = input.press.take() {
                input.pressed = false;
                w.window
                    .begin_move_drag(button as i32, x as i32, y as i32, time);
            }
        }),
        UserEvent::OpenDialog(options, reply) => open_dialog(options, reply),
        UserEvent::Focus => with_window(|w| {
            w.window.deiconify();
            w.window.present();
        }),
        UserEvent::Exit => {
            ENDED.store(true, Ordering::Relaxed);
            gtk::main_quit();
        }
    }
}

thread_local! {
    /// The open picker: a `FileChooserNative` must be kept alive until it answers.
    static DIALOG: RefCell<Option<gtk::FileChooserNative>> = const { RefCell::new(None) };
}

fn open_dialog(options: crate::dialog::OpenDialog, reply: crate::dialog::Reply) {
    if DIALOG.with(|d| d.borrow().is_some()) {
        let _ = reply.send(Err("a file dialog is already open".into()));
        return;
    }
    let parent = WINDOW.with(|w| w.borrow().as_ref().map(|w| w.window.clone()));
    let action = if options.save {
        gtk::FileChooserAction::Save
    } else if options.directory {
        gtk::FileChooserAction::SelectFolder
    } else {
        gtk::FileChooserAction::Open
    };
    // With no title, GTK shows the program name ("node"): use the window's.
    let title = options.title.clone().or_else(|| {
        parent
            .as_ref()
            .and_then(|w| w.title())
            .map(|t| t.to_string())
    });
    let dialog = gtk::FileChooserNative::new(title.as_deref(), parent.as_ref(), action, None, None);
    dialog.set_select_multiple(options.multiple && !options.save);
    dialog.set_do_overwrite_confirmation(options.save);
    if let Some(path) = options.default_path.as_deref().map(std::path::Path::new) {
        if path.is_dir() {
            dialog.set_current_folder(path);
        } else if options.save {
            // A name to save as, maybe in a folder that exists.
            if let Some(folder) = path.parent().filter(|f| f.is_dir()) {
                dialog.set_current_folder(folder);
            }
            if let Some(name) = path.file_name() {
                dialog.set_current_name(&name.to_string_lossy());
            }
        } else {
            dialog.set_filename(path);
        }
    }
    dialog.set_modal(true);
    for (name, extensions) in &options.filters {
        let filter = gtk::FileFilter::new();
        filter.set_name(Some(name));
        for e in extensions {
            filter.add_pattern(&crate::dialog::pattern(e));
        }
        dialog.add_filter(filter);
    }
    dialog.connect_response(move |d, response| {
        let paths = if response == gtk::ResponseType::Accept {
            d.filenames()
                .into_iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect()
        } else {
            Vec::new()
        };
        let _ = reply.send(Ok(paths));
        // Drop it after this handler returns.
        glib::idle_add_local_once(|| drop(DIALOG.with(|d| d.borrow_mut().take())));
    });
    dialog.show();
    DIALOG.with(|d| *d.borrow_mut() = Some(dialog));
}

fn with_window(f: impl FnOnce(&Win)) {
    if let Some(win) = WINDOW.with(|w| w.borrow().clone()) {
        f(&win);
    }
}

/// The content surface the render thread draws into.
enum Content {
    /// The drawing area's native X window, and our own Xlib connection for EGL (GDK's is not
    /// used from other threads).
    X11 {
        display: usize,
        xid: u64,
    },
    Wayland(Box<wayland::Subsurface>),
}

struct Win {
    tx: Sender<Msg>,
    window: gtk::Window,
    /// Holds the drawing area and the web views.
    #[cfg_attr(not(feature = "webview"), allow(dead_code))]
    fixed: gtk::Fixed,
    area: gtk::DrawingArea,
    im: gtk::IMMulticontext,
    wayland: bool,
    content: RefCell<Option<Content>>,
    /// What the render thread reads through `HostWindow`.
    shared: Arc<Shared>,
    input: RefCell<Input>,
    #[cfg(feature = "webview")]
    webs: RefCell<crate::webview::WebViews>,
}

#[derive(Default)]
struct Input {
    pressed: bool,
    /// The mouse press now down (button, place on the screen, time): `StartDrag` moves the window
    /// from it.
    press: Option<(u32, (f64, f64), u32)>,
    /// Touch sequences and the pointer ids they got (1 and up; 0 is the mouse).
    touches: HashMap<usize, u32>,
    /// The IME may compose (a TextInput has focus).
    ime_allowed: bool,
    /// A page field in a WPE web view takes the IME (`web_ime`): its preedit and commits go
    /// there, not to the scene.
    web_ime: bool,
    composing: bool,
    /// While a key goes through the IME: the text it committed at once (a plain key).
    filtering: bool,
    stash: Option<String>,
    /// Keys held down (hardware keycodes): a press of a held key is a repeat.
    held: HashSet<u16>,
    /// The resize edge under the pointer, whose cursor shows (`Win::edge_at`)
    edge: Option<Edge>,
    /// The cursor a WPE web view under the pointer asks for (`web_cursor`), shown when no
    /// resize edge is.
    web_cursor: Option<&'static str>,
}

/// The CSS cursor name of an edge (GDK's cursor names)
fn cursor_name(edge: Edge) -> &'static str {
    match edge {
        Edge::North | Edge::South => "ns-resize",
        Edge::East | Edge::West => "ew-resize",
        Edge::NorthWest | Edge::SouthEast => "nwse-resize",
        Edge::NorthEast | Edge::SouthWest => "nesw-resize",
    }
}

/// The app's last fullscreen request, while it waits for a monitor.
static WANT_FULLSCREEN: AtomicBool = AtomicBool::new(false);

/// Fullscreen on a monitor. With no monitor (a board started without a screen), when one
/// comes: Wayland gives a fullscreen window a size of 0 x 0 then, and a compositor ends the
/// client that draws a bigger one.
fn fullscreen(window: &gtk::Window) {
    WANT_FULLSCREEN.store(true, Ordering::Relaxed);
    let display = WidgetExt::display(window);
    if display.n_monitors() > 0 {
        window.fullscreen();
        return;
    }
    let handler = Rc::new(RefCell::new(None));
    let weak = window.downgrade();
    let id = display.connect_monitor_added({
        let handler = handler.clone();
        move |display, _| {
            if let Some(id) = handler.borrow_mut().take() {
                display.disconnect(id);
            }
            // Unless the app left fullscreen meanwhile.
            if let Some(window) = weak.upgrade() {
                if WANT_FULLSCREEN.load(Ordering::Relaxed) {
                    window.fullscreen();
                }
            }
        }
    });
    *handler.borrow_mut() = Some(id);
}

fn gdk_edge(edge: Edge) -> gdk::WindowEdge {
    match edge {
        Edge::North => gdk::WindowEdge::North,
        Edge::South => gdk::WindowEdge::South,
        Edge::East => gdk::WindowEdge::East,
        Edge::West => gdk::WindowEdge::West,
        Edge::NorthEast => gdk::WindowEdge::NorthEast,
        Edge::NorthWest => gdk::WindowEdge::NorthWest,
        Edge::SouthEast => gdk::WindowEdge::SouthEast,
        Edge::SouthWest => gdk::WindowEdge::SouthWest,
    }
}

impl Win {
    fn new(opts: WindowOptions, tx: Sender<Msg>) -> Rc<Win> {
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_title(&opts.title);
        window.set_default_size(opts.width as i32, opts.height as i32);
        window.set_decorated(opts.decorations);
        let fits = |(x, y): (i32, i32)| {
            let display = WidgetExt::display(&window);
            let (w, h) = (opts.width as i32, opts.height as i32);
            (0..display.n_monitors())
                .filter_map(|i| display.monitor(i))
                .any(|m| {
                    let g = m.geometry();
                    x >= g.x()
                        && y >= g.y()
                        && x + w <= g.x() + g.width()
                        && y + h <= g.y() + g.height()
                })
        };
        match opts.position.filter(|&p| !opts.keep_on_screen || fits(p)) {
            Some((x, y)) => window.move_(x, y),
            // As Electron places a window without x and y (on X11: Wayland places it itself).
            None => window.set_position(gtk::WindowPosition::Center),
        }
        if opts.maximized {
            window.maximize();
        }
        let wayland = WidgetExt::display(&window).type_().name() == "GdkWaylandDisplay";
        if wayland {
            // Transparent where the subsurface under it shows.
            if let Some(visual) = WidgetExt::screen(&window).and_then(|s| s.rgba_visual()) {
                window.set_visual(Some(&visual));
            }
            window.set_app_paintable(true);
        }
        let fixed = gtk::Fixed::new();
        let area = gtk::DrawingArea::new();
        area.set_app_paintable(true);
        area.set_can_focus(true);
        area.add_events(
            gdk::EventMask::BUTTON_PRESS_MASK
                | gdk::EventMask::BUTTON_RELEASE_MASK
                | gdk::EventMask::POINTER_MOTION_MASK
                | gdk::EventMask::LEAVE_NOTIFY_MASK
                | gdk::EventMask::SCROLL_MASK
                | gdk::EventMask::SMOOTH_SCROLL_MASK
                | gdk::EventMask::TOUCH_MASK
                | gdk::EventMask::KEY_PRESS_MASK
                | gdk::EventMask::KEY_RELEASE_MASK
                | gdk::EventMask::FOCUS_CHANGE_MASK,
        );
        fixed.put(&area, 0, 0);
        // The drawing area fills the window. A size request would set the window's minimum
        // size, so it is allocated here instead.
        {
            let area = area.clone();
            fixed.connect_size_allocate(move |_, a| area.size_allocate(a));
        }
        window.add(&fixed);
        let fixed_ref = fixed.clone();
        if opts.fullscreen {
            fullscreen(&window);
        }
        let im = gtk::IMMulticontext::new();
        im.set_use_preedit(true);
        let win = Rc::new(Win {
            #[cfg(feature = "webview")]
            webs: RefCell::new(crate::webview::WebViews::new(tx.clone())),
            tx,
            window: window.clone(),
            fixed: fixed_ref,
            area: area.clone(),
            im,
            wayland,
            content: RefCell::new(None),
            shared: Arc::new(Shared::default()),
            input: RefCell::new(Input::default()),
        });
        win.connect();
        window.show_all();
        area.grab_focus();
        win
    }

    fn send(&self, msg: Msg) {
        let _ = self.tx.send(msg);
    }

    fn scale(&self) -> i32 {
        self.area.scale_factor().max(1)
    }

    fn connect(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        let on = move |f: &dyn Fn(&Win)| {
            if let Some(w) = weak.upgrade() {
                f(&w)
            }
        };
        let on = Rc::new(on);

        // The window's state, for an app that opens it the same way next time.
        let record = |window: &gtk::Window, state: gdk::WindowState| {
            let (width, height) = window.size();
            let wayland = WidgetExt::display(window).type_().name() == "GdkWaylandDisplay";
            super::record_geometry(
                (width as f64, height as f64),
                (!wayland).then(|| window.position()),
                state.contains(gdk::WindowState::MAXIMIZED),
                state.contains(gdk::WindowState::FULLSCREEN),
            );
        };
        self.window.connect_configure_event(move |w, _| {
            let state = w.window().map_or(gdk::WindowState::empty(), |g| g.state());
            record(w, state);
            false
        });
        self.window.connect_window_state_event(move |w, e| {
            let state = e.new_window_state();
            let fullscreen = state.contains(gdk::WindowState::FULLSCREEN);
            // Also when the window manager changed it (a key of its own)
            super::FULLSCREEN.store(fullscreen, Ordering::Relaxed);
            record(w, state);
            glib::Propagation::Proceed
        });
        self.window.connect_is_active_notify({
            let tx = self.tx.clone();
            move |w| {
                let _ = tx.send(Msg::Focus(w.is_active()));
            }
        });
        self.window.connect_delete_event({
            let tx = self.tx.clone();
            move |_, _| {
                let _ = tx.send(Msg::Close);
                glib::Propagation::Stop
            }
        });
        self.area.connect_realize(|area| {
            // X11: the content is the area's own X window, under the other widgets' windows.
            if let Some(w) = area.window() {
                if w.display().type_().name() != "GdkWaylandDisplay" {
                    w.ensure_native();
                    #[allow(deprecated)]
                    w.set_background_pattern(None);
                    w.lower();
                }
            }
        });
        {
            let on = on.clone();
            self.area.connect_map(move |_| on(&|w| w.make_content()));
        }
        {
            let on = on.clone();
            self.area
                .connect_size_allocate(move |_, _| on(&|w| w.allocated()));
        }
        {
            let on = on.clone();
            self.area
                .connect_scale_factor_notify(move |_| on(&|w| w.allocated()));
        }
        // Pointer.
        {
            let on = on.clone();
            self.area.connect_button_press_event(move |area, ev| {
                // Not the double and triple click events, which come after a second press.
                if ev.event_type() != gdk::EventType::ButtonPress || ev.is_pointer_emulated() {
                    return glib::Propagation::Stop;
                }
                let mods = state_mods(ev.state());
                if matches!(ev.button(), BUTTON_MIDDLE | BUTTON_SECONDARY) {
                    on(&|w| w.button(ev.button(), true, ev.position(), mods));
                } else if ev.button() == 1 {
                    area.grab_focus();
                    on(&|w| {
                        if let Some(edge) = w.edge_at(ev.position()) {
                            let (x, y) = ev.root();
                            w.window.begin_resize_drag(
                                gdk_edge(edge),
                                ev.button() as i32,
                                x as i32,
                                y as i32,
                                ev.time(),
                            );
                            return;
                        }
                        let mut input = w.input.borrow_mut();
                        input.pressed = true;
                        input.press = Some((ev.button(), ev.root(), ev.time()));
                        drop(input);
                        w.pointer(PHASE_DOWN, 0, ev.position(), mods);
                    });
                }
                glib::Propagation::Stop
            });
        }
        {
            let on = on.clone();
            self.area.connect_button_release_event(move |_, ev| {
                if ev.is_pointer_emulated() {
                    return glib::Propagation::Stop;
                }
                let mods = state_mods(ev.state());
                if ev.button() == 1 {
                    on(&|w| {
                        let mut input = w.input.borrow_mut();
                        input.pressed = false;
                        input.press = None;
                        drop(input);
                        w.pointer(PHASE_UP, 0, ev.position(), mods);
                    });
                } else if matches!(ev.button(), BUTTON_MIDDLE | BUTTON_SECONDARY) {
                    on(&|w| w.button(ev.button(), false, ev.position(), mods));
                }
                glib::Propagation::Stop
            });
        }
        {
            let on = on.clone();
            self.area.connect_motion_notify_event(move |_, ev| {
                if !ev.is_pointer_emulated() {
                    on(&|w| {
                        let pressed = w.input.borrow().pressed;
                        if !pressed {
                            w.show_edge(w.edge_at(ev.position()));
                        }
                        w.pointer(
                            if pressed { PHASE_MOVE } else { PHASE_HOVER },
                            0,
                            ev.position(),
                            state_mods(ev.state()),
                        );
                    });
                }
                glib::Propagation::Stop
            });
        }
        {
            let on = on.clone();
            self.area.connect_leave_notify_event(move |_, ev| {
                if ev.mode() == gdk::CrossingMode::Normal {
                    on(&|w| {
                        if !w.input.borrow().pressed {
                            w.pointer(PHASE_LEAVE, 0, ev.position(), state_mods(ev.state()));
                        }
                    });
                }
                glib::Propagation::Proceed
            });
        }
        {
            let on = on.clone();
            self.area.connect_scroll_event(move |_, ev| {
                // GDK: positive y scrolls down, as the scroll offset does. One step is a line.
                let (dx, dy) = match ev.direction() {
                    gdk::ScrollDirection::Up => (0.0, -1.0),
                    gdk::ScrollDirection::Down => (0.0, 1.0),
                    gdk::ScrollDirection::Left => (-1.0, 0.0),
                    gdk::ScrollDirection::Right => (1.0, 0.0),
                    _ => ev.delta(),
                };
                let (x, y) = ev.position();
                let mods = state_mods(ev.state());
                on(&|w| {
                    w.send(Msg::Wheel {
                        x: x as f32,
                        y: y as f32,
                        dx: dx as f32,
                        dy: dy as f32,
                        lines: true,
                        mods,
                    })
                });
                glib::Propagation::Stop
            });
        }
        {
            let on = on.clone();
            self.area.connect_touch_event(move |_, ev| {
                let Some(seq) = ev.event_sequence() else {
                    return glib::Propagation::Proceed;
                };
                let key =
                    glib::translate::ToGlibPtr::<*mut gdk::ffi::GdkEventSequence>::to_glib_none(
                        &seq,
                    )
                    .0 as usize;
                let Some(pos) = ev.coords() else {
                    return glib::Propagation::Proceed;
                };
                on(&|w| {
                    let mut input = w.input.borrow_mut();
                    let phase = match ev.event_type() {
                        gdk::EventType::TouchBegin => PHASE_DOWN,
                        gdk::EventType::TouchUpdate => PHASE_MOVE,
                        gdk::EventType::TouchEnd => PHASE_UP,
                        gdk::EventType::TouchCancel => PHASE_CANCEL,
                        _ => return,
                    };
                    let next = (1..)
                        .find(|i| !input.touches.values().any(|v| v == i))
                        .unwrap();
                    let id = *input.touches.entry(key).or_insert(next);
                    if phase == PHASE_UP || phase == PHASE_CANCEL {
                        input.touches.remove(&key);
                    }
                    drop(input);
                    w.pointer(phase, id, pos, 0);
                });
                glib::Propagation::Stop
            });
        }
        // Keys and the IME.
        {
            let on = on.clone();
            self.area.connect_key_press_event(move |_, ev| {
                on(&|w| w.key_press(ev));
                glib::Propagation::Stop
            });
        }
        {
            let on = on.clone();
            self.area.connect_key_release_event(move |_, ev| {
                on(&|w| {
                    w.keyboard(ev, false);
                    #[cfg(wpe)]
                    {
                        // The IME sees the releases too (GTK's track the modifiers, and some
                        // commit on a release); one it takes does not reach the page.
                        if w.input.borrow().web_ime {
                            // A release types nothing: text that came with it is a commit.
                            let (used, text) = w.filter_ime(ev);
                            if let Some(t) = text {
                                crate::webview::wpe_ime::commit(&t);
                            }
                            if used {
                                return;
                            }
                        }
                        if w.web_key(ev, false) {
                            return;
                        }
                    }
                    if w.input.borrow().ime_allowed {
                        w.im.filter_keypress(ev);
                    }
                });
                glib::Propagation::Stop
            });
        }
        {
            let on = on.clone();
            self.area.connect_focus_in_event(move |_, _| {
                on(&|w| {
                    if w.im_on() {
                        w.im.focus_in();
                    }
                });
                glib::Propagation::Proceed
            });
        }
        {
            let on = on.clone();
            self.area.connect_focus_out_event(move |_, _| {
                on(&|w| w.im.focus_out());
                glib::Propagation::Proceed
            });
        }
        {
            let on = on.clone();
            self.im.connect_commit(move |_, text| {
                on(&|w| {
                    let mut input = w.input.borrow_mut();
                    if input.filtering && !input.composing {
                        // A plain key: it goes out as the key's text (`key_press`).
                        input.stash = Some(text.to_string());
                        return;
                    }
                    input.composing = false;
                    let web = input.web_ime;
                    drop(input);
                    #[cfg(wpe)]
                    if web {
                        crate::webview::wpe_ime::commit(text);
                        return;
                    }
                    #[cfg(not(wpe))]
                    let _ = web;
                    w.send(Msg::Ime(Ime::Commit(text.to_string())));
                });
            });
        }
        {
            let on = on.clone();
            self.im.connect_preedit_changed(move |im| {
                let (text, _, cursor) = im.preedit_string();
                on(&|w| {
                    let web = {
                        let mut input = w.input.borrow_mut();
                        input.composing = !text.is_empty();
                        input.web_ime
                    };
                    #[cfg(wpe)]
                    if web {
                        crate::webview::wpe_ime::preedit(&text, cursor.max(0) as usize);
                        return;
                    }
                    #[cfg(not(wpe))]
                    let _ = web;
                    // GTK gives the caret in characters; the text input takes bytes.
                    let caret = text
                        .char_indices()
                        .nth(cursor.max(0) as usize)
                        .map_or(text.len(), |(i, _)| i);
                    w.send(Msg::Ime(Ime::Preedit(text.to_string(), Some(caret))));
                });
            });
        }
        {
            let on = on.clone();
            self.im.connect_preedit_end(move |_| {
                on(&|w| w.input.borrow_mut().composing = false);
            });
        }
    }

    /// WPE: a key for the web view that has the focus. False when none has it.
    #[cfg(wpe)]
    fn web_key(&self, ev: &gdk::EventKey, pressed: bool) -> bool {
        use glib::translate::IntoGlib;
        let state = ev.state();
        let mods = [
            (gdk::ModifierType::CONTROL_MASK, 1 << 0),
            (gdk::ModifierType::SHIFT_MASK, 1 << 1),
            (gdk::ModifierType::MOD1_MASK, 1 << 2),
            (
                gdk::ModifierType::SUPER_MASK | gdk::ModifierType::META_MASK,
                1 << 3,
            ),
        ]
        .iter()
        .filter(|(m, _)| state.intersects(*m))
        .fold(0, |bits, (_, b)| bits | b);
        WEBS.with(|w| {
            w.borrow().key(
                ev.keyval().into_glib(),
                ev.hardware_keycode() as u32,
                pressed,
                mods,
            )
        })
    }

    #[cfg(feature = "webview")]
    fn web(&self, cmd: crate::webview::WebCmd) {
        let mut webs = self.webs.borrow_mut();
        let Some(view) = webs.apply(cmd, &self.fixed) else {
            return;
        };
        if self.wayland {
            return;
        }
        // X11: the scene is a native child window, which covers what GTK draws into the
        // window. The view gets its own native window, above the scene's.
        let raise = |w: &gtk::gdk::Window| {
            w.ensure_native();
            w.raise();
        };
        let wk = view.widget();
        match wk.window() {
            Some(w) => raise(&w),
            None => {
                wk.connect_realize(move |wk| {
                    if let Some(w) = wk.window() {
                        raise(&w);
                    }
                });
            }
        }
    }

    /// The resize edge at a place in the area: only for a window without a frame that is not
    /// full screen or maximized (as Electron's frameless windows).
    fn edge_at(&self, (x, y): (f64, f64)) -> Option<Edge> {
        if self.window.is_decorated()
            || self.window.is_maximized()
            || super::FULLSCREEN.load(Ordering::Relaxed)
        {
            return None;
        }
        let (w, h) = (self.area.allocated_width(), self.area.allocated_height());
        resize_edge(x, y, w as f64, h as f64, 1.0)
    }

    /// Show the resize cursor of `edge`, else the web view's, else the default one.
    fn show_edge(&self, edge: Option<Edge>) {
        let mut input = self.input.borrow_mut();
        if input.edge == edge {
            return;
        }
        input.edge = edge;
        drop(input);
        self.show_cursor();
    }

    fn show_web_cursor(&self, name: Option<&'static str>) {
        let mut input = self.input.borrow_mut();
        if input.web_cursor == name {
            return;
        }
        input.web_cursor = name;
        drop(input);
        self.show_cursor();
    }

    fn show_cursor(&self) {
        let input = self.input.borrow();
        let name = input.edge.map(cursor_name).or(input.web_cursor);
        if let Some(gw) = self.area.window() {
            let cursor = name.and_then(|n| gdk::Cursor::from_name(&gw.display(), n));
            gw.set_cursor(cursor.as_ref());
        }
    }

    fn pointer(&self, phase: u32, id: u32, (x, y): (f64, f64), mods: u32) {
        self.send(Msg::Pointer {
            phase,
            id,
            x: x as f32,
            y: y as f32,
            mods,
        });
    }

    /// A middle or secondary button (`BUTTON_*`) down or up.
    fn button(&self, button: u32, down: bool, (x, y): (f64, f64), mods: u32) {
        self.send(Msg::MouseButton {
            button,
            down,
            x: x as f32,
            y: y as f32,
            mods,
        });
    }

    /// A key down or up for the app's global key listeners (`Msg::Keyboard`).
    fn keyboard(&self, ev: &gdk::EventKey, down: bool) {
        let hw = ev.hardware_keycode();
        let repeat = {
            let held = &mut self.input.borrow_mut().held;
            if down {
                !held.insert(hw)
            } else {
                held.remove(&hw);
                false
            }
        };
        let state = ev.state();
        let mut mods = modifier_bits(
            state.contains(gdk::ModifierType::SHIFT_MASK),
            state.contains(gdk::ModifierType::CONTROL_MASK),
            state.contains(gdk::ModifierType::MOD1_MASK),
            state.intersects(gdk::ModifierType::SUPER_MASK | gdk::ModifierType::META_MASK),
        );
        if state.contains(gdk::ModifierType::LOCK_MASK) {
            mods |= crate::text_input::MOD_CAPS;
        }
        // X11 and Wayland keycodes are the evdev codes + 8, on every keyboard layout.
        let code = PhysicalKey::from_scancode((hw as u32).saturating_sub(8));
        self.send(Msg::Keyboard {
            down,
            repeat,
            key: key_name(&ev.keyval()).unwrap_or_else(|| "Unidentified".into()),
            code: super::code_name(code),
            mods,
        });
    }

    fn key_press(&self, ev: &gdk::EventKey) {
        self.keyboard(ev, true);
        // A focused web view takes the key, as the page does in a browser: first its field's
        // IME. A key that the IME composes with stays there; a plain one (its text came at
        // once) or one the IME did not take goes to the page as a key.
        #[cfg(wpe)]
        {
            if self.input.borrow().web_ime {
                let (used, text) = self.filter_ime(ev);
                if used {
                    // The text that came at once is the key's own (a plain key: the page gets
                    // the key), or the end of a composition (Space after a code, or an IME that
                    // cleared its preedit first): a commit.
                    let own = ev.keyval().to_unicode().map(String::from);
                    match text {
                        None => return,
                        Some(t) if Some(&t) != own.as_ref() => {
                            crate::webview::wpe_ime::commit(&t);
                            return;
                        }
                        Some(_) => {}
                    }
                }
            }
            if self.web_key(ev, true) {
                return;
            }
        }
        let state = ev.state();
        let control = state.contains(gdk::ModifierType::CONTROL_MASK);
        let alt = state.contains(gdk::ModifierType::MOD1_MASK);
        let meta = state.intersects(gdk::ModifierType::SUPER_MASK | gdk::ModifierType::META_MASK);
        let mods = modifier_bits(
            state.contains(gdk::ModifierType::SHIFT_MASK),
            control,
            alt,
            meta,
        );
        let keyval = ev.keyval();
        let key = key_name(&keyval);
        if self.input.borrow().ime_allowed {
            let (used, stash) = self.filter_ime(ev);
            if used {
                if let (Some(text), Some(key)) = (stash, key) {
                    self.send(Msg::Key { key, text, mods });
                }
                return;
            }
        }
        let Some(key) = key else {
            return;
        };
        // The key's text, as a browser gives it: none with a shortcut modifier.
        let text = match keyval.to_unicode() {
            Some(c) if !c.is_control() && !control && !alt && !meta => c.to_string(),
            _ => String::new(),
        };
        self.send(Msg::Key { key, text, mods });
    }

    /// Give a key to the IME. Returns whether it took the key, and the text it committed at
    /// once (a plain key, not a composition).
    fn filter_ime(&self, ev: &gdk::EventKey) -> (bool, Option<String>) {
        {
            let mut input = self.input.borrow_mut();
            input.filtering = true;
            input.stash = None;
        }
        let used = self.im.filter_keypress(ev);
        let mut input = self.input.borrow_mut();
        input.filtering = false;
        (used, input.stash.take())
    }

    /// The IME is on: a scene TextInput or a page field takes it.
    fn im_on(&self) -> bool {
        let input = self.input.borrow();
        input.ime_allowed || input.web_ime
    }

    /// A scene TextInput took or left the IME (`HostWindow::set_ime`).
    fn set_ime(&self, area: ImeArea) {
        let was = self.im_on();
        self.input.borrow_mut().ime_allowed = area.allowed;
        self.apply_im(was, area.allowed.then_some(area.rect));
    }

    /// A page field in a WPE web view took or left the IME (`platform::web_ime`).
    #[cfg(wpe)]
    fn set_web_ime(&self, caret: Option<[f32; 4]>) {
        let was = self.im_on();
        let changed = std::mem::replace(&mut self.input.borrow_mut().web_ime, caret.is_some())
            != caret.is_some();
        // A composition does not move between the scene and a page.
        if was && changed {
            self.im.reset();
        }
        self.apply_im(was, caret);
    }

    /// Turn the IME on or off after `ime_allowed` or `web_ime` changed (`was`: it was on), and
    /// put its candidate window at the caret.
    fn apply_im(&self, was: bool, caret: Option<[f32; 4]>) {
        if !self.im_on() {
            if was {
                self.im.focus_out();
                self.im.reset();
            }
            return;
        }
        if !was {
            if let Some(w) = self.area.window() {
                self.im.set_client_window(Some(&w));
            }
            if self.area.has_focus() {
                self.im.focus_in();
            }
        }
        if let Some([x, y, w, h]) = caret {
            self.im.set_cursor_location(&gdk::Rectangle::new(
                x as i32,
                y as i32,
                w.max(1.0) as i32,
                h.max(1.0) as i32,
            ));
        }
    }

    /// The area is shown: make the content surface and hand it to the render thread.
    fn make_content(&self) {
        if self.content.borrow().is_some() {
            return;
        }
        let Some(gwin) = self.area.window() else {
            return;
        };
        let content = if self.wayland {
            let Some(top) = self.window.window() else {
                return;
            };
            match wayland::Subsurface::new(&top) {
                Ok(s) => Content::Wayland(Box::new(s)),
                Err(e) => {
                    eprintln!("[lintel] wayland subsurface: {e}");
                    return;
                }
            }
        } else {
            let Ok(x) = gwin.clone().downcast::<gdkx11::X11Window>() else {
                return;
            };
            let name =
                CString::new(WidgetExt::display(&self.window).name().as_str()).unwrap_or_default();
            let display = unsafe { x11::XOpenDisplay(name.as_ptr()) };
            if display.is_null() {
                eprintln!("[lintel] cannot open the X display for GL");
                return;
            }
            Content::X11 {
                display: display as usize,
                xid: x.xid(),
            }
        };
        let (display, surface) = match &content {
            Content::X11 { display, xid } => (
                RawDisplayHandle::Xlib(XlibDisplayHandle::new(
                    NonNull::new(*display as *mut c_void),
                    0,
                )),
                RawWindowHandle::Xlib(XlibWindowHandle::new(*xid as _)),
            ),
            Content::Wayland(s) => (s.display_handle(), s.window_handle()),
        };
        *self.content.borrow_mut() = Some(content);
        self.allocated();
        let refresh = gwin
            .display()
            .monitor_at_window(&gwin)
            .map(|m| m.refresh_rate())
            .filter(|r| *r > 0)
            .map(|r| r as u32);
        let host = GtkWindow {
            display: Handle(display),
            surface: Handle(surface),
            refresh,
            shared: self.shared.clone(),
        };
        self.send(Msg::Window(Arc::new(host)));
        let (width, height) = *self.shared.size.lock().unwrap();
        self.send(Msg::Resize {
            width,
            height,
            scale: self.scale() as f64,
        });
    }

    /// The area moved or changed size or scale.
    fn allocated(&self) {
        let a = self.area.allocation();
        let scale = self.scale();
        let size = (
            (a.width().max(1) * scale) as u32,
            (a.height().max(1) * scale) as u32,
        );
        if let Some(Content::Wayland(s)) = &*self.content.borrow() {
            // Where the area is in the window's surface (CSD shadow and header bar included).
            if let (Some(aw), Some(tw)) = (self.area.window(), self.window.window()) {
                let (_, ax, ay) = aw.origin();
                let (_, tx, ty) = tw.origin();
                s.place(ax - tx, ay - ty, scale);
                // The subsurface's position applies on the window surface's next commit.
                self.window.queue_draw();
            }
        }
        let changed = {
            let mut cur = self.shared.size.lock().unwrap();
            let changed = *cur != size;
            *cur = size;
            changed
        };
        if changed && self.content.borrow().is_some() {
            self.send(Msg::Resize {
                width: size.0,
                height: size.1,
                scale: scale as f64,
            });
        }
    }

    /// The render thread has ended: free the content surface, then the window.
    fn close(&self) {
        match self.content.borrow_mut().take() {
            Some(Content::X11 { display, .. }) => unsafe {
                x11::XCloseDisplay(display as *mut c_void);
            },
            Some(Content::Wayland(s)) => drop(s),
            None => {}
        }
        unsafe { self.window.destroy() };
    }
}

/// The web `KeyboardEvent.key` name of a GDK key.
fn key_name(key: &gdk::keys::Key) -> Option<String> {
    let name = key.name()?;
    let named = match name.as_str() {
        "Return" | "KP_Enter" | "ISO_Enter" => "Enter",
        "BackSpace" => "Backspace",
        "Tab" | "ISO_Left_Tab" | "KP_Tab" => "Tab",
        "Escape" => "Escape",
        "Delete" | "KP_Delete" => "Delete",
        "Insert" | "KP_Insert" => "Insert",
        "Left" | "KP_Left" => "ArrowLeft",
        "Right" | "KP_Right" => "ArrowRight",
        "Up" | "KP_Up" => "ArrowUp",
        "Down" | "KP_Down" => "ArrowDown",
        "Home" | "KP_Home" => "Home",
        "End" | "KP_End" => "End",
        "Page_Up" | "KP_Page_Up" | "Prior" => "PageUp",
        "Page_Down" | "KP_Page_Down" | "Next" => "PageDown",
        "Shift_L" | "Shift_R" => "Shift",
        "Control_L" | "Control_R" => "Control",
        "Alt_L" | "Alt_R" | "ISO_Level3_Shift" => "Alt",
        "Super_L" | "Super_R" | "Meta_L" | "Meta_R" => "Meta",
        "Caps_Lock" => "CapsLock",
        "Num_Lock" => "NumLock",
        "Scroll_Lock" => "ScrollLock",
        "Menu" => "ContextMenu",
        "Print" => "PrintScreen",
        "Pause" => "Pause",
        "space" | "KP_Space" => " ",
        n if n.len() > 1 && n.starts_with('F') && n[1..].parse::<u8>().is_ok() => n,
        _ => {
            return match key.to_unicode() {
                Some(c) if !c.is_control() => Some(c.to_string()),
                _ => Some("Unidentified".into()),
            }
        }
    };
    Some(named.to_string())
}

#[derive(Default)]
struct Shared {
    /// The content surface in physical pixels.
    size: Mutex<(u32, u32)>,
}

/// A raw handle; its pointers stay valid while the window is open, which outlives the render
/// thread's use of them (`destroy_root` ends the render thread first).
struct Handle<T>(T);
unsafe impl<T> Send for Handle<T> {}
unsafe impl<T> Sync for Handle<T> {}

struct GtkWindow {
    display: Handle<RawDisplayHandle>,
    surface: Handle<RawWindowHandle>,
    refresh: Option<u32>,
    shared: Arc<Shared>,
}

impl HostWindow for GtkWindow {
    fn handles(&self) -> Result<(RawDisplayHandle, RawWindowHandle), String> {
        Ok((self.display.0, self.surface.0))
    }
    fn inner_size(&self) -> (u32, u32) {
        *self.shared.size.lock().unwrap()
    }
    fn refresh_millihertz(&self) -> Option<u32> {
        self.refresh
    }
    fn set_ime(&self, area: ImeArea) {
        glib::MainContext::default().invoke(move || with_window(|w| w.set_ime(area)));
    }
}

mod x11 {
    use std::ffi::{c_char, c_void};

    #[link(name = "X11")]
    extern "C" {
        pub fn XOpenDisplay(name: *const c_char) -> *mut c_void;
        pub fn XCloseDisplay(display: *mut c_void) -> i32;
    }
}

/// The Wayland content surface: a desynchronized subsurface under the window's surface, so
/// the render thread presents without waiting for GTK to commit.
mod wayland {
    use std::ffi::c_void;
    use std::ptr::NonNull;

    use gtk::{gdk, glib::translate::ToGlibPtr};
    use raw_window_handle::{
        RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle,
    };
    use wayland_client::{
        backend::{Backend, ObjectId},
        globals::{registry_queue_init, GlobalListContents},
        protocol::{
            wl_compositor::WlCompositor, wl_region::WlRegion, wl_registry::WlRegistry,
            wl_subcompositor::WlSubcompositor, wl_subsurface::WlSubsurface, wl_surface::WlSurface,
        },
        Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    };

    struct State;
    impl Dispatch<WlRegistry, GlobalListContents> for State {
        fn event(
            _: &mut Self,
            _: &WlRegistry,
            _: <WlRegistry as Proxy>::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    wayland_client::delegate_noop!(State: ignore WlCompositor);
    wayland_client::delegate_noop!(State: ignore WlSubcompositor);
    wayland_client::delegate_noop!(State: ignore WlSurface);
    wayland_client::delegate_noop!(State: ignore WlSubsurface);
    wayland_client::delegate_noop!(State: ignore WlRegion);

    pub struct Subsurface {
        display: *mut c_void,
        // The queue our objects were made on: it must outlive them (EGL wraps the surface).
        _queue: EventQueue<State>,
        _conn: Connection,
        _compositor: WlCompositor,
        surface: WlSurface,
        subsurface: WlSubsurface,
        place: std::cell::Cell<(i32, i32, i32)>,
    }

    impl Subsurface {
        pub fn new(top: &gdk::Window) -> Result<Subsurface, String> {
            let gdisplay = top.display();
            let (display, parent) = unsafe {
                let d: *mut gdk::ffi::GdkDisplay = gdisplay.to_glib_none().0;
                let w: *mut gdk::ffi::GdkWindow = top.to_glib_none().0;
                (
                    gdk_wayland_sys::gdk_wayland_display_get_wl_display(d as *mut _),
                    gdk_wayland_sys::gdk_wayland_window_get_wl_surface(w as *mut _),
                )
            };
            if display.is_null() || parent.is_null() {
                return Err("no Wayland surface for the window".into());
            }
            let conn =
                Connection::from_backend(unsafe { Backend::from_foreign_display(display as _) });
            let (globals, mut queue) =
                registry_queue_init::<State>(&conn).map_err(|e| e.to_string())?;
            let qh = queue.handle();
            let compositor: WlCompositor =
                globals.bind(&qh, 1..=4, ()).map_err(|e| e.to_string())?;
            let subcompositor: WlSubcompositor =
                globals.bind(&qh, 1..=1, ()).map_err(|e| e.to_string())?;
            let parent = unsafe { ObjectId::from_ptr(WlSurface::interface(), parent as _) }
                .and_then(|id| WlSurface::from_id(&conn, id))
                .map_err(|e| e.to_string())?;
            let surface = compositor.create_surface(&qh, ());
            let subsurface = subcompositor.get_subsurface(&surface, &parent, &qh, ());
            subsurface.place_below(&parent);
            subsurface.set_desync();
            // Input goes to the window's surface, where GTK reads it.
            let empty = compositor.create_region(&qh, ());
            surface.set_input_region(Some(&empty));
            empty.destroy();
            surface.commit();
            queue.roundtrip(&mut State).map_err(|e| e.to_string())?;
            Ok(Subsurface {
                display,
                _queue: queue,
                _conn: conn,
                _compositor: compositor,
                surface,
                subsurface,
                place: std::cell::Cell::new((i32::MIN, 0, 0)),
            })
        }

        pub fn display_handle(&self) -> RawDisplayHandle {
            RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
                NonNull::new(self.display).unwrap(),
            ))
        }

        pub fn window_handle(&self) -> RawWindowHandle {
            let ptr = self.surface.id().as_ptr() as *mut c_void;
            RawWindowHandle::Wayland(WaylandWindowHandle::new(NonNull::new(ptr).unwrap()))
        }

        /// Position in the window surface (logical) and the buffer scale. The render thread
        /// commits them with its next frame; the position applies on the parent's commit.
        pub fn place(&self, x: i32, y: i32, scale: i32) {
            let (ox, oy, os) = self.place.get();
            if (ox, oy) != (x, y) {
                self.subsurface.set_position(x, y);
            }
            if os != scale {
                self.surface.set_buffer_scale(scale);
            }
            self.place.set((x, y, scale));
        }
    }

    impl Drop for Subsurface {
        fn drop(&mut self) {
            self.subsurface.destroy();
            self.surface.destroy();
        }
    }
}

/// The cursor a WPE web view asks for (`platform::web_cursor`).
#[cfg(wpe)]
pub fn web_cursor(name: Option<&'static str>) {
    if let Some(w) = window() {
        w.show_web_cursor(name);
    }
}

/// A page field in a WPE web view took or left the IME (`platform::web_ime`).
#[cfg(wpe)]
pub fn web_ime(caret: Option<[f32; 4]>) {
    if let Some(w) = window() {
        w.set_web_ime(caret);
    }
}

/// WebKit dropped the page field's composition (`platform::web_ime_reset`).
#[cfg(wpe)]
pub fn web_ime_reset() {
    if let Some(w) = window() {
        if w.input.borrow().web_ime {
            w.input.borrow_mut().composing = false;
            w.im.reset();
        }
    }
}

/// The modifier keys of a pointer event (`text_input::MOD_*`).
fn state_mods(state: gdk::ModifierType) -> u32 {
    modifier_bits(
        state.contains(gdk::ModifierType::SHIFT_MASK),
        state.contains(gdk::ModifierType::CONTROL_MASK),
        state.contains(gdk::ModifierType::MOD1_MASK),
        state.intersects(gdk::ModifierType::SUPER_MASK | gdk::ModifierType::META_MASK),
    )
}
