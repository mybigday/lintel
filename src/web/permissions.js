// `navigator.permissions` for the camera and the microphone: the system's permission (macOS asks the
// user once per app; Linux and Windows have no prompt, so they answer 'granted'). As the web's
// Permissions API, with `request` of its draft (WICG), as react-native-webrtc has it: an app can ask
// before it opens a device. There is no 'change' event; `state` is the system's at each read.
import native from '../native.js'

const NAMES = new Set(['camera', 'microphone'])

const nameOf = (descriptor) => {
  const name = descriptor?.name
  if (!NAMES.has(name)) throw new TypeError(`Permissions: '${name}' is not a supported permission`)
  return name
}

export class PermissionStatus extends EventTarget {
  onchange = null

  constructor(name) {
    super()
    this.name = name
  }

  /** 'granted', 'denied' or 'prompt' (the user was not asked yet) */
  get state() {
    return native.mediaPermission(this.name)
  }
}

export const permissions = {
  query: async (descriptor) => new PermissionStatus(nameOf(descriptor)),

  /** Ask the user, if the system did not ask before. */
  request: async (descriptor) => {
    const name = nameOf(descriptor)
    await native.requestMediaPermission(name)
    return new PermissionStatus(name)
  },
}
