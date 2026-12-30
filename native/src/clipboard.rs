//! The system clipboard (text), for TextInput and the RNCClipboard module (§4, §6).
//!
//! One `arboard::Clipboard` lives for the whole process: on X11 the owner of a selection must
//! stay alive to serve it, so a short-lived handle would lose a copy at once. Calls come from the
//! app thread; arboard serves X11 requests on its own thread.

use std::sync::Mutex;

static CLIPBOARD: Mutex<Option<arboard::Clipboard>> = Mutex::new(None);

fn with<T>(
    f: impl FnOnce(&mut arboard::Clipboard) -> Result<T, arboard::Error>,
) -> Result<T, String> {
    let mut slot = CLIPBOARD.lock().map_err(|e| e.to_string())?;
    if slot.is_none() {
        *slot = Some(arboard::Clipboard::new().map_err(|e| e.to_string())?);
    }
    f(slot.as_mut().unwrap()).map_err(|e| e.to_string())
}

/// The text on the clipboard; `None` when it holds no text (or another kind of data).
pub fn get_text() -> Result<Option<String>, String> {
    with(|c| match c.get_text() {
        Ok(t) => Ok(Some(t)),
        Err(arboard::Error::ContentNotAvailable) => Ok(None),
        Err(e) => Err(e),
    })
}

pub fn set_text(text: String) -> Result<(), String> {
    with(|c| c.set_text(text))
}
