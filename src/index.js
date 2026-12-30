/*
 * react-native-lintel: the `react-native` compatible API of the Lintel native host. The bundler aliases `react-native` to this module.
 */
import { useSyncExternalStore } from 'react'
import normalizeColor from '@react-native/normalize-colors'

import {
  DeviceEventEmitter,
  NativeModules,
  TurboModuleRegistry,
  NativeEventEmitter,
} from './modules/index.js'
import { Animated } from './apis/animated.js'
import { Easing } from './apis/easing.js'
import { canOpenURL, openURL } from './apis/linking.js'
import { flattenStyle } from './renderer/props.js'
import { requireNativeComponent } from './components/core.js'
import native from './native.js'
import { getPathForFile } from './web/file-system.js'

export * from './components/core.js'
export * from './components/touchable.js'
export {
  Animated,
  DeviceEventEmitter,
  Easing,
  NativeModules,
  TurboModuleRegistry,
  NativeEventEmitter,
}
export { render, unmount } from './renderer/index.js'
// Render-thread animation API (§5).
export { animation as NativeAnimation } from './apis/animation.js'
export { NativeImageDecoder } from './gl/images.js'
// Cameras (§4).
export { camera as NativeCamera } from './apis/camera.js'
// Electron's webUtils: getPathForFile(file) of a File from a file picker handle (web/).
export { getPathForFile } from './web/file-system.js'
export const webUtils = { getPathForFile: (file) => getPathForFile(file) }
// react-native-web's element factory; react-native-svg's web build draws through it (svg/).
export { unstable_createElement } from './svg/create-element.js'

// §9 item 1: the proposal is 'desktop'. Platform.select falls back to native, then default.
export { Platform } from './platform.js'

const absoluteFillObject = { position: 'absolute', left: 0, right: 0, top: 0, bottom: 0 }

export const StyleSheet = {
  create: (styles) => styles,
  flatten: (style) => flattenStyle(style) || {},
  compose: (a, b) => (a && b ? [a, b] : a || b),
  absoluteFill: absoluteFillObject,
  absoluteFillObject,
  hairlineWidth: 1,
  setStyleAttributePreprocessor: () => {},
}

// --- window metrics ---

const metrics = { width: 1280, height: 720, scale: 1, fontScale: 1 }
const dimensionListeners = new Set()

export const setWindowMetrics = (m) => {
  Object.assign(metrics, m)
  dimensionListeners.forEach((fn) => fn({ window: { ...metrics }, screen: { ...metrics } }))
}

export const Dimensions = {
  get: () => ({ ...metrics }),
  set: setWindowMetrics,
  addEventListener: (_type, fn) => {
    dimensionListeners.add(fn)
    return { remove: () => dimensionListeners.delete(fn) }
  },
}

let windowSnapshot = { ...metrics }
export const useWindowDimensions = () =>
  useSyncExternalStore(
    (fn) => {
      const sub = Dimensions.addEventListener('change', () => {
        windowSnapshot = { ...metrics }
        fn()
      })
      return () => sub.remove()
    },
    () => windowSnapshot,
  )

export const PixelRatio = {
  get: () => metrics.scale,
  getFontScale: () => metrics.fontScale,
  getPixelSizeForLayoutSize: (size) => Math.round(size * metrics.scale),
  roundToNearestPixel: (size) => Math.round(size * metrics.scale) / metrics.scale,
}

export const useColorScheme = () => 'light'
export const Appearance = {
  getColorScheme: () => 'light',
  addChangeListener: () => ({ remove() {} }),
}
export const I18nManager = {
  isRTL: false,
  allowRTL() {},
  forceRTL() {},
  swapLeftAndRightInRTL() {},
}

export const processColor = (color) => {
  if (color === undefined || color === null || typeof color === 'number') return color
  const c = normalizeColor(color)
  // RN packs processed colors as 0xAARRGGBB.
  return c === null ? undefined : ((c << 24) | (c >>> 8)) >>> 0
}

export const findNodeHandle = (ref) =>
  typeof ref === 'number' ? ref : (ref?.tag ?? ref?._nativeTag ?? null)

// --- small event and system APIs ---

export { AppState } from './apis/app-state.js'

export { Alert } from './apis/alert.js'

export const Linking = {
  openURL,
  canOpenURL,
  getInitialURL: async () => null,
  addEventListener: () => ({ remove() {} }),
}

export const Keyboard = {
  dismiss() {},
  addListener: () => ({ remove() {} }),
  isVisible: () => false,
}

// React batches all updates since 18.
export const unstable_batchedUpdates = (fn, arg) => fn(arg)
// No TV remote on the desktop.
export const useTVEventHandler = () => {}
// tvOS/iOS NSUserDefaults. Desktop settings live in the app's own storage.
export const Settings = {
  get: () => undefined,
  set: () => {},
  watchKeys: () => 0,
  clearWatch: () => {},
}
// The legacy Touchable mixin, read by react-native-svg's SvgTouchableMixin.
export const Touchable = {
  Mixin: {
    touchableHandleStartShouldSetResponder: () => false,
    touchableHandleResponderTerminationRequest: () => true,
    touchableHandleResponderGrant: () => {},
    touchableHandleResponderMove: () => {},
    touchableHandleResponderRelease: () => {},
    touchableHandleResponderTerminate: () => {},
    touchableGetInitialState: () => ({}),
  },
  renderDebugView: () => null,
}
export const BackHandler = { addEventListener: () => ({ remove() {} }), exitApp() {} }
export const Vibration = { vibrate() {}, cancel() {} }
export const Share = { share: async () => ({ action: 'dismissedAction' }) }
export const LogBox = { ignoreLogs() {}, ignoreAllLogs() {} }

export const InteractionManager = {
  runAfterInteractions: (task) => {
    const p = new Promise((resolve) =>
      setTimeout(() => resolve(typeof task === 'function' ? task() : task?.gen?.()), 0),
    )
    return { then: p.then.bind(p), done: p.then.bind(p), cancel() {} }
  },
  createInteractionHandle: () => 0,
  clearInteractionHandle() {},
}

export const LayoutAnimation = {
  configureNext() {},
  create: () => ({}),
  Presets: { easeInEaseOut: {}, linear: {}, spring: {} },
  Types: {},
  Properties: {},
}

export const UIManager = {
  measure: (tag, cb) => {
    const m = native.measure(tag)
    if (m) cb(m.x, m.y, m.width, m.height, m.pageX, m.pageY)
  },
  setLayoutAnimationEnabledExperimental() {},
  getViewManagerConfig: () => null,
  hasViewManagerConfig: () => false,
}

export const AppRegistry = {
  registry: new Map(),
  registerComponent(key, getComponent) {
    this.registry.set(key, getComponent)
    return key
  },
  getApplication(key) {
    return this.registry.get(key)
  },
}

// React Native's PanResponder on the host responder system, with its gesture state: the start
// point (x0, y0), the latest point (moveX, moveY), the distance (dx, dy) and the speed in px/ms
// (vx, vy). The host has one pointer, so numberActiveTouches is 0 or 1.
let nextGestureId = 1
export const PanResponder = {
  create: (config) => {
    const g = {}
    const reset = () =>
      Object.assign(g, {
        stateID: nextGestureId++,
        moveX: 0,
        moveY: 0,
        x0: 0,
        y0: 0,
        dx: 0,
        dy: 0,
        vx: 0,
        vy: 0,
        numberActiveTouches: 0,
        _accountsForMovesUpTo: 0,
      })
    const update = (e, active) => {
      const { pageX, pageY } = e.nativeEvent
      const time = e.nativeEvent.timestamp ?? Date.now()
      const dt = time - g._accountsForMovesUpTo
      if (dt > 0) {
        g.vx = (pageX - g.moveX) / dt
        g.vy = (pageY - g.moveY) / dt
      }
      g.moveX = pageX
      g.moveY = pageY
      g.dx = pageX - g.x0
      g.dy = pageY - g.y0
      g.numberActiveTouches = active ? 1 : 0
      g._accountsForMovesUpTo = time
    }
    reset()
    return {
      panHandlers: {
        onStartShouldSetResponder: (e) => config.onStartShouldSetPanResponder?.(e, g) ?? false,
        onResponderGrant: (e) => {
          reset()
          const { pageX, pageY } = e.nativeEvent
          Object.assign(g, { x0: pageX, y0: pageY, moveX: pageX, moveY: pageY })
          g.numberActiveTouches = 1
          g._accountsForMovesUpTo = e.nativeEvent.timestamp ?? Date.now()
          config.onPanResponderGrant?.(e, g)
        },
        onResponderMove: (e) => {
          update(e, true)
          config.onPanResponderMove?.(e, g)
        },
        onResponderRelease: (e) => {
          update(e, false)
          config.onPanResponderRelease?.(e, g)
        },
        onResponderTerminate: (e) => {
          update(e, false)
          config.onPanResponderTerminate?.(e, g)
        },
      },
    }
  },
}

export const codegenNativeComponent = (name) => requireNativeComponent(name)
export const codegenNativeCommands = () => ({})
