import { createElement, forwardRef, useEffect, useImperativeHandle, useRef } from 'react'

import { Image, ScrollView, Text, View } from '../components/core.js'
import { flattenStyle } from '../renderer/props.js'
import { Easing } from './easing.js'
import { cancelAnimationFrame, requestAnimationFrame } from './frame.js'

/*
 * JS-driven Animated (the path of Modal and of app code that animates with Animated, §4):
 * values update through rAF and reach the host with setNativeProps, not a React render.
 * NativeAnimation runs on the render thread instead (§5).
 */
class AnimatedNode {
  constructor() {
    this.listeners = new Map()
    this.nextId = 1
  }
  addListener(cb) {
    const id = String(this.nextId++)
    this.listeners.set(id, cb)
    return id
  }
  removeListener(id) {
    this.listeners.delete(id)
  }
  removeAllListeners() {
    this.listeners.clear()
  }
  notify() {
    const value = this.__getValue()
    this.listeners.forEach((cb) => cb({ value }))
  }
  interpolate(config) {
    return new AnimatedInterpolation(this, config)
  }
}

class AnimatedValue extends AnimatedNode {
  constructor(value = 0) {
    super()
    this._value = value
    this._offset = 0
    this._animation = null
    this._children = new Set()
  }
  __getValue() {
    return this._value + this._offset
  }
  setValue(v) {
    this.stopAnimation()
    this._update(v)
  }
  setOffset(o) {
    this._offset = o
  }
  flattenOffset() {
    this._value += this._offset
    this._offset = 0
  }
  extractOffset() {
    this._offset += this._value
    this._value = 0
  }
  _update(v) {
    this._value = v
    this.notify()
    this._children.forEach((c) => c.notify())
  }
  stopAnimation(cb) {
    this._animation?.stop()
    this._animation = null
    cb?.(this.__getValue())
  }
  resetAnimation(cb) {
    this.stopAnimation(cb)
  }
}

class AnimatedValueXY extends AnimatedNode {
  constructor(value = { x: 0, y: 0 }) {
    super()
    this.x = value.x instanceof AnimatedValue ? value.x : new AnimatedValue(value.x)
    this.y = value.y instanceof AnimatedValue ? value.y : new AnimatedValue(value.y)
  }
  __getValue() {
    return { x: this.x.__getValue(), y: this.y.__getValue() }
  }
  setValue({ x, y }) {
    this.x.setValue(x)
    this.y.setValue(y)
  }
  getLayout() {
    return { left: this.x, top: this.y }
  }
  getTranslateTransform() {
    return [{ translateX: this.x }, { translateY: this.y }]
  }
  stopAnimation(cb) {
    this.x.stopAnimation()
    this.y.stopAnimation()
    cb?.(this.__getValue())
  }
}

const interpolateNumber = (x, input, output, extrapolate) => {
  let i = 1
  while (i < input.length - 1 && x > input[i]) i++
  const [i0, i1] = [input[i - 1], input[i]]
  const [o0, o1] = [output[i - 1], output[i]]
  if (extrapolate === 'clamp') x = Math.min(Math.max(x, input[0]), input[input.length - 1])
  const t = i1 === i0 ? 0 : (x - i0) / (i1 - i0)
  if (typeof o0 === 'number') return o0 + (o1 - o0) * t
  // String outputs like '0deg' → '360deg'.
  const n0 = parseFloat(o0)
  const n1 = parseFloat(o1)
  return `${n0 + (n1 - n0) * t}${String(o0).replace(/^[-\d.]+/, '')}`
}

class AnimatedInterpolation extends AnimatedNode {
  constructor(parent, config) {
    super()
    this.parent = parent
    this.config = config
    parent._children?.add(this)
  }
  __getValue() {
    const { inputRange, outputRange, extrapolate, extrapolateLeft, extrapolateRight, easing } =
      this.config
    let x = this.parent.__getValue()
    if (easing) x = easing(x)
    const clampLeft = (extrapolateLeft ?? extrapolate) === 'clamp'
    const clampRight = (extrapolateRight ?? extrapolate) === 'clamp'
    if (clampLeft) x = Math.max(x, inputRange[0])
    if (clampRight) x = Math.min(x, inputRange[inputRange.length - 1])
    return interpolateNumber(x, inputRange, outputRange)
  }
  _children = new Set()
}

// --- animations ---

const frameLoop = (step, done) => {
  let id = null
  let stopped = false
  const tick = (now) => {
    if (stopped) return
    if (step(now)) {
      stopped = true
      done({ finished: true })
    } else {
      id = requestAnimationFrame(tick)
    }
  }
  id = requestAnimationFrame(tick)
  return {
    stop() {
      if (stopped) return
      stopped = true
      cancelAnimationFrame(id)
      done({ finished: false })
    },
  }
}

const timingDriver =
  (value, { toValue, duration = 500, easing = Easing.inOut(Easing.ease), delay = 0 }) =>
  (done) => {
    const from = value.__getValue()
    let start = null
    return frameLoop((now) => {
      start ??= now + delay
      const t = duration <= 0 ? 1 : Math.min(Math.max((now - start) / duration, 0), 1)
      value._update(from + (toValue - from) * easing(t))
      return t >= 1
    }, done)
  }

const springDriver =
  (value, { toValue, stiffness = 100, damping = 10, mass = 1, velocity = 0, friction, tension }) =>
  (done) => {
    const k = tension ?? stiffness
    const c = friction ?? damping
    let x = value.__getValue()
    let v = velocity
    let last = null
    return frameLoop((now) => {
      const dt = Math.min(((last === null ? 16 : now - last) || 16) / 1000, 0.064)
      last = now
      const steps = Math.ceil(dt / 0.004)
      for (let i = 0; i < steps; i++) {
        const a = (-k * (x - toValue) - c * v) / mass
        v += a * (dt / steps)
        x += v * (dt / steps)
      }
      const settled = Math.abs(v) < 0.001 && Math.abs(x - toValue) < 0.001
      value._update(settled ? toValue : x)
      return settled
    }, done)
  }

const makeAnimation = (value, driver) => {
  let handle = null
  return {
    start(cb) {
      if (value instanceof AnimatedValueXY) throw new Error('ValueXY animations are not supported')
      value.stopAnimation()
      handle = driver((res) => {
        value._animation = null
        cb?.(res)
      })
      value._animation = handle
    },
    stop() {
      handle?.stop()
    },
    reset() {
      handle?.stop()
    },
  }
}

const timing = (value, config) => makeAnimation(value, timingDriver(value, config))
const spring = (value, config) => makeAnimation(value, springDriver(value, config))
const decay = (value) =>
  makeAnimation(value, () => (done) => (done({ finished: true }), { stop() {} }))

const sequence = (anims) => {
  let current = -1
  let stopped = false
  return {
    start(cb) {
      stopped = false
      const next = (i) => {
        if (stopped) return
        if (i >= anims.length) return cb?.({ finished: true })
        current = i
        anims[i].start((res) => (res.finished ? next(i + 1) : cb?.(res)))
      }
      next(0)
    },
    stop() {
      stopped = true
      anims[current]?.stop()
    },
    reset() {
      this.stop()
    },
  }
}

const parallel = (anims, { stopTogether = true } = {}) => ({
  start(cb) {
    let left = anims.length
    if (!left) return cb?.({ finished: true })
    let failed = false
    anims.forEach((a) =>
      a.start((res) => {
        if (!res.finished) {
          failed = true
          if (stopTogether) anims.forEach((o) => o.stop())
        }
        if (--left === 0) cb?.({ finished: !failed })
      }),
    )
  },
  stop() {
    anims.forEach((a) => a.stop())
  },
  reset() {
    this.stop()
  },
})

const delay = (ms) =>
  timing(new AnimatedValue(0), { toValue: 1, duration: ms, easing: Easing.linear })
const stagger = (ms, anims) => parallel(anims.map((a, i) => sequence([delay(ms * i), a])))

const loop = (anim, { iterations = -1 } = {}) => {
  let stopped = false
  return {
    start(cb) {
      stopped = false
      let n = 0
      const run = () => {
        if (stopped) return
        if (iterations >= 0 && n++ >= iterations) return cb?.({ finished: true })
        anim.reset?.()
        anim.start((res) => (res.finished ? run() : cb?.(res)))
      }
      run()
    },
    stop() {
      stopped = true
      anim.stop()
    },
    reset() {
      this.stop()
    },
  }
}

// --- components ---

const resolve = (v) => (v instanceof AnimatedNode ? v.__getValue() : v)

const resolveStyle = (style) => {
  const flat = flattenStyle(style)
  if (!flat) return { style: flat, nodes: [] }
  const nodes = []
  const out = {}
  for (const key in flat) {
    const v = flat[key]
    if (key === 'transform' && Array.isArray(v)) {
      out.transform = v.map((t) => {
        const o = {}
        for (const k in t) {
          if (t[k] instanceof AnimatedNode) nodes.push(t[k])
          o[k] = resolve(t[k])
        }
        return o
      })
    } else {
      if (v instanceof AnimatedNode) nodes.push(v)
      out[key] = resolve(v)
    }
  }
  return { style: out, nodes }
}

const createAnimatedComponent = (Component) => {
  const C = forwardRef((props, ref) => {
    const inner = useRef(null)
    useImperativeHandle(ref, () => inner.current)
    const { style, nodes } = resolveStyle(props.style)
    const latest = useRef(props.style)
    latest.current = props.style
    useEffect(() => {
      const ids = nodes.map((n) => [
        n,
        n.addListener(() =>
          inner.current?.setNativeProps?.({ style: resolveStyle(latest.current).style }),
        ),
      ])
      return () => ids.forEach(([n, id]) => n.removeListener(id))
    })
    return createElement(Component, { ...props, style, ref: inner })
  })
  C.displayName = `Animated(${Component.displayName || Component.name || 'Component'})`
  return C
}

// Set the values `mapping` names from the matching places of `value`, as RN's Animated.event
// without the native driver: an Animated.Value takes a number, a ValueXY takes `{ x, y }`.
const applyMapping = (mapping, value) => {
  if (mapping instanceof AnimatedValue) {
    if (typeof value === 'number') mapping.setValue(value)
  } else if (mapping instanceof AnimatedValueXY) {
    if (value && typeof value === 'object') mapping.setValue(value)
  } else if (mapping && typeof mapping === 'object' && value && typeof value === 'object') {
    for (const key of Object.keys(mapping)) applyMapping(mapping[key], value[key])
  }
}

// A function, not an arrow: some libraries call it with `new` (react-native-wheel-color-picker),
// which RN allows; a constructor that returns a function gives that function.
function event(mapping, config) {
  return (...args) => {
    mapping?.forEach((m, i) => applyMapping(m, args[i]))
    config?.listener?.(...args)
  }
}

export const Animated = {
  Value: AnimatedValue,
  ValueXY: AnimatedValueXY,
  Interpolation: AnimatedInterpolation,
  Node: AnimatedNode,
  View: createAnimatedComponent(View),
  Text: createAnimatedComponent(Text),
  Image: createAnimatedComponent(Image),
  ScrollView: createAnimatedComponent(ScrollView),
  createAnimatedComponent,
  timing,
  spring,
  decay,
  sequence,
  parallel,
  stagger,
  delay,
  loop,
  event,
  add: (a, b) =>
    new AnimatedInterpolation(
      { __getValue: () => resolve(a) + resolve(b) },
      { inputRange: [0, 1], outputRange: [0, 1] },
    ),
  multiply: (a, b) =>
    new AnimatedInterpolation(
      { __getValue: () => resolve(a) * resolve(b) },
      { inputRange: [0, 1], outputRange: [0, 1] },
    ),
}
