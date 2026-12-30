// expo-gl's GLView on the native host (§11.9): a `GlView` host node shows the frames of a
// WebGL 2 context (src/gl/webgl2.js) that the app draws on this thread. The drawing buffer is
// the view's layout size times the pixel ratio; `endFrameEXP()` shows what was drawn.
import {
  createElement as h,
  forwardRef,
  useEffect,
  useImperativeHandle,
  useRef,
  useState,
} from 'react'

import { PixelRatio } from '../index.js'
import { createContext } from '../gl/webgl2.js'

const pixels = (v) => Math.max(1, Math.round(v * PixelRatio.get()))

// A stand-in for the <canvas> of a browser, for libraries that read `gl.canvas`. The drawing
// buffer follows the view's layout times the pixel ratio until the app sets the canvas `width`
// or `height` (three's setSize does, with its own pixel ratio); then the app's size holds, as on
// a canvas element. A new size applies at the next GL call, so width then height resize once.
export const createCanvasShim = (cssWidth, cssHeight) => {
  const listeners = new Map()
  let context = null
  let css = [cssWidth, cssHeight]
  let size = css.map(pixels)
  let appSized = false
  const resize = () => context?._requestSize(size[0], size[1])
  const canvas = {
    style: {},
    get width() {
      return size[0]
    },
    set width(v) {
      appSized = true
      size = [Math.max(1, Math.floor(v)), size[1]]
      resize()
    },
    get height() {
      return size[1]
    },
    set height(v) {
      appSized = true
      size = [size[0], Math.max(1, Math.floor(v))]
      resize()
    },
    get clientWidth() {
      return css[0]
    },
    get clientHeight() {
      return css[1]
    },
    getContext: (_type, attributes) => {
      context?._setAttributes(attributes)
      return context
    },
    getBoundingClientRect: () => ({
      x: 0,
      y: 0,
      left: 0,
      top: 0,
      width: css[0],
      height: css[1],
      right: css[0],
      bottom: css[1],
    }),
    addEventListener(type, listener) {
      if (!listeners.has(type)) listeners.set(type, new Set())
      listeners.get(type).add(listener)
    },
    removeEventListener(type, listener) {
      listeners.get(type)?.delete(listener)
    },
    dispatchEvent(event) {
      if (!event.target) event.target = canvas
      for (const listener of listeners.get(event.type) ?? []) listener(event)
      return true
    },
    setPointerCapture() {},
    releasePointerCapture() {},
    hasPointerCapture: () => false,
    focus() {},
    _attach(ctx) {
      context = ctx
    },
    // The view's layout size, in layout units.
    _layout(width, height) {
      css = [width, height]
      if (appSized) return
      size = css.map(pixels)
      resize()
    },
  }
  // Controls (OrbitControls...) take the canvas as their document and root node.
  canvas.ownerDocument = canvas
  canvas.getRootNode = () => canvas
  return canvas
}

const GLView = forwardRef(
  ({ onContextCreate, msaaSamples = 4, enableExperimentalWorkletSupport, ...rest }, ref) => {
    const glRef = useRef(null)
    const [contextId, setContextId] = useState(0)
    const onCreate = useRef(onContextCreate)
    onCreate.current = onContextCreate

    useImperativeHandle(ref, () => ({
      createCameraTextureAsync: () => Promise.reject(new Error('GLView: no camera textures')),
      takeSnapshotAsync: () => Promise.reject(new Error('GLView: no snapshots yet')),
      destroyObjectAsync: () => Promise.resolve(true),
    }))

    const onLayout = (e) => {
      rest.onLayout?.(e)
      const { width, height } = e.nativeEvent.layout
      const gl = glRef.current
      if (gl) {
        gl.canvas._layout(width, height)
        return
      }
      const canvas = createCanvasShim(width, height)
      const created = createContext(canvas, canvas.width, canvas.height, {
        antialias: msaaSamples > 0,
      })
      if (!created) {
        console.warn('[lintel] GLView: no GL on this backend')
        return
      }
      canvas._attach(created)
      glRef.current = created
      setContextId(created._id)
      onCreate.current?.(created)
    }

    useEffect(
      () => () => {
        glRef.current?._destroy()
        glRef.current = null
      },
      [],
    )

    return h('GlView', { ...rest, onLayout, glContext: contextId })
  },
)
GLView.displayName = 'GLView'

export { GLView }
export default { GLView }
