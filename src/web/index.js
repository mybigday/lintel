// The web APIs that the host gives the app thread (as globals, see app-thread.js): host features
// in the web's shape, so code written for browsers or Electron renderers runs as it is.
// - navigator.clipboard (readText, writeText) and navigator.serial (Web Serial)
// - navigator.permissions (query, request) for the camera and the microphone
// - Audio (HTMLAudioElement), FontFace and `fonts` (a worker's FontFaceSet)
// - window keydown / keyup (KeyboardEvent) and focus / blur
// - showOpenFilePicker, showSaveFilePicker, showDirectoryPicker (File System Access)
// - MediaStreamTrackProcessor and AudioData for react-native-webrtc's audio tracks
import { Audio, MediaError } from './audio.js'
import { clipboard } from './clipboard.js'
import { installFileSystemGlobals } from './file-system.js'
import { FontFace, FontFaceSet, fonts } from './fonts.js'
import { installMediaGlobals } from './media-stream-track-processor.js'
import { permissions, PermissionStatus } from './permissions.js'
import { serial, SerialPort } from './serial.js'
import { installWindowEvents } from './window-events.js'

export { getPathForFile } from './file-system.js'

export const installWebGlobals = () => {
  Object.assign(globalThis.navigator, { clipboard, permissions, serial })
  Object.assign(globalThis, {
    Audio,
    MediaError,
    FontFace,
    FontFaceSet,
    fonts,
    PermissionStatus,
    SerialPort,
  })
  installWindowEvents()
  installFileSystemGlobals()
  installMediaGlobals()
}
