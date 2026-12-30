import native from '../native.js'
import { parseTransform } from '../renderer/encoder.js'

/*
 * Render-thread animations (§5). A spec:
 *   { channel: 'transform' | 'opacity',
 *     keyframes: [{ offset, transform?: RN transform array, opacity? }],
 *     easing: { type: 'linear' } | { type: 'cubicBezier', p: [x1, y1, x2, y2] },
 *     duration, delay, iterations, fill? }  // ms; iterations may be Infinity
 * Values always hold after the end (fill forwards). fill 'backwards'/'both' also shows the
 * first keyframe during the delay.
 */
let nextId = 1
const finishCallbacks = new Map()

const encode = (specs) => {
  const out = [specs.length]
  for (const s of specs) {
    const bezier = s.easing?.type === 'cubicBezier'
    const p = bezier ? s.easing.p : [0, 0, 1, 1]
    const kfs = s.keyframes
    out.push(
      s.channel === 'opacity' ? 1 : 0,
      bezier ? 1 : 0,
      ...p,
      s.duration,
      s.delay || 0,
      Number.isFinite(s.iterations ?? 1) ? (s.iterations ?? 1) : -1,
      kfs.length,
      s.fill === 'backwards' || s.fill === 'both' ? 1 : 0,
    )
    kfs.forEach((kf, i) => {
      const offset = kf.offset ?? (kfs.length > 1 ? i / (kfs.length - 1) : 1)
      if (s.channel === 'opacity') {
        out.push(offset, kf.opacity ?? 1)
      } else {
        const pairs = parseTransform(kf.transform)
        out.push(offset, pairs.length / 2, ...pairs)
      }
    })
  }
  return Float64Array.from(out)
}

export const animation = {
  start(tag, specs, { onFinish } = {}) {
    const id = nextId++
    if (onFinish) finishCallbacks.set(id, onFinish)
    native.animationStart(id, tag, encode(specs))
    return id
  },
  // WAAPI cancel: drop the fill values, back to the static props.
  stop(id) {
    finishCallbacks.delete(id)
    native.animationStop(id)
  },
  // Write the last keyframe into the static props.
  applyEnd(id) {
    native.animationApplyEnd(id)
  },
}

export const animationFinished = (id, finished) => {
  const cb = finishCallbacks.get(id)
  finishCallbacks.delete(id)
  cb?.({ finished })
}

// --- WAAPI subset (Element.animate) for code shared with web, such as standbyBase ---

const CSS_EASINGS = {
  linear: null,
  ease: [0.25, 0.1, 0.25, 1],
  'ease-in': [0.42, 0, 1, 1],
  'ease-out': [0, 0, 0.58, 1],
  'ease-in-out': [0.42, 0, 0.58, 1],
}

const parseEasing = (easing) => {
  if (!easing || typeof easing === 'object') return easing || { type: 'linear' }
  const m = easing.match(/cubic-bezier\(([^)]+)\)/)
  const p = m ? m[1].split(',').map(parseFloat) : CSS_EASINGS[easing]
  return p ? { type: 'cubicBezier', p } : { type: 'linear' }
}

// 'translateX(10px) rotate(30deg) scale(2)' → [{ translateX: 10 }, { rotate: 30 }, { scale: 2 }]
export const parseCssTransform = (css) => {
  if (Array.isArray(css)) return css
  const out = []
  if (!css || css === 'none') return out
  for (const [, key, raw] of css.matchAll(/(\w+)\(([^)]+)\)/g)) {
    const n = parseFloat(raw)
    out.push({ [key]: raw.trim().endsWith('rad') ? (n * 180) / Math.PI : n })
  }
  return out
}

export const animateHost = (tag, keyframes, options = {}) => {
  const base = {
    easing: parseEasing(options.easing),
    duration: options.duration ?? 0,
    delay: options.delay ?? 0,
    iterations: options.iterations ?? 1,
    fill: options.fill,
  }
  const specs = []
  if (keyframes.some((k) => k.transform !== undefined)) {
    specs.push({
      ...base,
      channel: 'transform',
      keyframes: keyframes.map((k, i) => ({
        offset: k.offset ?? (keyframes.length > 1 ? i / (keyframes.length - 1) : 1),
        transform: parseCssTransform(k.transform),
      })),
    })
  }
  if (keyframes.some((k) => k.opacity !== undefined)) {
    specs.push({
      ...base,
      channel: 'opacity',
      keyframes: keyframes.map((k, i) => ({
        offset: k.offset ?? (keyframes.length > 1 ? i / (keyframes.length - 1) : 1),
        opacity: Number(k.opacity ?? 1),
      })),
    })
  }
  let settle
  const finished = new Promise((resolve, reject) => {
    settle = { resolve, reject }
  })
  const handle = {
    finished,
    effect: { getComputedTiming: () => ({ iterations: base.iterations }) },
  }
  const id = animation.start(tag, specs, {
    onFinish: () => settle.resolve(handle),
  })
  handle.cancel = () => {
    animation.stop(id)
    const error = new Error('The animation was cancelled')
    error.name = 'AbortError'
    settle.reject(error)
  }
  return handle
}
