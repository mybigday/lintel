//! OS-specific pieces, each behind one function. Lintel targets Linux, Windows and macOS.

use glutin::display::DisplayApiPreference;
use raw_window_handle::RawWindowHandle;

pub enum Priority {
    /// The render thread: it runs before inference (§2).
    Render,
    /// Image decoding and other work that must not delay frames.
    Background,
}

/// Set the priority of the calling thread. Best effort: an error keeps the default.
pub fn set_thread_priority(p: Priority) {
    imp::set_thread_priority(p)
}

/// The GL API for the window surface. A Metal (macOS) or D3D (Windows) Skia backend would
/// replace GL there; there is none yet.
pub fn gl_display_preference(_window: RawWindowHandle) -> DisplayApiPreference {
    #[cfg(target_os = "windows")]
    return DisplayApiPreference::WglThenEgl(Some(_window));
    #[cfg(target_os = "macos")]
    return DisplayApiPreference::Cgl;
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    return DisplayApiPreference::Egl;
}

/// The folder of the addon file (what the app ships next to it: our WPE build in lib/ on Linux,
/// the GStreamer runtime on Windows and macOS).
pub fn addon_dir() -> Option<std::path::PathBuf> {
    #[cfg(unix)]
    {
        let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
        let here = addon_dir as *const std::ffi::c_void;
        if unsafe { libc::dladdr(here, &mut info) } == 0 || info.dli_fname.is_null() {
            return None;
        }
        use std::os::unix::ffi::OsStrExt;
        let path = unsafe { std::ffi::CStr::from_ptr(info.dli_fname) };
        let path = std::path::PathBuf::from(std::ffi::OsStr::from_bytes(path.to_bytes()));
        return path.parent().map(std::path::Path::to_path_buf);
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        #[link(name = "kernel32")]
        extern "system" {
            fn GetModuleHandleExW(flags: u32, name: *const u16, module: *mut *mut c_void) -> i32;
            fn GetModuleFileNameW(module: *mut c_void, name: *mut u16, size: u32) -> u32;
        }
        use std::ffi::c_void;
        // FROM_ADDRESS | UNCHANGED_REFCOUNT: the module that holds this function.
        const FLAGS: u32 = 0x4 | 0x2;
        let mut module = std::ptr::null_mut();
        let here = addon_dir as *const u16;
        if unsafe { GetModuleHandleExW(FLAGS, here, &mut module) } == 0 {
            return None;
        }
        let mut buf = vec![0u16; 32768];
        let n = unsafe { GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) };
        if n == 0 {
            return None;
        }
        let path = std::path::PathBuf::from(std::ffi::OsString::from_wide(&buf[..n as usize]));
        return path.parent().map(std::path::Path::to_path_buf);
    }
    #[allow(unreachable_code)]
    None
}

/// gst::init, with the GStreamer runtime a release carries (Windows and macOS,
/// packaging/gstreamer-runtime.mjs): its plugins, and only those (not a GStreamer the machine
/// may have, of another version), with their own registry file. The loader finds the libraries
/// themselves: next to the addon on Windows, in Contents/Frameworks by rpath on macOS. Without
/// that folder (Linux, development builds) the machine's GStreamer is used.
#[cfg(feature = "video")]
pub fn gst_init() -> Result<(), gst::glib::Error> {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // Windows: gstreamer-1.0/ next to the addon. macOS: Contents/Resources/gstreamer-1.0 (the
        // addon is in Contents/Resources/app).
        let bundled = addon_dir().map(|d| match cfg!(target_os = "macos") {
            true => d.join("../gstreamer-1.0"),
            false => d.join("gstreamer-1.0"),
        });
        let Some(dir) = bundled.filter(|p| p.is_dir()) else {
            return;
        };
        // Windows: GLib loads a plugin with a plain LoadLibrary, which does not look in the
        // addon's folder for the plugin's own libraries (avcodec, ...); the addon's own were found
        // there because Node loads it with LOAD_WITH_ALTERED_SEARCH_PATH.
        #[cfg(windows)]
        if let Some(addon) = dir.parent() {
            use std::os::windows::ffi::OsStrExt;
            #[link(name = "kernel32")]
            extern "system" {
                fn SetDllDirectoryW(path: *const u16) -> i32;
            }
            let wide: Vec<u16> = addon.as_os_str().encode_wide().chain([0]).collect();
            unsafe { SetDllDirectoryW(wide.as_ptr()) };
        }
        std::env::set_var("GST_PLUGIN_SYSTEM_PATH_1_0", &dir);
        std::env::remove_var("GST_PLUGIN_PATH_1_0");
        std::env::set_var(
            "GST_REGISTRY_1_0",
            std::env::temp_dir().join("lintel-gstreamer-registry.bin"),
        );
        // No plugin scanner is bundled: read the plugins in the process, and never run the
        // scanner of a GStreamer that the machine may have.
        std::env::set_var("GST_REGISTRY_FORK", "no");
        std::env::remove_var("GST_PLUGIN_SCANNER_1_0");
        // GIO's TLS module (HTTPS sources), next to the plugin folder: GIO would look in the
        // build machine's prefix.
        let Some(parent) = dir.parent() else { return };
        let gio = parent.join("gio").join("modules");
        if gio.is_dir() {
            std::env::set_var("GIO_MODULE_DIR", gio);
        }
    });
    gst::init()
}

#[cfg(target_os = "linux")]
mod imp {
    use super::Priority;

    /// Linux threads have their own nice value. A negative value needs CAP_SYS_NICE.
    pub fn set_thread_priority(p: Priority) {
        let nice = match p {
            Priority::Render => std::env::var("LINTEL_RENDER_NICE")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(-5),
            Priority::Background => 5,
        };
        unsafe {
            let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
            libc::setpriority(libc::PRIO_PROCESS, tid, nice);
        }
        if matches!(p, Priority::Render) {
            set_util_min(
                std::env::var("LINTEL_RENDER_UCLAMP_MIN")
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(512),
            );
        }
    }

    /// `struct sched_attr` (linux/sched/types.h), with the utilization clamps.
    #[repr(C)]
    struct SchedAttr {
        size: u32,
        sched_policy: u32,
        sched_flags: u64,
        sched_nice: i32,
        sched_priority: u32,
        sched_runtime: u64,
        sched_deadline: u64,
        sched_period: u64,
        sched_util_min: u32,
        sched_util_max: u32,
    }

    const SCHED_FLAG_KEEP_POLICY: u64 = 0x08;
    const SCHED_FLAG_KEEP_PARAMS: u64 = 0x10;
    const SCHED_FLAG_UTIL_CLAMP_MIN: u64 = 0x20;

    /// Ask schedutil for at least `min` of 1024 of a CPU's capacity while this thread runs
    /// (`uclamp.min`). The render thread blocks at each vblank, so its load looks small: on the
    /// QCS6490 it stayed on the little cores at a low clock and missed frames (54 fps for 60
    /// animations, 46 fps for 4 Lotties; Electron spreads the work over more threads). With 512:
    /// 60 fps. It needs no privilege; a kernel without `CONFIG_UCLAMP_TASK` refuses it, which
    /// changes nothing. It does not hold the clock up while the thread sleeps.
    fn set_util_min(min: u32) {
        if min == 0 {
            return;
        }
        let attr = SchedAttr {
            size: std::mem::size_of::<SchedAttr>() as u32,
            sched_policy: 0,
            sched_flags: SCHED_FLAG_KEEP_POLICY
                | SCHED_FLAG_KEEP_PARAMS
                | SCHED_FLAG_UTIL_CLAMP_MIN,
            sched_nice: 0,
            sched_priority: 0,
            sched_runtime: 0,
            sched_deadline: 0,
            sched_period: 0,
            sched_util_min: min.min(1024),
            sched_util_max: 1024,
        };
        // pid 0: the calling thread.
        unsafe { libc::syscall(libc::SYS_sched_setattr, 0, &attr as *const SchedAttr, 0) };
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::Priority;

    /// macOS schedules by QoS class; nice values apply to the whole process.
    pub fn set_thread_priority(p: Priority) {
        let class = match p {
            Priority::Render => libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE,
            Priority::Background => libc::qos_class_t::QOS_CLASS_UTILITY,
        };
        unsafe {
            libc::pthread_set_qos_class_self_np(class, 0);
        }
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use super::Priority;
    use std::ffi::c_void;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentThread() -> *mut c_void;
        fn SetThreadPriority(thread: *mut c_void, priority: i32) -> i32;
    }

    pub fn set_thread_priority(p: Priority) {
        let level = match p {
            Priority::Render => 2,      // THREAD_PRIORITY_HIGHEST
            Priority::Background => -1, // THREAD_PRIORITY_BELOW_NORMAL
        };
        unsafe {
            SetThreadPriority(GetCurrentThread(), level);
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
mod imp {
    pub fn set_thread_priority(_p: super::Priority) {}
}
