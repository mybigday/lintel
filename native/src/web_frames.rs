//! The render thread's side of the WPE web views (webview/wpe.rs): each frame a view exports
//! becomes a Skia image that the scene draws at the view's node, clipped, transformed and
//! blended like any other node. Once the frame that first shows an image is submitted, the view
//! hears so (`WebCmd::Shown`) and may draw the next one.
//!
//! Without the `wpe` feature there are no frames: web views, if any, are OS widgets.

pub use imp::WebFrames;

#[cfg(wpe)]
mod imp {
    use std::collections::HashMap;
    use std::ffi::CStr;

    use glutin::display::GlDisplay;
    use skia_safe::{gpu, images, AlphaType, ColorType, Data, Image, ImageInfo};

    use crate::render::web_send;
    use crate::scene::Tag;
    use crate::webview::{Frame, WebCmd};

    type GlGenTextures = unsafe extern "C" fn(i32, *mut u32);
    type GlDeleteTextures = unsafe extern "C" fn(i32, *const u32);
    type GlBindTexture = unsafe extern "C" fn(u32, u32);
    type GlTexParameteri = unsafe extern "C" fn(u32, u32, i32);
    type GlEglImageTarget = unsafe extern "C" fn(u32, *const std::ffi::c_void);

    const GL_TEXTURE_2D: u32 = 0x0DE1;
    const GL_RGBA8: u32 = 0x8058;

    struct Gl {
        gen_textures: GlGenTextures,
        delete_textures: GlDeleteTextures,
        bind_texture: GlBindTexture,
        tex_parameteri: GlTexParameteri,
        image_target: GlEglImageTarget,
    }

    struct Shown {
        view: u64,
        /// The GL texture of an EGLImage frame (0: a raster frame).
        texture: u32,
        /// The fdo handle of the EGLImage (0: a raster frame).
        exported: usize,
        /// Not drawn in a submitted frame yet.
        new: bool,
        /// The previous frame's handle, released once this frame is submitted.
        release: usize,
    }

    #[derive(Default)]
    pub struct WebFrames {
        images: HashMap<Tag, Image>,
        frames: HashMap<Tag, Shown>,
        gl: Option<Gl>,
        /// The frame path was logged.
        logged: bool,
    }

    impl WebFrames {
        pub fn images(&self) -> &HashMap<Tag, Image> {
            &self.images
        }

        /// Load the GL calls that bind an EGLImage to a texture.
        pub fn attach_gpu(&mut self, display: &glutin::display::Display) {
            self.gl = unsafe { load_gl(display) };
            if self.gl.is_none() {
                eprintln!("[lintel] web views: no EGLImage texture import");
            }
        }

        /// A new frame of the view of `tag`. False when it cannot be drawn (it was released).
        /// Call with the GL context current.
        pub fn frame(
            &mut self,
            gr: Option<&mut gpu::DirectContext>,
            tag: Tag,
            view: u64,
            frame: Frame,
        ) -> bool {
            let (image, texture, exported) = match frame {
                Frame::Shm {
                    width,
                    height,
                    stride,
                    opaque,
                    pixels,
                } => {
                    let alpha = if opaque {
                        AlphaType::Opaque
                    } else {
                        AlphaType::Premul
                    };
                    let info = ImageInfo::new((width, height), ColorType::BGRA8888, alpha, None);
                    match images::raster_from_data(&info, Data::new_copy(&pixels), stride) {
                        Some(image) => (image, 0, 0),
                        None => {
                            web_send(WebCmd::Shown {
                                tag,
                                view,
                                release: 0,
                            });
                            return false;
                        }
                    }
                }
                Frame::Egl {
                    egl_image,
                    exported,
                    width,
                    height,
                } => {
                    let imported = match (gr, &self.gl) {
                        (Some(gr), Some(gl)) => import(gl, gr, egl_image, width, height),
                        _ => None,
                    };
                    match imported {
                        Some((image, texture)) => (image, texture, exported),
                        None => {
                            web_send(WebCmd::Shown {
                                tag,
                                view,
                                release: exported,
                            });
                            return false;
                        }
                    }
                }
            };
            if !self.logged {
                self.logged = true;
                let path = if texture != 0 {
                    "GPU (EGLImage, no copy)"
                } else {
                    "software (shared memory copy)"
                };
                eprintln!("[lintel] web views: {path}");
            }
            // The previous frame stays in use until a frame with this one is submitted.
            let release = match self.frames.remove(&tag) {
                Some(old) => {
                    self.delete_texture(old.texture);
                    // A frame of an earlier view of the node: that view released it.
                    if old.view == view {
                        old.exported
                    } else {
                        0
                    }
                }
                None => 0,
            };
            self.images.insert(tag, image);
            self.frames.insert(
                tag,
                Shown {
                    view,
                    texture,
                    exported,
                    new: true,
                    release,
                },
            );
            true
        }

        /// After a frame is submitted: the views whose new images it drew may draw the next.
        pub fn presented(&mut self) {
            for (tag, f) in self.frames.iter_mut().filter(|(_, f)| f.new) {
                f.new = false;
                web_send(WebCmd::Shown {
                    tag: *tag,
                    view: f.view,
                    release: std::mem::take(&mut f.release),
                });
            }
        }

        /// The node is gone; its view (and the EGLImages it exported) goes too.
        pub fn remove(&mut self, tag: Tag) {
            self.images.remove(&tag);
            if let Some(f) = self.frames.remove(&tag) {
                self.delete_texture(f.texture);
            }
        }

        fn delete_texture(&self, texture: u32) {
            if let (Some(gl), true) = (&self.gl, texture != 0) {
                unsafe { (gl.delete_textures)(1, &texture) };
            }
        }
    }

    unsafe fn load_gl(display: &glutin::display::Display) -> Option<Gl> {
        use std::ffi::c_void;
        use std::mem::transmute;
        let proc = |name: &CStr| {
            let p = display.get_proc_address(name);
            (!p.is_null()).then_some(p)
        };
        Some(Gl {
            gen_textures: transmute::<*const c_void, GlGenTextures>(proc(c"glGenTextures")?),
            delete_textures: transmute::<*const c_void, GlDeleteTextures>(proc(
                c"glDeleteTextures",
            )?),
            bind_texture: transmute::<*const c_void, GlBindTexture>(proc(c"glBindTexture")?),
            tex_parameteri: transmute::<*const c_void, GlTexParameteri>(proc(c"glTexParameteri")?),
            image_target: transmute::<*const c_void, GlEglImageTarget>(proc(
                c"glEGLImageTargetTexture2DOES",
            )?),
        })
    }

    /// A borrowed Skia image of an EGLImage, and its texture.
    fn import(
        gl: &Gl,
        gr: &mut gpu::DirectContext,
        egl_image: usize,
        width: u32,
        height: u32,
    ) -> Option<(Image, u32)> {
        unsafe {
            let mut tex = 0u32;
            (gl.gen_textures)(1, &mut tex);
            (gl.bind_texture)(GL_TEXTURE_2D, tex);
            (gl.tex_parameteri)(GL_TEXTURE_2D, 0x2801, 0x2601); // MIN_FILTER = LINEAR
            (gl.tex_parameteri)(GL_TEXTURE_2D, 0x2800, 0x2601); // MAG_FILTER = LINEAR
            (gl.tex_parameteri)(GL_TEXTURE_2D, 0x2802, 0x812F); // WRAP_S = CLAMP_TO_EDGE
            (gl.tex_parameteri)(GL_TEXTURE_2D, 0x2803, 0x812F); // WRAP_T = CLAMP_TO_EDGE
            (gl.image_target)(GL_TEXTURE_2D, egl_image as *const std::ffi::c_void);
            (gl.bind_texture)(GL_TEXTURE_2D, 0);
            // Skia caches GL state; we changed the texture binding behind its back.
            gr.reset(None);
            let backend = gpu::backend_textures::make_gl(
                (width as i32, height as i32),
                gpu::Mipmapped::No,
                gpu::gl::TextureInfo {
                    target: GL_TEXTURE_2D,
                    id: tex,
                    format: GL_RGBA8,
                    protected: gpu::Protected::No,
                },
                "web",
            );
            let image = gpu::images::borrow_texture_from(
                gr,
                &backend,
                gpu::SurfaceOrigin::TopLeft,
                ColorType::RGBA8888,
                AlphaType::Premul,
                None,
            );
            match image {
                Some(image) => Some((image, tex)),
                None => {
                    (gl.delete_textures)(1, &tex);
                    None
                }
            }
        }
    }
}

#[cfg(not(wpe))]
mod imp {
    use std::collections::HashMap;

    use skia_safe::Image;

    use crate::scene::Tag;

    #[derive(Default)]
    pub struct WebFrames {
        images: HashMap<Tag, Image>,
    }

    impl WebFrames {
        pub fn images(&self) -> &HashMap<Tag, Image> {
            &self.images
        }
        pub fn presented(&mut self) {}
        #[cfg_attr(not(feature = "webview"), allow(dead_code))]
        pub fn remove(&mut self, _tag: Tag) {}
    }
}
