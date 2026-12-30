//! The winit platform loop (Windows, macOS).

use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use winit::{
    application::ApplicationHandler,
    dpi::{LogicalSize, PhysicalPosition, PhysicalSize},
    event::{ElementState, Ime, KeyEvent, MouseButton, MouseScrollDelta, TouchPhase, WindowEvent},
    event_loop::{ActiveEventLoop, EventLoop},
    keyboard::{Key, ModifiersState, NamedKey},
    window::{CursorIcon, Fullscreen, ResizeDirection, Window, WindowId},
};

use super::{
    resize_edge, Edge, Proxy, UserEvent, BUTTON_MIDDLE, BUTTON_SECONDARY, PHASE_CANCEL, PHASE_DOWN,
    PHASE_HOVER, PHASE_LEAVE, PHASE_MOVE, PHASE_UP,
};
use crate::render::Msg;
use crate::window::{HostWindow, WinitHostWindow};

/// A text that arrives twice within this time (IME commit and key text) is typed once.
const DUPLICATE_TEXT: Duration = Duration::from_millis(50);

fn is_repeat_of(last: &Option<(String, Instant)>, text: &str) -> bool {
    last.as_ref()
        .is_some_and(|(t, at)| t == text && at.elapsed() < DUPLICATE_TEXT)
}

struct App {
    /// The render thread of the window's root.
    tx: Option<Sender<Msg>>,
    window: Option<Arc<Window>>,
    #[cfg(feature = "webview")]
    webs: Option<crate::webview::WebViews>,
    /// Windows closed while their render thread may still draw into them.
    hidden: Vec<Arc<Window>>,
    cursor: PhysicalPosition<f64>,
    pressed: bool,
    /// The resize edge under the pointer, whose cursor shows (`edge_at`)
    edge: Option<Edge>,
    modifiers: ModifiersState,
    /// The last text an IME committed and the last text a key typed, with their times: some
    /// platforms send a commit also as the key's text (in either order); it is typed once.
    committed: Option<(String, Instant)>,
    typed: Option<(String, Instant)>,
}

/// The web `KeyboardEvent.key` name of a winit key.
fn key_name(key: &Key) -> Option<String> {
    Some(match key {
        Key::Character(s) => s.to_string(),
        Key::Named(NamedKey::Space) => " ".into(),
        Key::Named(NamedKey::Super) => "Meta".into(),
        // winit names the other keys as the UI Events spec does (Enter, ArrowLeft, Backspace).
        Key::Named(n) => format!("{n:?}"),
        _ => return None,
    })
}

fn resize_direction(edge: Edge) -> ResizeDirection {
    match edge {
        Edge::North => ResizeDirection::North,
        Edge::South => ResizeDirection::South,
        Edge::East => ResizeDirection::East,
        Edge::West => ResizeDirection::West,
        Edge::NorthEast => ResizeDirection::NorthEast,
        Edge::NorthWest => ResizeDirection::NorthWest,
        Edge::SouthEast => ResizeDirection::SouthEast,
        Edge::SouthWest => ResizeDirection::SouthWest,
    }
}

fn edge_cursor(edge: Option<Edge>) -> CursorIcon {
    match edge {
        None => CursorIcon::Default,
        Some(Edge::North | Edge::South) => CursorIcon::NsResize,
        Some(Edge::East | Edge::West) => CursorIcon::EwResize,
        Some(Edge::NorthWest | Edge::SouthEast) => CursorIcon::NwseResize,
        Some(Edge::NorthEast | Edge::SouthWest) => CursorIcon::NeswResize,
    }
}

fn modifier_bits(m: ModifiersState) -> u32 {
    super::modifier_bits(m.shift_key(), m.control_key(), m.alt_key(), m.super_key())
}

impl App {
    /// The resize edge at a place (physical px): only for a window without a frame that is not
    /// full screen or maximized (as Electron's frameless windows).
    fn edge_at(&self, pos: PhysicalPosition<f64>) -> Option<Edge> {
        // macOS resizes a window without a title bar itself (and has no drag_resize_window)
        if cfg!(target_os = "macos") {
            return None;
        }
        let w = self.window.as_ref()?;
        if w.is_decorated() || w.is_maximized() || w.fullscreen().is_some() {
            return None;
        }
        let size = w.inner_size();
        resize_edge(
            pos.x,
            pos.y,
            size.width as f64,
            size.height as f64,
            w.scale_factor(),
        )
    }

    fn scale(&self) -> f64 {
        self.window.as_ref().map_or(1.0, |w| w.scale_factor())
    }
    fn send(&self, msg: Msg) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(msg);
        }
    }
    fn pointer(&self, phase: u32, id: u32, pos: PhysicalPosition<f64>) {
        let s = self.scale();
        self.send(Msg::Pointer {
            phase,
            id,
            x: (pos.x / s) as f32,
            y: (pos.y / s) as f32,
            mods: modifier_bits(self.modifiers),
        });
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, _el: &ActiveEventLoop) {}

    fn user_event(&mut self, el: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::CreateWindow(opts, tx) => {
                super::FULLSCREEN.store(opts.fullscreen, std::sync::atomic::Ordering::Relaxed);
                let mut attrs = Window::default_attributes()
                    .with_title(opts.title)
                    .with_inner_size(LogicalSize::new(opts.width, opts.height));
                if opts.fullscreen {
                    attrs = attrs.with_fullscreen(Some(Fullscreen::Borderless(None)));
                }
                let fits = |(x, y): (i32, i32)| {
                    el.available_monitors().any(|m| {
                        let (s, at, area) = (m.scale_factor(), m.position(), m.size());
                        let (x, y) = (x as f64 * s, y as f64 * s);
                        x >= at.x as f64
                            && y >= at.y as f64
                            && x + opts.width * s <= at.x as f64 + area.width as f64
                            && y + opts.height * s <= at.y as f64 + area.height as f64
                    })
                };
                let position = opts.position.filter(|&p| !opts.keep_on_screen || fits(p));
                if let Some((x, y)) = position {
                    attrs = attrs.with_position(winit::dpi::LogicalPosition::new(x, y));
                } else if let Some(m) = el
                    .primary_monitor()
                    .or_else(|| el.available_monitors().next())
                {
                    // Centred on the primary monitor, as Electron places a window without x
                    // and y (the system's default place can run off a small screen).
                    let size: PhysicalSize<f64> =
                        LogicalSize::new(opts.width, opts.height).to_physical(m.scale_factor());
                    let (origin, area) = (m.position(), m.size());
                    attrs = attrs.with_position(PhysicalPosition::new(
                        origin.x as f64 + ((area.width as f64 - size.width) / 2.0).max(0.0),
                        origin.y as f64 + ((area.height as f64 - size.height) / 2.0).max(0.0),
                    ));
                }
                attrs = attrs
                    .with_maximized(opts.maximized)
                    .with_decorations(opts.decorations);
                let window = match el.create_window(attrs) {
                    Ok(w) => Arc::new(w),
                    Err(e) => {
                        eprintln!("[lintel] create window: {e}");
                        let _ = tx.send(Msg::Close);
                        return;
                    }
                };
                let size = window.inner_size();
                let host_window = WinitHostWindow::new(window.clone());
                let _ = tx.send(Msg::Window(Arc::new(host_window) as Arc<dyn HostWindow>));
                let _ = tx.send(Msg::Resize {
                    width: size.width,
                    height: size.height,
                    scale: window.scale_factor(),
                });
                self.window = Some(window);
                #[cfg(feature = "webview")]
                {
                    self.webs = Some(crate::webview::WebViews::new(tx.clone()));
                }
                self.tx = Some(tx);
            }
            UserEvent::CloseWindow { drawing } => {
                self.tx = None;
                #[cfg(feature = "webview")]
                {
                    self.webs = None;
                }
                if let Some(w) = self.window.take() {
                    if drawing {
                        // The render thread may still draw into it: hide it, keep it.
                        w.set_visible(false);
                        self.hidden.push(w);
                    }
                }
            }
            #[cfg(feature = "webview")]
            UserEvent::Web(cmd) => {
                if let (Some(webs), Some(window)) = (&mut self.webs, &self.window) {
                    let window = window.clone();
                    webs.apply(cmd, &|b| b.build_as_child(&*window));
                }
            }
            UserEvent::Fullscreen(on) => {
                if let Some(w) = &self.window {
                    w.set_fullscreen(on.then_some(Fullscreen::Borderless(None)));
                }
            }
            UserEvent::StartDrag => {
                if let Some(w) = &self.window {
                    // The window manager takes the pointer: the release may not come here.
                    if w.drag_window().is_ok() {
                        self.pressed = false;
                    }
                }
            }
            UserEvent::OpenDialog(options, reply) => {
                let _ = reply.send(open_dialog(self.window.as_deref(), options));
            }
            UserEvent::Focus => {
                if let Some(w) = &self.window {
                    w.set_minimized(false);
                    w.focus_window();
                }
            }
            UserEvent::Exit => el.exit(),
        }
    }

    fn window_event(&mut self, _el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        self.window_event_inner(event)
    }
}

impl App {
    /// The window's state, for an app that opens it the same way next time.
    fn record_geometry(&self) {
        let Some(w) = &self.window else { return };
        let scale = w.scale_factor();
        let size = w.inner_size().to_logical::<f64>(scale);
        let position = w
            .outer_position()
            .ok()
            .map(|p| p.to_logical::<i32>(scale))
            .map(|p| (p.x, p.y));
        super::record_geometry(
            (size.width, size.height),
            position,
            w.is_maximized(),
            w.fullscreen().is_some(),
        );
    }

    fn window_event_inner(&mut self, event: WindowEvent) {
        match event {
            WindowEvent::Moved(_) => self.record_geometry(),
            WindowEvent::Resized(size) => {
                self.record_geometry();
                self.send(Msg::Resize {
                    width: size.width,
                    height: size.height,
                    scale: self.scale(),
                });
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if let Some(w) = &self.window {
                    let size = w.inner_size();
                    self.send(Msg::Resize {
                        width: size.width,
                        height: size.height,
                        scale: scale_factor,
                    });
                }
            }
            WindowEvent::CloseRequested => self.send(Msg::Close),
            WindowEvent::Focused(on) => self.send(Msg::Focus(on)),
            WindowEvent::CursorLeft { .. } if !self.pressed => {
                self.pointer(PHASE_LEAVE, 0, self.cursor)
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = position;
                if !self.pressed {
                    let edge = self.edge_at(position);
                    if edge != self.edge {
                        self.edge = edge;
                        if let Some(w) = &self.window {
                            w.set_cursor(edge_cursor(edge));
                        }
                    }
                }
                self.pointer(
                    if self.pressed {
                        PHASE_MOVE
                    } else {
                        PHASE_HOVER
                    },
                    0,
                    position,
                );
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => {
                if state == ElementState::Pressed {
                    let resize = self.edge.zip(self.window.as_ref());
                    // The window manager takes the pointer (not on macOS, where it fails)
                    if resize
                        .is_some_and(|(e, w)| w.drag_resize_window(resize_direction(e)).is_ok())
                    {
                        return;
                    }
                }
                self.pressed = state == ElementState::Pressed;
                self.pointer(
                    if self.pressed { PHASE_DOWN } else { PHASE_UP },
                    0,
                    self.cursor,
                );
            }
            WindowEvent::MouseInput {
                state,
                button: button @ (MouseButton::Right | MouseButton::Middle),
                ..
            } => {
                let s = self.scale();
                self.send(Msg::MouseButton {
                    button: if button == MouseButton::Right {
                        BUTTON_SECONDARY
                    } else {
                        BUTTON_MIDDLE
                    },
                    down: state == ElementState::Pressed,
                    x: (self.cursor.x / s) as f32,
                    y: (self.cursor.y / s) as f32,
                    mods: modifier_bits(self.modifiers),
                });
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let s = self.scale();
                // winit: positive y scrolls up (content moves down), so the offset goes down.
                let (dx, dy, lines) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (-x, -y, true),
                    MouseScrollDelta::PixelDelta(p) => {
                        ((-p.x / s) as f32, (-p.y / s) as f32, false)
                    }
                };
                self.send(Msg::Wheel {
                    x: (self.cursor.x / s) as f32,
                    y: (self.cursor.y / s) as f32,
                    dx,
                    dy,
                    lines,
                    mods: modifier_bits(self.modifiers),
                });
            }
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::KeyboardInput {
                event:
                    KeyEvent {
                        logical_key,
                        physical_key,
                        text,
                        state,
                        repeat,
                        ..
                    },
                ..
            } => {
                let Some(key) = key_name(&logical_key) else {
                    return;
                };
                // winit gives no Caps Lock state: the app's listeners see it off.
                self.send(Msg::Keyboard {
                    down: state == ElementState::Pressed,
                    repeat,
                    key: key.clone(),
                    code: super::code_name(physical_key),
                    mods: modifier_bits(self.modifiers),
                });
                if state != ElementState::Pressed {
                    return;
                }
                let mut text = text.map(|t| t.to_string()).unwrap_or_default();
                if is_repeat_of(&self.committed, &text) {
                    text.clear();
                } else if !text.is_empty() {
                    self.typed = Some((text.clone(), Instant::now()));
                }
                self.send(Msg::Key {
                    key,
                    text,
                    mods: modifier_bits(self.modifiers),
                });
            }
            WindowEvent::Ime(ime) => match ime {
                Ime::Preedit(text, cursor) => self.send(Msg::Ime(crate::text_input::Ime::Preedit(
                    text,
                    cursor.map(|c| c.1),
                ))),
                Ime::Commit(text) => {
                    if is_repeat_of(&self.typed, &text) {
                        // The key already typed it: only end the composition.
                        self.send(Msg::Ime(crate::text_input::Ime::Commit(String::new())));
                        return;
                    }
                    self.committed = Some((text.clone(), Instant::now()));
                    self.send(Msg::Ime(crate::text_input::Ime::Commit(text)));
                }
                Ime::Enabled | Ime::Disabled => {}
            },
            WindowEvent::Touch(t) => {
                let phase = match t.phase {
                    TouchPhase::Started => PHASE_DOWN,
                    TouchPhase::Moved => PHASE_MOVE,
                    TouchPhase::Ended => PHASE_UP,
                    TouchPhase::Cancelled => PHASE_CANCEL,
                };
                self.pointer(phase, (t.id as u32).wrapping_add(1), t.location);
            }
            _ => {}
        }
    }
}

/// Run the loop; `ready` gets the proxy once the loop exists. An error means no loop.
pub fn run(ready: impl FnOnce(Proxy)) -> Result<(), String> {
    let event_loop = EventLoop::<UserEvent>::with_user_event()
        .build()
        .map_err(|e| e.to_string())?;
    let proxy = event_loop.create_proxy();
    ready(Box::new(move |e| {
        proxy
            .send_event(e)
            .map_err(|_| "the platform loop has ended".to_string())
    }));
    let mut app = App {
        tx: None,
        window: None,
        hidden: Vec::new(),
        #[cfg(feature = "webview")]
        webs: None,
        cursor: PhysicalPosition::new(0.0, 0.0),
        pressed: false,
        edge: None,
        modifiers: ModifiersState::empty(),
        committed: None,
        typed: None,
    };
    if let Err(e) = event_loop.run_app(&mut app) {
        eprintln!("[lintel] platform loop: {e}");
    }
    Ok(())
}

/// A modal picker. It runs its own loop until it closes; the render thread keeps drawing.
#[cfg(not(target_os = "linux"))]
fn open_dialog(
    window: Option<&Window>,
    options: crate::dialog::OpenDialog,
) -> Result<Vec<String>, String> {
    let mut d = rfd::FileDialog::new();
    if let Some(w) = window {
        d = d.set_parent(w);
    }
    if let Some(title) = &options.title {
        d = d.set_title(title);
    }
    if let Some(path) = options.default_path.as_deref().map(std::path::Path::new) {
        if path.is_dir() {
            d = d.set_directory(path);
        } else {
            if let Some(folder) = path.parent() {
                d = d.set_directory(folder);
            }
            if let Some(name) = path.file_name() {
                d = d.set_file_name(name.to_string_lossy());
            }
        }
    }
    // A filter with `*` is every file: no filter.
    for (name, extensions) in options
        .filters
        .iter()
        .filter(|(_, e)| !e.iter().any(|e| e == "*"))
    {
        d = d.add_filter(name, extensions);
    }
    if options.save {
        return Ok(d
            .save_file()
            .map(|p| vec![p.to_string_lossy().into_owned()])
            .unwrap_or_default());
    }
    let paths = match (options.directory, options.multiple) {
        (true, false) => d.pick_folder().map(|p| vec![p]),
        (true, true) => d.pick_folders(),
        (false, false) => d.pick_file().map(|p| vec![p]),
        (false, true) => d.pick_files(),
    };
    Ok(paths
        .unwrap_or_default()
        .into_iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect())
}

/// winit on Linux is a test build: the GTK loop has the picker.
#[cfg(target_os = "linux")]
fn open_dialog(
    _window: Option<&Window>,
    _options: crate::dialog::OpenDialog,
) -> Result<Vec<String>, String> {
    Err("no file dialog with the winit loop on Linux".into())
}
