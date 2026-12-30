// AppState. The state stays 'active', as on Electron (React Native Web leaves it only for a
// hidden page): code such as DevTools restarts its work on each return to 'active', and a
// window that lost the keyboard focus still runs and shows the app. The window's focus comes as
// the 'focus' and 'blur' events of React Native on Android.
import { onHostEvent } from '../renderer/events.js'

const listeners = { change: new Set(), focus: new Set(), blur: new Set(), memoryWarning: new Set() }
let unsubscribe = null

const onFocus = (focused) =>
  listeners[focused ? 'focus' : 'blur'].forEach((fn) => {
    try {
      fn()
    } catch (e) {
      console.error('[lintel] AppState listener failed:', e)
    }
  })

export const AppState = {
  currentState: 'active',
  isAvailable: true,
  addEventListener(type, handler) {
    const set = listeners[type]
    if (!set) {
      console.warn(`[lintel] AppState: no '${type}' event`)
      return { remove() {} }
    }
    unsubscribe ??= onHostEvent('focus', onFocus)
    set.add(handler)
    return { remove: () => set.delete(handler) }
  },
}
