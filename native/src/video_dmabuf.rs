//! Zero-copy video import: a GStreamer dmabuf sample → EGLImage → GL texture → borrowed Skia
//! image (Linux, EGL with `EGL_EXT_image_dma_buf_import_modifiers`).
//!
//! The addon builds against the GStreamer 1.20 API and chooses this path at run time: it needs
//! GStreamer 1.24 (dmabuf caps with `format=DMA_DRM` and `drm-format=<fourcc>:<modifier>`), and
//! with an older GStreamer `load` refuses, so video takes the copy path. The caps are parsed here,
//! not with `VideoInfoDmaDrm` (a 1.24 symbol, which would stop the addon loading on 1.20).

pub use imp::{Dmabuf, GlFrame};

#[cfg(target_os = "linux")]
mod imp {
    use std::ffi::{c_char, c_void, CStr};

    use glutin::display::{AsRawDisplay, GlDisplay, RawDisplay};
    use skia_safe::{gpu, AlphaType, ColorType, Image};

    /// GL resources of one imported frame: a texture and an EGLImage per plane.
    pub struct GlFrame {
        planes: Vec<(u32, *const c_void)>,
    }

    const DRM_FORMAT_ABGR8888: u32 = 0x3432_4241; // 'AB24': RGBA in byte order
    const DRM_FORMAT_NV12: u32 = 0x3231_564E; // 'NV12': Y plane, then interleaved UV
    const DRM_FORMAT_R8: u32 = 0x2020_3852; // 'R8  ': one 8-bit channel (the Y plane)
    const DRM_FORMAT_GR88: u32 = 0x3838_5247; // 'GR88': two 8-bit channels (the UV plane)

    // EGL and GL entry points, loaded through eglGetProcAddress.
    type EglCreateImage = unsafe extern "C" fn(
        *const c_void,
        *const c_void,
        u32,
        *const c_void,
        *const i32,
    ) -> *const c_void;
    type EglDestroyImage = unsafe extern "C" fn(*const c_void, *const c_void) -> u32;
    type EglQueryModifiers =
        unsafe extern "C" fn(*const c_void, i32, i32, *mut u64, *mut u32, *mut i32) -> u32;
    type EglQueryString = unsafe extern "C" fn(*const c_void, i32) -> *const c_char;
    type GlGenTextures = unsafe extern "C" fn(i32, *mut u32);
    type GlDeleteTextures = unsafe extern "C" fn(i32, *const u32);
    type GlBindTexture = unsafe extern "C" fn(u32, u32);
    type GlTexParameteri = unsafe extern "C" fn(u32, u32, i32);
    type GlEglImageTarget = unsafe extern "C" fn(u32, *const c_void);

    const EGL_EXTENSIONS: i32 = 0x3055;
    const EGL_LINUX_DMA_BUF_EXT: u32 = 0x3270;
    const EGL_NONE: i32 = 0x3038;
    const GL_TEXTURE_2D: u32 = 0x0DE1;
    const GL_R8: u32 = 0x8229;
    const GL_RG8: u32 = 0x822B;
    const GL_RGBA8: u32 = 0x8058;

    pub struct Dmabuf {
        dpy: *const c_void,
        create_image: EglCreateImage,
        destroy_image: EglDestroyImage,
        gen_textures: GlGenTextures,
        delete_textures: GlDeleteTextures,
        bind_texture: GlBindTexture,
        tex_parameteri: GlTexParameteri,
        image_target: GlEglImageTarget,
        /// AB24 modifiers that EGL imports as a normal (not external-only) texture.
        modifiers: Vec<u64>,
        /// NV12 modifiers whose planes EGL imports as normal textures (Y as R8, UV as GR88). For a
        /// decoder's own buffers with no converter (V4L2 boards).
        nv12_modifiers: Vec<u64>,
    }

    /// The modifiers EGL imports for `fourcc`, with whether each is external-only.
    unsafe fn query_modifiers(
        query: EglQueryModifiers,
        dpy: *const c_void,
        fourcc: u32,
    ) -> Vec<(u64, bool)> {
        let mut n = 0;
        query(
            dpy,
            fourcc as i32,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut n,
        );
        let mut mods = vec![0u64; n as usize];
        let mut external = vec![0u32; n as usize];
        query(
            dpy,
            fourcc as i32,
            n,
            mods.as_mut_ptr(),
            external.as_mut_ptr(),
            &mut n,
        );
        mods.truncate(n.max(0) as usize);
        mods.into_iter()
            .zip(external)
            .map(|(m, e)| (m, e != 0))
            .collect()
    }

    fn drm_formats(code: &str, modifiers: &[u64]) -> gst::List {
        gst::List::new(modifiers.iter().map(|m| match m {
            0 => code.to_string(),
            m => format!("{code}:0x{m:016x}"),
        }))
    }

    /// What import needs from dmabuf caps: `width`, `height` and
    /// `drm-format=<fourcc>[:0x<modifier>]` (no modifier: linear).
    struct DrmFrame {
        width: i32,
        height: i32,
        fourcc: u32,
        modifier: u64,
    }

    impl DrmFrame {
        fn from_caps(caps: &gst::CapsRef) -> Option<DrmFrame> {
            let s = caps.structure(0)?;
            let drm = s.get::<&str>("drm-format").ok()?;
            let (code, modifier) = match drm.split_once(':') {
                Some((c, m)) => (c, u64::from_str_radix(m.trim_start_matches("0x"), 16).ok()?),
                None => (drm, 0),
            };
            let code: [u8; 4] = code.as_bytes().try_into().ok()?;
            Some(DrmFrame {
                width: s.get::<i32>("width").ok()?,
                height: s.get::<i32>("height").ok()?,
                fourcc: u32::from_le_bytes(code),
                modifier,
            })
        }
    }

    impl Dmabuf {
        pub fn load(display: &glutin::display::Display) -> Result<Dmabuf, String> {
            let (major, minor, _, _) = gst::version();
            if (major, minor) < (1, 24) {
                return Err(format!(
                    "GStreamer {major}.{minor} has no DMA_DRM caps (needs 1.24)"
                ));
            }
            let dpy = match display.raw_display() {
                RawDisplay::Egl(d) => d,
                #[allow(unreachable_patterns)]
                _ => return Err("not an EGL display".into()),
            };
            let proc = |name: &CStr| {
                let p = display.get_proc_address(name);
                if p.is_null() {
                    Err(format!("missing {}", name.to_string_lossy()))
                } else {
                    Ok(p)
                }
            };
            unsafe {
                let query_string: EglQueryString = std::mem::transmute(proc(c"eglQueryString")?);
                let ext = CStr::from_ptr(query_string(dpy, EGL_EXTENSIONS)).to_string_lossy();
                for need in [
                    "EGL_EXT_image_dma_buf_import",
                    "EGL_EXT_image_dma_buf_import_modifiers",
                ] {
                    if !ext.split(' ').any(|e| e == need) {
                        return Err(format!("{need} not supported"));
                    }
                }
                let query_mods: EglQueryModifiers =
                    std::mem::transmute(proc(c"eglQueryDmaBufModifiersEXT")?);
                let modifiers: Vec<u64> = query_modifiers(query_mods, dpy, DRM_FORMAT_ABGR8888)
                    .into_iter()
                    .filter(|(_, ext_only)| !ext_only)
                    .map(|(m, _)| m)
                    .collect();
                let normal = |fourcc| -> Vec<u64> {
                    query_modifiers(query_mods, dpy, fourcc)
                        .into_iter()
                        .filter(|(_, ext_only)| !ext_only)
                        .map(|(m, _)| m)
                        .collect()
                };
                let uv = normal(DRM_FORMAT_GR88);
                let nv12_modifiers: Vec<u64> = normal(DRM_FORMAT_R8)
                    .into_iter()
                    .filter(|m| uv.contains(m))
                    .collect();
                if modifiers.is_empty() && nv12_modifiers.is_empty() {
                    return Err("EGL imports no AB24 or NV12 modifier".into());
                }
                Ok(Dmabuf {
                    dpy,
                    create_image: std::mem::transmute(proc(c"eglCreateImageKHR")?),
                    destroy_image: std::mem::transmute(proc(c"eglDestroyImageKHR")?),
                    gen_textures: std::mem::transmute(proc(c"glGenTextures")?),
                    delete_textures: std::mem::transmute(proc(c"glDeleteTextures")?),
                    bind_texture: std::mem::transmute(proc(c"glBindTexture")?),
                    tex_parameteri: std::mem::transmute(proc(c"glTexParameteri")?),
                    image_target: std::mem::transmute(proc(c"glEGLImageTargetTexture2DOES")?),
                    modifiers,
                    nv12_modifiers,
                })
            }
        }

        /// appsink caps: dmabuf RGBA with the modifiers EGL imports as a 2D texture. None: EGL
        /// imports no RGBA dmabuf.
        pub fn caps(&self) -> Option<gst::Caps> {
            (!self.modifiers.is_empty()).then(|| {
                gst::Caps::builder("video/x-raw")
                    .features(["memory:DMABuf"])
                    .field("format", "DMA_DRM")
                    .field("drm-format", drm_formats("AB24", &self.modifiers))
                    .build()
            })
        }

        /// appsink caps for a decoder's own NV12 dmabuf. None: EGL imports no NV12.
        pub fn nv12_caps(&self) -> Option<gst::Caps> {
            (!self.nv12_modifiers.is_empty()).then(|| {
                gst::Caps::builder("video/x-raw")
                    .features(["memory:DMABuf"])
                    .field("format", "DMA_DRM")
                    .field("drm-format", drm_formats("NV12", &self.nv12_modifiers))
                    .build()
            })
        }

        /// Delete the texture and the EGLImage of a frame the GPU is done with.
        pub fn release(&self, gl: GlFrame) {
            unsafe {
                for (texture, egl_image) in gl.planes {
                    (self.delete_textures)(1, &texture);
                    (self.destroy_image)(self.dpy, egl_image);
                }
            }
        }

        /// One plane as an EGLImage and a GL 2D texture. None: EGL refused it.
        unsafe fn plane_texture(
            &self,
            fourcc: u32,
            (w, h): (i32, i32),
            plane: &Plane,
            modifier: u64,
        ) -> Option<(u32, *const c_void)> {
            let attribs = [
                0x3057,
                w, // EGL_WIDTH
                0x3056,
                h, // EGL_HEIGHT
                0x3271,
                fourcc as i32, // EGL_LINUX_DRM_FOURCC_EXT
                0x3272,
                plane.fd, // EGL_DMA_BUF_PLANE0_FD_EXT
                0x3273,
                plane.offset as i32, // EGL_DMA_BUF_PLANE0_OFFSET_EXT
                0x3274,
                plane.stride, // EGL_DMA_BUF_PLANE0_PITCH_EXT
                0x3443,
                (modifier & 0xffff_ffff) as i32, // EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT
                0x3444,
                (modifier >> 32) as i32, // EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT
                EGL_NONE,
            ];
            unsafe {
                let egl_image = (self.create_image)(
                    self.dpy,
                    std::ptr::null(),
                    EGL_LINUX_DMA_BUF_EXT,
                    std::ptr::null(),
                    attribs.as_ptr(),
                );
                if egl_image.is_null() {
                    return None;
                }
                let mut tex = 0u32;
                (self.gen_textures)(1, &mut tex);
                (self.bind_texture)(GL_TEXTURE_2D, tex);
                (self.tex_parameteri)(GL_TEXTURE_2D, 0x2801, 0x2601); // MIN_FILTER = LINEAR
                (self.tex_parameteri)(GL_TEXTURE_2D, 0x2800, 0x2601); // MAG_FILTER = LINEAR
                (self.tex_parameteri)(GL_TEXTURE_2D, 0x2802, 0x812F); // WRAP_S = CLAMP_TO_EDGE
                (self.tex_parameteri)(GL_TEXTURE_2D, 0x2803, 0x812F); // WRAP_T = CLAMP_TO_EDGE
                (self.image_target)(GL_TEXTURE_2D, egl_image);
                (self.bind_texture)(GL_TEXTURE_2D, 0);
                Some((tex, egl_image))
            }
        }

        /// Import a dmabuf sample as a borrowed Skia image: RGBA as one texture, NV12 as a Y
        /// texture (R8) and a UV texture (GR88) that Skia converts to RGB as it draws. No copy.
        /// (An external texture would convert as it samples, but Skia takes one only with GLES,
        /// and the renderer uses desktop GL where there is one, as Mesa gives on ARM boards.)
        /// Call with the GL context current.
        pub fn import(
            &self,
            gr: &mut gpu::DirectContext,
            sample: &gst::Sample,
        ) -> Option<(Image, GlFrame)> {
            let frame = DrmFrame::from_caps(sample.caps()?)?;
            let buffer = sample.buffer()?;
            let (w, h) = (frame.width, frame.height);
            let modifier = frame.modifier;
            let nv12 = frame.fourcc == DRM_FORMAT_NV12;
            let n_planes = if nv12 { 2 } else { 1 };
            // Plane layout from VideoMeta (the allocation query asks for it); without it, only a
            // linear buffer has a known layout.
            let (offsets, strides): (Vec<usize>, Vec<i32>) =
                match buffer.meta::<gst_video::VideoMeta>() {
                    Some(m) => (m.offset().to_vec(), m.stride().to_vec()),
                    None if modifier == 0 && !nv12 => (vec![0], vec![w * 4]),
                    None if modifier == 0 => (vec![0, (w * h) as usize], vec![w, w]),
                    None => return None,
                };
            // Each plane's fd and offset in it: one memory for all planes, or one per plane
            // (VideoMeta offsets count from the start of the buffer).
            let mut planes = Vec::new();
            for i in 0..n_planes {
                let (mem, before) = match buffer.n_memory() {
                    1 => (buffer.peek_memory(0), 0),
                    n if n == n_planes => {
                        let before: usize = (0..i).map(|j| buffer.peek_memory(j).size()).sum();
                        (buffer.peek_memory(i), before)
                    }
                    _ => return None,
                };
                let fd = mem
                    .downcast_memory_ref::<gst_allocators::DmaBufMemory>()?
                    .fd();
                planes.push(Plane {
                    fd,
                    offset: offsets.get(i)?.checked_sub(before)? + mem.offset(),
                    stride: *strides.get(i)?,
                });
            }
            let mut gl = GlFrame { planes: Vec::new() };
            let layout: &[(u32, u32, i32, i32)] = if nv12 {
                &[
                    (DRM_FORMAT_R8, GL_R8, w, h),
                    (DRM_FORMAT_GR88, GL_RG8, (w + 1) / 2, (h + 1) / 2),
                ]
            } else {
                &[(frame.fourcc, GL_RGBA8, w, h)]
            };
            let mut textures = Vec::new();
            for (plane, &(fourcc, format, pw, ph)) in planes.iter().zip(layout) {
                let Some((tex, image)) =
                    (unsafe { self.plane_texture(fourcc, (pw, ph), plane, modifier) })
                else {
                    self.release(gl);
                    return None;
                };
                gl.planes.push((tex, image));
                // SAFETY: the texture lives until `release`, after the GPU is done with the frame.
                textures.push(unsafe {
                    gpu::backend_textures::make_gl(
                        (pw, ph),
                        gpu::Mipmapped::No,
                        gpu::gl::TextureInfo {
                            target: GL_TEXTURE_2D,
                            id: tex,
                            format,
                            protected: gpu::Protected::No,
                        },
                        "video",
                    )
                });
            }
            // Skia caches GL state; we changed the texture binding behind its back.
            gr.reset(None);
            let image = if nv12 {
                yuv_image(gr, sample, (w, h), &textures)
            } else {
                gpu::images::borrow_texture_from(
                    gr,
                    &textures[0],
                    gpu::SurfaceOrigin::TopLeft,
                    ColorType::RGBA8888,
                    AlphaType::Premul,
                    None,
                )
            };
            match image {
                Some(image) => Some((image, gl)),
                None => {
                    self.release(gl);
                    None
                }
            }
        }
    }

    struct Plane {
        fd: i32,
        offset: usize,
        stride: i32,
    }

    /// The image of an NV12 frame's two plane textures, with the colours of its caps.
    fn yuv_image(
        gr: &mut gpu::DirectContext,
        sample: &gst::Sample,
        size: (i32, i32),
        textures: &[gpu::BackendTexture],
    ) -> Option<Image> {
        use gst_video::{VideoColorMatrix, VideoColorRange};
        use skia_safe::yuva_info::{PlaneConfig, Subsampling};
        use skia_safe::{YUVAInfo, YUVColorSpace};

        let colorimetry = sample
            .caps()?
            .structure(0)?
            .get::<&str>("colorimetry")
            .ok()
            .and_then(|c| c.parse::<gst_video::VideoColorimetry>().ok());
        let (matrix, full) = colorimetry.map_or((VideoColorMatrix::Bt709, false), |c| {
            (c.matrix(), c.range() == VideoColorRange::Range0_255)
        });
        let color_space = match (matrix, full) {
            (VideoColorMatrix::Bt709, false) => YUVColorSpace::Rec709_Limited,
            (VideoColorMatrix::Bt709, true) => YUVColorSpace::Rec709_Full,
            (VideoColorMatrix::Bt2020, false) => YUVColorSpace::BT2020_8bit_Limited,
            (VideoColorMatrix::Bt2020, true) => YUVColorSpace::BT2020_8bit_Full,
            (_, false) => YUVColorSpace::Rec601_Limited,
            (_, true) => YUVColorSpace::JPEG_Full,
        };
        let info = YUVAInfo::new(
            size,
            PlaneConfig::Y_UV,
            Subsampling::S420,
            color_space,
            None,
            None,
        )?;
        let yuva = gpu::YUVABackendTextures::new(&info, textures, gpu::SurfaceOrigin::TopLeft)?;
        gpu::images::texture_from_yuva_textures(gr, &yuva, None)
    }
}

/// Other platforms have no dmabuf. Their zero-copy import (D3D11 texture on Windows, IOSurface
/// on macOS) is not written; video uses the copy path there.
#[cfg(not(target_os = "linux"))]
mod imp {
    use skia_safe::{gpu, Image};

    pub enum GlFrame {}
    pub enum Dmabuf {}

    impl Dmabuf {
        pub fn load(_display: &glutin::display::Display) -> Result<Dmabuf, String> {
            Err("dmabuf import is Linux-only".into())
        }
        pub fn caps(&self) -> Option<gst::Caps> {
            match *self {}
        }
        pub fn nv12_caps(&self) -> Option<gst::Caps> {
            match *self {}
        }
        pub fn release(&self, _gl: GlFrame) {
            match *self {}
        }
        pub fn import(
            &self,
            _gr: &mut gpu::DirectContext,
            _sample: &gst::Sample,
        ) -> Option<(Image, GlFrame)> {
            match *self {}
        }
    }
}
