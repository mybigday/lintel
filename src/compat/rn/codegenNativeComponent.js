// react-native/Libraries/Utilities/codegenNativeComponent: a native component the host does not
// implement yet (react-native-svg's RNSVG* views) becomes the host's placeholder View. Each name
// is logged once, as the stubs do, so the log lists what a screen is missing.
import { requireNativeComponent } from 'react-native'

const logged = new Set()

export default function codegenNativeComponent(name) {
  if (!logged.has(name)) {
    logged.add(name)
    console.warn(`[stub] native component ${name}`)
  }
  return requireNativeComponent(name)
}
