import native from '../native.js'

/*
 * requestAnimationFrame driven by the render thread (§1.1, §3.1 onFrame): callbacks run once
 * per vblank with the predicted present time, on the performance.now() time base.
 */
let queue = new Map()
let nextId = 1
let registered = false
let offset = 0

const run = (presentMs) => {
  const callbacks = queue
  queue = new Map()
  const t = presentMs + offset
  for (const cb of callbacks.values()) {
    try {
      cb(t)
    } catch (e) {
      console.error(e)
    }
  }
}

export const requestAnimationFrame = (cb) => {
  if (!registered) {
    native.onFrame(run)
    offset = performance.now() - native.nowMs()
    registered = true
  }
  const id = nextId++
  queue.set(id, cb)
  native.requestFrame()
  return id
}

export const cancelAnimationFrame = (id) => {
  queue.delete(id)
}

// Before a root exists there is no frame clock: fall back to a timer.
export const installFrameGlobals = () => {
  globalThis.requestAnimationFrame = (cb) => {
    try {
      return requestAnimationFrame(cb)
    } catch {
      return setTimeout(() => cb(performance.now()), 16)
    }
  }
  globalThis.cancelAnimationFrame = cancelAnimationFrame
}
