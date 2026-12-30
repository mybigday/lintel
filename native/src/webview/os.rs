//! Web views as OS widgets over the scene. A view sits at the layout box of its `WebView` node;
//! it is not clipped, transformed or blended with the scene. One engine per OS:
//!
//! - Linux (os/webkitgtk.rs): WebKitGTK in the GTK window, loaded at run time (4.1, else
//!   4.0), so one build runs on every distribution, and a system without it still runs the
//!   other views.
//! - Windows and macOS (os/wry.rs): WebView2 and WKWebView through wry.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crossbeam_channel::Sender;

use super::{Config, WebCmd, WEB_ERROR, WEB_LOAD, WEB_LOAD_START, WEB_MESSAGE};
use crate::render::Msg;
use crate::scene::Tag;

#[cfg(target_os = "linux")]
#[path = "os/webkitgtk.rs"]
mod engine;
#[cfg(not(target_os = "linux"))]
#[path = "os/wry.rs"]
mod engine;

pub use engine::{Engine, Parent};

/// What the engine reports for a view, as `Msg::Web` events.
#[derive(Clone)]
pub struct Events {
    tx: Sender<Msg>,
    tag: Tag,
    /// Set when the current load failed: as in Electron, a failed load gives onError and no
    /// onLoad (WebKitGTK still reports the end of the failed load).
    failed: Arc<AtomicBool>,
}

impl Events {
    fn send(&self, kind: u32, a: f64, s: String) {
        let _ = self.tx.send(Msg::Web {
            tag: self.tag,
            kind,
            a,
            s,
        });
    }

    /// The page posted `data` (`window.ReactNativeWebView.postMessage`).
    pub fn message(&self, data: String) {
        self.send(WEB_MESSAGE, 0.0, data);
    }

    pub fn load_started(&self, url: String) {
        self.failed.store(false, Ordering::Relaxed);
        self.send(WEB_LOAD_START, 0.0, url);
    }

    pub fn load_finished(&self, url: String) {
        if !self.failed.load(Ordering::Relaxed) {
            self.send(WEB_LOAD, 0.0, url);
        }
    }

    /// The load failed (react-native-webview's `onError`, main frame only).
    pub fn load_failed(&self, code: i32, message: String) {
        self.failed.store(true, Ordering::Relaxed);
        self.send(WEB_ERROR, code as f64, message);
    }
}

struct View {
    view: Engine,
    config: Config,
    bounds: Option<([f32; 4], bool)>,
}

pub struct WebViews {
    tx: Sender<Msg>,
    views: HashMap<Tag, View>,
}

impl WebViews {
    pub fn new(tx: Sender<Msg>) -> WebViews {
        WebViews {
            tx,
            views: HashMap::new(),
        }
    }

    /// Runs `cmd`. Returns the view it made, for the platform to place in its window.
    pub fn apply(&mut self, cmd: WebCmd, parent: Parent) -> Option<&Engine> {
        match cmd {
            WebCmd::Config { tag, json } => return self.config(tag, Config::parse(&json), parent),
            WebCmd::Bounds {
                tag, rect, visible, ..
            } => {
                if let Some(v) = self.views.get_mut(&tag) {
                    v.place(rect, visible);
                }
            }
            WebCmd::Command { tag, name, strs } => {
                if let Some(v) = self.views.get(&tag) {
                    v.command(&name, &strs);
                }
            }
            WebCmd::Remove { tag } => {
                self.views.remove(&tag);
            }
            // The WPE views' own commands.
            #[cfg(wpe)]
            _ => {}
        }
        None
    }

    fn config(&mut self, tag: Tag, config: Config, parent: Parent) -> Option<&Engine> {
        if let Some(v) = self.views.get_mut(&tag) {
            if v.config == config {
                return None;
            }
            if v.config.input != config.input {
                v.view.set_input(config.input);
            }
            if v.config.same_view(&config) {
                let same_page = (&v.config.uri, &v.config.html) == (&config.uri, &config.html);
                v.config = config;
                if !same_page {
                    if let Err(e) = v.view.load(&v.config) {
                        self.events(tag).load_failed(-1, e);
                    }
                }
                return None;
            }
        }
        let bounds = self.views.remove(&tag).and_then(|v| v.bounds);
        let view = match Engine::new(parent, &config, self.events(tag)) {
            Ok(view) => view,
            Err(e) => {
                eprintln!("[lintel] web view: {e}");
                self.events(tag).load_failed(-1, e);
                return None;
            }
        };
        if !config.input {
            view.set_input(false);
        }
        let mut v = View {
            view,
            config,
            bounds: None,
        };
        let (rect, visible) = bounds.unwrap_or(([0.0; 4], false));
        v.place(rect, visible);
        self.views.insert(tag, v);
        self.views.get(&tag).map(|v| &v.view)
    }

    fn events(&self, tag: Tag) -> Events {
        Events {
            tx: self.tx.clone(),
            tag,
            failed: Arc::default(),
        }
    }
}

impl View {
    fn place(&mut self, rect: [f32; 4], visible: bool) {
        if self.bounds == Some((rect, visible)) {
            return;
        }
        let visible = visible && rect[2] >= 1.0 && rect[3] >= 1.0;
        if visible {
            self.view.set_bounds(rect.map(|v| v.round() as i32));
        }
        if self.bounds.map(|b| b.1) != Some(visible) {
            self.view.set_visible(visible);
        }
        self.bounds = Some((rect, visible));
    }

    fn command(&self, name: &str, strs: &[String]) {
        let arg = strs.first().map(String::as_str).unwrap_or("");
        let r = match name {
            "goBack" => self.view.eval("history.back()"),
            "goForward" => self.view.eval("history.forward()"),
            // A page from `html` has no URL to load again (the engines reload about:blank).
            "reload" if self.config.uri.is_none() => self.view.load(&self.config),
            "reload" => self.view.reload(),
            "stopLoading" => self.view.eval("window.stop()"),
            "postMessage" => self.view.eval(&super::post_message_script(arg)),
            "injectJavaScript" => self.view.eval(arg),
            "requestFocus" => self.view.focus(),
            // No engine API clears only the history; react-native-webview's clearHistory is
            // Android-only too.
            _ => Ok(()),
        };
        if let Err(e) = r {
            eprintln!("[lintel] web view {name}: {e}");
        }
    }
}
