//! Native file and folder pickers, for the web's showOpenFilePicker, showSaveFilePicker and
//! showDirectoryPicker (src/web/file-system.js, §6).
//!
//! The dialog belongs to the platform loop (GTK `FileChooserNative` on Linux, which uses the
//! desktop portal where there is one; rfd on Windows and macOS). The caller waits on a libuv
//! worker thread, so the JS thread and the window stay live while the dialog is open.

use std::sync::mpsc;

/// What to pick.
#[derive(Debug, Clone, Default)]
pub struct OpenDialog {
    pub title: Option<String>,
    /// Folders in place of files.
    pub directory: bool,
    pub multiple: bool,
    /// A file name to save to (a save dialog), in place of files to open.
    pub save: bool,
    /// The folder to open in, or a file to select in its folder.
    pub default_path: Option<String>,
    /// Named lists of extensions with no dot; `*` is every file.
    pub filters: Vec<(String, Vec<String>)>,
}

/// The paths picked (empty: canceled), or why no dialog opened.
pub type Reply = mpsc::Sender<Result<Vec<String>, String>>;

/// Open a dialog and wait for the paths picked. Call off the platform thread.
pub fn open(options: OpenDialog) -> Result<Vec<String>, String> {
    let (tx, rx) = mpsc::channel();
    crate::platform::open_dialog(options, tx)?;
    rx.recv()
        .map_err(|_| "the dialog closed with no answer".to_string())?
}

/// A glob that matches `ext` in any case (GTK 3 patterns are case-sensitive).
#[cfg(target_os = "linux")]
pub fn pattern(ext: &str) -> String {
    if ext == "*" {
        return "*".into();
    }
    let mut p = String::from("*.");
    for c in ext.chars() {
        let (lo, up) = (c.to_lowercase().next(), c.to_uppercase().next());
        match (lo, up) {
            (Some(l), Some(u)) if l != u => {
                p.push('[');
                p.push(l);
                p.push(u);
                p.push(']');
            }
            // `[`, `]`, `*` and `?` are glob syntax: put each in a set of its own.
            _ if "[]*?".contains(c) => {
                p.push('[');
                p.push(c);
                p.push(']');
            }
            _ => p.push(c),
        }
    }
    p
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    #[test]
    fn pattern_ignores_case() {
        assert_eq!(super::pattern("jpg"), "*.[jJ][pP][gG]");
        assert_eq!(super::pattern("tar.gz"), "*.[tT][aA][rR].[gG][zZ]");
        assert_eq!(super::pattern("*"), "*");
    }
}
