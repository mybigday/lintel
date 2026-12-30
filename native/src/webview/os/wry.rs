//! The web view engine on Windows and macOS: WebView2 and WKWebView, through wry.

use wry::dpi::{LogicalPosition, LogicalSize};
use wry::{PageLoadEvent, Rect, WebView, WebViewBuilder};

use super::Events;
use crate::webview::Config;

/// How the page posts to us: wry's IPC handler.
const POST: &str = "window.ipc.postMessage";

/// Makes a view in the platform's window (`build_as_child` on winit).
pub type Parent<'b> = &'b dyn Fn(WebViewBuilder<'b>) -> wry::Result<WebView>;

pub struct Engine(WebView);

impl Engine {
    pub fn new(build: Parent, config: &Config, events: Events) -> Result<Engine, String> {
        let ipc = {
            let events = events.clone();
            move |req: wry::http::Request<String>| events.message(req.into_body())
        };
        let load = move |e: PageLoadEvent, url: String| match e {
            PageLoadEvent::Started => events.load_started(url),
            PageLoadEvent::Finished => events.load_finished(url),
        };
        let mut b = WebViewBuilder::new()
            .with_initialization_script(config.init_script(POST))
            .with_ipc_handler(ipc)
            .with_on_page_load_handler(load)
            .with_visible(false)
            .with_focused(false);
        b = match (&config.uri, &config.html) {
            (Some(uri), _) => b.with_url(uri),
            (None, Some(html)) => b.with_html(html),
            (None, None) => b.with_url("about:blank"),
        };
        if let Some(ua) = &config.user_agent {
            b = b.with_user_agent(ua);
        }
        // wry has no switch for JavaScript here: `javaScriptEnabled` is Linux-only for now.
        build(b).map(Engine).map_err(|e| e.to_string())
    }

    pub fn load(&self, config: &Config) -> Result<(), String> {
        match (&config.uri, &config.html) {
            (Some(uri), _) => self.0.load_url(uri),
            (None, Some(html)) => self.0.load_html(html),
            (None, None) => self.0.load_url("about:blank"),
        }
        .map_err(|e| e.to_string())
    }

    pub fn reload(&self) -> Result<(), String> {
        self.0.reload().map_err(|e| e.to_string())
    }

    pub fn eval(&self, js: &str) -> Result<(), String> {
        self.0.evaluate_script(js).map_err(|e| e.to_string())
    }

    pub fn focus(&self) -> Result<(), String> {
        self.0.focus().map_err(|e| e.to_string())
    }

    /// x, y, width, height in logical px, in the window.
    pub fn set_bounds(&self, [x, y, w, h]: [i32; 4]) {
        let _ = self.0.set_bounds(Rect {
            position: LogicalPosition::new(x, y).into(),
            size: LogicalSize::new(w.max(1) as u32, h.max(1) as u32).into(),
        });
    }

    pub fn set_visible(&self, visible: bool) {
        let _ = self.0.set_visible(visible);
    }

    /// wry has no input switch on Windows and macOS yet: the view always takes the pointer.
    pub fn set_input(&self, _input: bool) {}
}
