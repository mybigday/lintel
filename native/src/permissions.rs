//! The system's permission for the camera and the microphone, for `navigator.permissions`
//! (src/web/permissions.js, §6.6).
//!
//! macOS asks the user once per app (`AVCaptureDevice`); the answer is then in System Settings.
//! Linux and Windows have no prompt for a desktop app, so it is always granted there.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Media {
    Camera,
    Microphone,
}

impl Media {
    /// The web's permission name.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "camera" => Some(Self::Camera),
            "microphone" => Some(Self::Microphone),
            _ => None,
        }
    }
}

/// The fake devices (camera.rs) need no permission.
fn fake() -> bool {
    #[cfg(feature = "video")]
    return crate::camera::fake_media();
    #[cfg(not(feature = "video"))]
    false
}

/// The web's `PermissionState`: `granted`, `denied` or `prompt`.
pub fn state(media: Media) -> &'static str {
    if fake() {
        return "granted";
    }
    imp::state(media)
}

/// Ask the user, if the system did not ask before. `done` gets whether it is granted, on any
/// thread: the prompt can stay open for a long time.
pub fn request(media: Media, done: impl FnOnce(bool) + Send + 'static) {
    match state(media) {
        "prompt" => imp::request(media, done),
        state => done(state == "granted"),
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::Media;

    pub fn state(_: Media) -> &'static str {
        "granted"
    }

    pub fn request(_: Media, done: impl FnOnce(bool) + Send + 'static) {
        done(true);
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::Media;
    use block2::RcBlock;
    use objc2::runtime::Bool;
    use objc2::{class, msg_send};
    use objc2_foundation::NSString;
    use std::sync::Mutex;

    #[link(name = "AVFoundation", kind = "framework")]
    extern "C" {
        static AVMediaTypeVideo: &'static NSString;
        static AVMediaTypeAudio: &'static NSString;
    }

    fn media_type(media: Media) -> &'static NSString {
        // SAFETY: constants of AVFoundation, which the addon links.
        unsafe {
            match media {
                Media::Camera => AVMediaTypeVideo,
                Media::Microphone => AVMediaTypeAudio,
            }
        }
    }

    pub fn state(media: Media) -> &'static str {
        // SAFETY: the method takes an AVMediaType and returns an AVAuthorizationStatus (NSInteger).
        let status: isize = unsafe {
            msg_send![
                class!(AVCaptureDevice),
                authorizationStatusForMediaType: media_type(media)
            ]
        };
        match status {
            0 => "prompt",
            3 => "granted",
            _ => "denied", // 1: restricted (by a profile), 2: denied
        }
    }

    /// macOS ends the process when the app's Info.plist has no usage description for the device.
    pub fn request(media: Media, done: impl FnOnce(bool) + Send + 'static) {
        // A block can be called again, as far as its type says; `done` only once.
        let done = Mutex::new(Some(done));
        let handler = RcBlock::new(move |granted: Bool| {
            if let Some(done) = done.lock().unwrap().take() {
                done(granted.as_bool());
            }
        });
        // SAFETY: the method copies the block and calls it on a queue of its own; what the block
        // holds is Send.
        unsafe {
            let _: () = msg_send![
                class!(AVCaptureDevice),
                requestAccessForMediaType: media_type(media),
                completionHandler: &*handler
            ];
        }
    }
}
