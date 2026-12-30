import native from '../native.js'
import { EV } from '../schema.js'
import { instances } from './host.js'
import { animationFinished } from '../apis/animation.js'

// `unclaimedpress` ({ id, x, y }): a press that no view took as responder (a window without a
// frame moves on one in its drag area, as Electron's setupWindowDrag).
const listeners = {
  close: new Set(),
  rtc: new Set(),
  keyboard: new Set(),
  contextmenu: new Set(),
  unclaimedpress: new Set(),
  // (focused): the window got or lost the keyboard focus
  focus: new Set(),
}

export const onHostEvent = (name, fn) => {
  listeners[name].add(fn)
  return () => listeners[name].delete(fn)
}

const syntheticEvent = (nativeEvent, target) => ({
  nativeEvent,
  target,
  currentTarget: target,
  timeStamp: nativeEvent.timestamp ?? Date.now(),
  persist() {},
  preventDefault() {},
  stopPropagation() {},
  isDefaultPrevented: () => false,
  isPropagationStopped: () => false,
})

// A handler that throws must not drop the rest of the event batch.
const run = (name, handler, arg) => {
  try {
    handler(arg)
  } catch (e) {
    console.error(`[lintel] ${name} handler failed:`, e)
  }
}

const call = (tag, name, nativeEvent) => {
  const handler = instances.get(tag)?.props?.[name]
  if (typeof handler === 'function') run(name, handler, syntheticEvent(nativeEvent, tag))
}

// react-native-video calls its handlers with the payload itself, not a synthetic event.
const callData = (tag, name, data) => {
  const handler = instances.get(tag)?.props?.[name]
  if (typeof handler === 'function') run(name, handler, data)
}

const VIDEO = { LOAD: 1, PROGRESS: 2, END: 3, ERROR: 4, BUFFER: 5, READY: 6 }

const dispatchVideo = (tag, kind, a, b, c, message) => {
  switch (kind) {
    case VIDEO.LOAD:
      callData(tag, 'onLoad', {
        duration: a,
        currentTime: 0,
        naturalSize: { width: b, height: c, orientation: b >= c ? 'landscape' : 'portrait' },
      })
      break
    case VIDEO.PROGRESS:
      callData(tag, 'onProgress', {
        currentTime: a,
        duration: b,
        playableDuration: b,
        seekableDuration: b,
      })
      break
    case VIDEO.END:
      callData(tag, 'onEnd', {})
      break
    case VIDEO.ERROR:
      callData(tag, 'onError', { message, error: { errorString: message } })
      break
    case VIDEO.BUFFER:
      callData(tag, 'onBuffer', { isBuffering: a === 1 })
      break
    case VIDEO.READY:
      callData(tag, 'onReadyForDisplay', {})
      break
  }
}

// ScrollView events (native/src/scroll.rs), by kind.
const SCROLL_HANDLERS = [
  undefined,
  'onScroll',
  'onScrollBeginDrag',
  'onScrollEndDrag',
  'onMomentumScrollBegin',
  'onMomentumScrollEnd',
]

const dispatchScroll = (tag, kind, [x, y, contentWidth, contentHeight, width, height]) => {
  const name = SCROLL_HANDLERS[kind]
  if (!name) return
  call(tag, name, {
    contentOffset: { x, y },
    contentSize: { width: contentWidth, height: contentHeight },
    layoutMeasurement: { width, height },
    contentInset: { top: 0, left: 0, bottom: 0, right: 0 },
    zoomScale: 1,
    target: tag,
  })
}

const LOTTIE = { FINISH: 1, LOOP: 2, FAILURE: 3 }

// lottie-react-native calls its handlers with plain arguments.
const dispatchLottie = (tag, kind, a, message) => {
  const props = instances.get(tag)?.props
  if (kind === LOTTIE.FINISH) props?.onAnimationFinish?.(a === 1)
  else if (kind === LOTTIE.LOOP) props?.onAnimationLoop?.()
  else if (kind === LOTTIE.FAILURE) props?.onAnimationFailure?.(message)
}

const WEB = { LOAD_START: 1, LOAD: 2, MESSAGE: 3, ERROR: 4 }

// react-native-webview's events (native/src/webview.rs).
const dispatchWeb = (tag, kind, a, s) => {
  const props = instances.get(tag)?.props
  if (!props) return
  const handle = (name, nativeEvent) => {
    if (typeof props[name] === 'function') run(name, () => props[name]({ nativeEvent }))
  }
  if (kind === WEB.LOAD_START) handle('onWebLoadStart', { url: s })
  else if (kind === WEB.LOAD) handle('onWebLoad', { url: s })
  else if (kind === WEB.MESSAGE) handle('onWebMessage', { data: s })
  else if (kind === WEB.ERROR) handle('onWebError', { code: a, description: s })
}

const RIVE = {
  PLAY: 1,
  PAUSE: 2,
  STOP: 3,
  LOOP_END: 4,
  STATE_CHANGED: 5,
  ERROR: 6,
  EVENT: 7,
}

// rive-react-native calls its handlers with plain arguments (native/src/rive.rs).
const dispatchRive = (tag, kind, a, s1, s2) => {
  const props = instances.get(tag)?.props
  if (!props) return
  const handle = (name, ...args) => {
    if (typeof props[name] === 'function') run(name, () => props[name](...args))
  }
  if (kind === RIVE.PLAY) handle('onPlay', s1, a === 1)
  else if (kind === RIVE.PAUSE) handle('onPause', s1, a === 1)
  else if (kind === RIVE.STOP) handle('onStop', s1, a === 1)
  else if (kind === RIVE.LOOP_END) handle('onLoopEnd', s1, s2)
  else if (kind === RIVE.STATE_CHANGED) handle('onStateChanged', s1, s2)
  else if (kind === RIVE.ERROR) handle('onError', { message: s1 })
  else if (kind === RIVE.EVENT) handle('onRiveEventReceived', JSON.parse(s1))
}

/*
 * Decode one event batch from the render thread (§3.3). Each event is an opcode and its
 * integer arguments in `ops`; its numbers are read from `nums` in order.
 */
export const dispatchEvents = (...args) => {
  // napi passes the (ops, nums, strings) tuple as one array argument.
  const [ops, nums, strings] = args.length === 1 ? args[0] : args
  let i = 0
  let n = 0
  while (i < ops.length) {
    const type = ops[i]
    switch (type) {
      case EV.LAYOUT: {
        const [x, y, width, height] = nums.subarray(n, n + 4)
        call(ops[i + 1], 'onLayout', { layout: { x, y, width, height }, target: ops[i + 1] })
        i += 2
        n += 4
        break
      }
      case EV.TEXT_LAYOUT: {
        const tag = ops[i + 1]
        const count = ops[i + 2]
        const lines = []
        for (let k = 0; k < count; k++) {
          const [x, y, width, height, ascender, descender] = nums.subarray(n, n + 6)
          lines.push({
            x,
            y,
            width,
            height,
            ascender,
            descender,
            capHeight: ascender,
            xHeight: ascender / 2,
            text: strings[ops[i + 3 + k]],
          })
          n += 6
        }
        call(tag, 'onTextLayout', { lines, target: tag })
        i += 3 + count
        break
      }
      case EV.POINTER: {
        const phase = ops[i + 1]
        const id = ops[i + 2]
        const len = ops[i + 3]
        const path = Array.from(ops.subarray(i + 4, i + 4 + len))
        handlePointer(phase, id, nums[n], nums[n + 1], nums[n + 2], path)
        i += 4 + len
        n += 3
        break
      }
      case EV.RTC:
        // ops [EV, str]: a WebRTC event as JSON (native/src/rtc.rs, src/modules/builtin/webrtc.js)
        listeners.rtc.forEach((fn) => fn(JSON.parse(strings[ops[i + 1]])))
        i += 2
        break
      case EV.KEYBOARD: {
        // ops [EV, flags (1 down, 2 repeat), mods, key str, code str] (native/src/render.rs)
        const flags = ops[i + 1]
        const ev = {
          down: (flags & 1) !== 0,
          repeat: (flags & 2) !== 0,
          mods: ops[i + 2],
          key: strings[ops[i + 3]],
          code: strings[ops[i + 4]],
        }
        listeners.keyboard.forEach((fn) => run('keyboard', fn, ev))
        i += 5
        break
      }
      case EV.CONTEXT_MENU: {
        // ops [EV], nums [x, y]: the right mouse button was released (native/src/render.rs)
        const ev = { x: nums[n], y: nums[n + 1] }
        listeners.contextmenu.forEach((fn) => run('contextmenu', fn, ev))
        i += 1
        n += 2
        break
      }
      case EV.WHEEL: {
        // ops [EV, len, ...path], nums [x, y, dx, dy, timestamp] (native/src/render.rs)
        const len = ops[i + 1]
        const path = Array.from(ops.subarray(i + 2, i + 2 + len))
        handleWheel(path, nums[n], nums[n + 1], nums[n + 2], nums[n + 3], nums[n + 4])
        i += 2 + len
        n += 5
        break
      }
      case EV.IMAGE: {
        const tag = ops[i + 1]
        const kind = ops[i + 2]
        const message = strings[ops[i + 3]]
        const [width, height] = nums.subarray(n, n + 2)
        if (kind === 1) {
          const ev = { width, height, source: { width, height, uri: message } }
          call(tag, 'onLoad', ev)
        } else {
          call(tag, 'onError', { error: message })
        }
        call(tag, 'onLoadEnd', {})
        i += 4
        n += 2
        break
      }
      case EV.VIDEO: {
        // ops [EV, tag, kind, strIdx], nums [a, b, c] (native/src/video.rs)
        const tag = ops[i + 1]
        const [a, b, c] = nums.subarray(n, n + 3)
        dispatchVideo(tag, ops[i + 2], a, b, c, strings[ops[i + 3]])
        i += 4
        n += 3
        break
      }
      case EV.LOTTIE:
        // ops [EV, tag, kind, strIdx], nums [a] (native/src/lottie.rs)
        dispatchLottie(ops[i + 1], ops[i + 2], nums[n], strings[ops[i + 3]])
        i += 4
        n += 1
        break
      case EV.RIVE:
        // ops [EV, tag, kind, str1, str2], nums [a] (native/src/rive.rs)
        dispatchRive(ops[i + 1], ops[i + 2], nums[n], strings[ops[i + 3]], strings[ops[i + 4]])
        i += 5
        n += 1
        break
      case EV.WEB:
        // ops [EV, tag, kind, str], nums [a] (native/src/webview.rs)
        dispatchWeb(ops[i + 1], ops[i + 2], nums[n], strings[ops[i + 3]])
        i += 4
        n += 1
        break
      case EV.SCROLL:
        // ops [EV, tag, kind], nums [x, y, contentWidth, contentHeight, width, height]
        dispatchScroll(ops[i + 1], ops[i + 2], nums.subarray(n, n + 6))
        i += 3
        n += 6
        break
      case EV.TEXT_INPUT:
        // ops [EV, tag, kind, str1, str2], nums [a, b] (native/src/text_input.rs)
        callData(ops[i + 1], 'onTextInputEvent', {
          kind: ops[i + 2],
          s1: strings[ops[i + 3]],
          s2: strings[ops[i + 4]],
          a: nums[n],
          b: nums[n + 1],
        })
        i += 5
        n += 2
        break
      case EV.ANIM_FINISHED:
        animationFinished(ops[i + 1], ops[i + 2] === 1)
        i += 3
        break
      case EV.CLOSE:
        listeners.close.forEach((fn) => fn())
        i += 1
        break
      case EV.FOCUS: {
        const focused = ops[i + 1] === 1
        listeners.focus.forEach((fn) => run('focus', fn, focused))
        i += 2
        break
      }
      default:
        console.warn('[lintel] unknown event', type)
        return
    }
  }
}

/*
 * A small responder system (§3.3): Rust gives the hit path, deepest first. The first node that
 * wants to be responder gets the gesture. Touchables build press handling on top of it.
 */
const PHASE = { DOWN: 1, MOVE: 2, UP: 3, CANCEL: 4, HOVER: 5, LEAVE: 6 }
const responders = new Map() // pointerId → tag

const wants = (tag, e) => {
  const props = instances.get(tag)?.props
  if (!props) return false
  if (props.onStartShouldSetResponder) return !!props.onStartShouldSetResponder(e)
  return false
}

// The views under the pointer, for onPointerEnter/Leave.
let hovered = []

const hoverPath = (path, nativeEvent) => {
  for (const tag of hovered) {
    if (!path.includes(tag)) call(tag, 'onPointerLeave', { ...nativeEvent, target: tag })
  }
  for (const tag of path) {
    if (!hovered.includes(tag)) call(tag, 'onPointerEnter', { ...nativeEvent, target: tag })
  }
  hovered = path
}

// The deepest view on the path with the prop gets the event.
const pointerProp = (path, prop, nativeEvent, target) => {
  const tag = path.find((t) => typeof instances.get(t)?.props?.[prop] === 'function')
  if (tag !== undefined)
    run(prop, instances.get(tag).props[prop], syntheticEvent(nativeEvent, target))
}

const handleWheel = (path, x, y, dx, dy, timestamp) => {
  const target = path[0]
  const origin = target === undefined ? null : native.measure(target)
  pointerProp(
    path,
    'onWheel',
    {
      deltaX: dx,
      deltaY: dy,
      deltaZ: 0,
      deltaMode: 0,
      pageX: x,
      pageY: y,
      locationX: x - (origin?.pageX ?? 0),
      locationY: y - (origin?.pageY ?? 0),
      timestamp,
      target,
    },
    target,
  )
}

const handlePointer = (phase, id, x, y, timestamp, path) => {
  const target = path[0]
  // As in React Native, locationX/Y are relative to the touched (deepest) view.
  const origin = target === undefined ? null : native.measure(target)
  const touch = {
    identifier: id,
    pageX: x,
    pageY: y,
    locationX: x - (origin?.pageX ?? 0),
    locationY: y - (origin?.pageY ?? 0),
    target,
  }
  const nativeEvent = (tag) => ({
    ...touch,
    timestamp,
    target: tag,
    touches: phase === PHASE.UP ? [] : [touch],
    changedTouches: [touch],
  })
  // Pointer events (onPointerMove/Enter/Leave), as React Native's: with or without a press.
  // Hover moves only come while the pointer is over a view that listens (render.rs).
  if (phase >= PHASE.HOVER) {
    hoverPath(phase === PHASE.LEAVE ? [] : path, nativeEvent(target))
    if (phase === PHASE.HOVER) pointerProp(path, 'onPointerMove', nativeEvent(target), target)
    return
  }
  if (phase === PHASE.MOVE) {
    hoverPath(path, nativeEvent(target))
    pointerProp(path, 'onPointerMove', nativeEvent(target), target)
  }
  if (phase === PHASE.DOWN) {
    const tag = path.find((t) => wants(t, syntheticEvent(nativeEvent(t), t)))
    if (tag === undefined) {
      listeners.unclaimedpress.forEach((fn) => run('unclaimedpress', fn, { id, x, y }))
      return
    }
    responders.set(id, tag)
    call(tag, 'onResponderGrant', nativeEvent(target))
    return
  }
  const tag = responders.get(id)
  if (tag === undefined) return
  if (phase === PHASE.MOVE) {
    call(tag, 'onResponderMove', nativeEvent(target))
  } else {
    responders.delete(id)
    call(
      tag,
      phase === PHASE.UP ? 'onResponderRelease' : 'onResponderTerminate',
      nativeEvent(target),
    )
  }
}
