//! The window's software path (Windows): when GL does not start (a machine without a GPU
//! driver: a virtual machine, a Remote Desktop session, the basic display adapter, whose GDI
//! OpenGL 1.1 Skia cannot use), the renderer paints into a CPU raster surface, as the offscreen
//! backend does, and each frame is copied to the window with GDI (softbuffer). Electron drew there
//! with its software renderer (SwiftShader) as well. macOS always has an OpenGL renderer, and
//! Linux has Mesa's, so only Windows has this path; elsewhere `new` fails.

#[cfg(windows)]
mod imp {
    use std::num::NonZeroU32;
    use std::sync::Arc;

    use raw_window_handle::{
        DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawDisplayHandle,
        RawWindowHandle, WindowHandle,
    };
    use skia_safe::{ColorType, Surface};

    use crate::window::HostWindow;

    /// The window's raw handles, with the window kept alive while softbuffer uses them.
    struct Handles {
        display: RawDisplayHandle,
        window: RawWindowHandle,
        _window: Arc<dyn HostWindow>,
    }

    impl HasDisplayHandle for Handles {
        fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
            // The display lives as long as the window, which `_window` holds.
            Ok(unsafe { DisplayHandle::borrow_raw(self.display) })
        }
    }

    impl HasWindowHandle for Handles {
        fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
            Ok(unsafe { WindowHandle::borrow_raw(self.window) })
        }
    }

    pub struct SoftPresent {
        surface: softbuffer::Surface<Arc<Handles>, Arc<Handles>>,
    }

    // Made and used on the render thread only. GDI may draw into another thread's window.
    unsafe impl Send for SoftPresent {}

    fn nonzero(v: u32) -> NonZeroU32 {
        NonZeroU32::new(v.max(1)).unwrap()
    }

    impl SoftPresent {
        pub fn new(window: Arc<dyn HostWindow>, size: (u32, u32)) -> Result<Self, String> {
            let (display, raw) = window.handles()?;
            let handles = Arc::new(Handles {
                display,
                window: raw,
                _window: window,
            });
            let context = softbuffer::Context::new(handles.clone()).map_err(|e| e.to_string())?;
            let mut surface =
                softbuffer::Surface::new(&context, handles).map_err(|e| e.to_string())?;
            surface
                .resize(nonzero(size.0), nonzero(size.1))
                .map_err(|e| e.to_string())?;
            Ok(SoftPresent { surface })
        }

        pub fn resize(&mut self, size: (u32, u32)) {
            if let Err(e) = self.surface.resize(nonzero(size.0), nonzero(size.1)) {
                eprintln!("[lintel] software resize: {e}");
            }
        }

        /// Copies the frame to the window: softbuffer takes 0x00RRGGBB per pixel.
        pub fn present(&mut self, frame: &mut Surface) -> Result<(), String> {
            let pixmap = frame.peek_pixels().ok_or("no pixels")?;
            let (width, height) = (pixmap.width() as usize, pixmap.height() as usize);
            let row_bytes = pixmap.row_bytes();
            let bgra = match pixmap.color_type() {
                ColorType::BGRA8888 => true,
                ColorType::RGBA8888 => false,
                other => return Err(format!("software present: color type {other:?}")),
            };
            let bytes = pixmap.bytes().ok_or("no pixels")?;
            let mut buffer = self.surface.buffer_mut().map_err(|e| e.to_string())?;
            if buffer.len() < width * height {
                // A resize is on its way: skip this frame.
                return Ok(());
            }
            for y in 0..height {
                let src = &bytes[y * row_bytes..y * row_bytes + width * 4];
                let dst = &mut buffer[y * width..(y + 1) * width];
                for (d, p) in dst.iter_mut().zip(src.chunks_exact(4)) {
                    let (r, g, b) = if bgra {
                        (p[2], p[1], p[0])
                    } else {
                        (p[0], p[1], p[2])
                    };
                    *d = (r as u32) << 16 | (g as u32) << 8 | b as u32;
                }
            }
            buffer.present().map_err(|e| e.to_string())
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::sync::Arc;

    use skia_safe::Surface;

    use crate::window::HostWindow;

    pub struct SoftPresent;

    impl SoftPresent {
        pub fn new(_window: Arc<dyn HostWindow>, _size: (u32, u32)) -> Result<Self, String> {
            Err("no software path on this platform".into())
        }
        pub fn resize(&mut self, _size: (u32, u32)) {}
        pub fn present(&mut self, _frame: &mut Surface) -> Result<(), String> {
            Ok(())
        }
    }
}

pub use imp::SoftPresent;
