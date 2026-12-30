import { PROP } from '../schema.js'

export const flattenStyle = (style) => {
  if (!style) return undefined
  if (!Array.isArray(style)) return style
  const out = {}
  for (const s of style) {
    const f = flattenStyle(s)
    if (f) Object.assign(out, f)
  }
  return out
}

export const resolveSource = (source) => {
  if (!source) return undefined
  if (typeof source === 'string') return source
  if (Array.isArray(source)) return resolveSource(source[0])
  if (typeof source === 'number') return undefined // bundled assets are not supported yet
  return source.uri || undefined
}

// Props that are not styles but map to native props.
const DIRECT = {
  numberOfLines: (v) => v,
  ellipsizeMode: (v) => v,
  pointerEvents: (v) => v,
  nativeID: (v) => v,
  paused: (v) => !!v,
  muted: (v) => !!v,
  volume: (v) => v,
  repeat: (v) => !!v, // react-native-video name
  loop: (v) => !!v,
  progressUpdateInterval: (v) => v,
  networkCaching: (v) => v, // ms (compat/vlc-player.js)
  videoAspectRatio: (v) => v, // width / height
  // Lottie (components/lottie.js)
  animationJson: (v) => v,
  riveSource: (v) => v,
  webConfig: (v) => v,
  // LinearGradient (compat/stubs/linear-gradient.js): JSON
  linearGradient: (v) => v,
  // Image: RN's blur, and Lintel's imageFilter (JSON: a color matrix, a blur)
  blurRadius: (v) => v,
  imageFilter: (v) => v,
  // BlurView (compat/blur.js): JSON
  backdropFilter: (v) => v,
  // GLView (components/glview.js)
  glContext: (v) => v,
  speed: (v) => v,
  autoPlay: (v) => !!v,
  // ScrollView (components/core.js)
  horizontal: (v) => !!v,
  scrollEnabled: (v) => v !== false,
}

// Props of the host TextInput (components/text-input.js), only on that type. The event count
// comes before the text: Rust reads it when the text arrives.
const TEXT_INPUT = {
  mostRecentEventCount: (v) => v,
  text: (v) => String(v),
  selectionStart: (v) => v,
  selectionEnd: (v) => v,
  editable: (v) => v !== false,
  multiline: (v) => !!v,
  selectionColor: (v) => v,
  cursorColor: (v) => v,
  placeholder: (v) => String(v),
  placeholderTextColor: (v) => v,
  maxLength: (v) => v,
  secureTextEntry: (v) => !!v,
  blurOnSubmit: (v) => !!v,
}
const RENAME = { repeat: 'loop' }

/*
 * React props of a host component → the flat native prop map sent to Rust.
 * Event handlers become booleans so Rust only reports what JS listens to.
 */
export const toNativeProps = (type, props) => {
  const out = {}
  const style = flattenStyle(props.style)
  if (style) {
    for (const key in style) {
      if (PROP[key] && style[key] !== undefined) out[key] = style[key]
    }
    // RN takes the shadow offset as an object; the schema has two numbers.
    if (style.shadowOffset) {
      out.shadowOffsetX = style.shadowOffset.width ?? 0
      out.shadowOffsetY = style.shadowOffset.height ?? 0
    }
  }
  for (const key in DIRECT) {
    if (props[key] !== undefined) out[RENAME[key] || key] = DIRECT[key](props[key])
  }
  if (type === 'TextInput') {
    for (const key in TEXT_INPUT) {
      if (props[key] != null) out[key] = TEXT_INPUT[key](props[key])
    }
  }
  if (props.resizeMode) out.resizeMode = props.resizeMode
  if (type === 'Image' || type === 'Video') {
    const uri = resolveSource(props.source)
    if (uri) out.source = uri
  }
  if (props.onLayout) out.onLayout = true
  if (props.onPointerMove || props.onPointerEnter || props.onPointerLeave) out.onHover = true
  if (props.onWheel) out.onWheel = true
  if (props.onTextLayout) out.onTextLayout = true
  return out
}

// Shallow diff of two native prop maps → [[name, value]] (undefined resets).
export const diffNativeProps = (prev, next) => {
  const changes = []
  for (const key in next) {
    const a = prev[key]
    const b = next[key]
    if (a !== b && !(key === 'transform' && sameTransform(a, b))) changes.push([key, b])
  }
  for (const key in prev) {
    if (!(key in next)) changes.push([key, undefined])
  }
  return changes
}

const sameTransform = (a, b) => {
  if (!Array.isArray(a) || !Array.isArray(b) || a.length !== b.length) return false
  return a.every((item, i) => {
    const o = b[i]
    const keys = Object.keys(item)
    return keys.length === Object.keys(o).length && keys.every((k) => item[k] === o[k])
  })
}
