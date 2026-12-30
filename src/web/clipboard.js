// `navigator.clipboard`: text on the system clipboard (the addon's arboard: X11, Wayland, macOS,
// Windows). As the web's async Clipboard API, without a permission prompt (the app owns the
// window). Images (read/write with ClipboardItem) are not done.
import native from '../native.js'

export const clipboard = {
  readText: async () => native.clipboardGetText() ?? '',
  writeText: async (text) => {
    native.clipboardSetText(String(text))
  },
}
