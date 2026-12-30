//! What the render thread needs from a platform window: the native handles to make its GL
//! surface, the size and refresh rate, and where the IME may compose. Each platform loop
//! (winit, GTK) implements it; the render thread does not know which one it has.

use raw_window_handle::{RawDisplayHandle, RawWindowHandle};

use crate::text_input::ImeArea;

pub trait HostWindow: Send + Sync {
    /// The display and the native surface the render thread draws into. On GTK this is the
    /// content surface under the window (an X11 child window or a Wayland subsurface).
    fn handles(&self) -> Result<(RawDisplayHandle, RawWindowHandle), String>;
    /// The size of the content surface in physical pixels.
    fn inner_size(&self) -> (u32, u32);
    /// The refresh rate of the window's monitor, when the platform reports one.
    fn refresh_millihertz(&self) -> Option<u32>;
    /// Allow or stop IME composition, and place its candidate window (logical units).
    /// Called on the render thread; implementations forward it to the platform thread.
    fn set_ime(&self, area: ImeArea);
}

#[cfg(any(not(target_os = "linux"), feature = "winit"))]
pub use winit_window::WinitHostWindow;

#[cfg(any(not(target_os = "linux"), feature = "winit"))]
mod winit_window {
    use std::sync::Arc;

    use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
    use winit::dpi::{LogicalPosition, LogicalSize};
    use winit::window::Window;

    use super::HostWindow;
    use crate::text_input::ImeArea;

    /// A winit window for the render thread. winit's `Window` is `Send + Sync`, and on macOS it
    /// runs each call on the main thread, which never waits for the render thread. But on
    /// Windows it gives the native handles only on the main thread (`HandleError::Unavailable`
    /// elsewhere), so they are taken there, when the window is made.
    pub struct WinitHostWindow {
        window: Arc<Window>,
        handles: Result<(RawDisplayHandle, RawWindowHandle), String>,
    }

    impl WinitHostWindow {
        /// On the main thread (the event loop's).
        pub fn new(window: Arc<Window>) -> Self {
            let handles = window
                .display_handle()
                .and_then(|d| Ok((d.as_raw(), window.window_handle()?.as_raw())))
                .map_err(|e| e.to_string());
            Self { window, handles }
        }
    }

    // The raw handles only name the native window (an HWND, an NSView) and display; the window
    // they name lives as long as `window`, which this holds.
    unsafe impl Send for WinitHostWindow {}
    unsafe impl Sync for WinitHostWindow {}

    impl HostWindow for WinitHostWindow {
        fn handles(&self) -> Result<(RawDisplayHandle, RawWindowHandle), String> {
            self.handles.clone()
        }
        fn inner_size(&self) -> (u32, u32) {
            let s = self.window.inner_size();
            (s.width, s.height)
        }
        fn refresh_millihertz(&self) -> Option<u32> {
            self.window
                .current_monitor()
                .and_then(|m| m.refresh_rate_millihertz())
        }
        fn set_ime(&self, area: ImeArea) {
            self.window.set_ime_allowed(area.allowed);
            if area.allowed {
                let [x, y, w, h] = area.rect;
                self.window.set_ime_cursor_area(
                    LogicalPosition::new(x as f64, y as f64),
                    LogicalSize::new(w.max(1.0) as f64, h.max(1.0) as f64),
                );
            }
        }
    }
}
