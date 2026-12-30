export const PLACEMENTS = ['main', 'worker', 'process', 'rust']

// RN modules reject with an Error that has a `code` (for example 'E_UNKNOWN').
export const codedError = (code, message, props) =>
  Object.assign(new Error(message), props, { code })

/**
 * Declare a native module. The registry builds the module object from this definition.
 *
 * - `name`: the name the library looks up (TurboModuleRegistry / NativeModules).
 * - `placement`: where the work runs. For 'worker' and 'process', give `worker`: the URL or path
 *   of a module whose default export is the worker class. The registry starts it on the first
 *   call (`ctx.worker`), restarts it after a crash and sets `nice` for 'process'.
 * - `constants`: an object or a function. Exposed through `getConstants()`.
 * - `events`: event names that `ctx.emit` may send. Listeners use `NativeEventEmitter`.
 * - `methods`: an object, or `(ctx) => object` when the methods need `ctx.emit` or `ctx.worker`.
 */
export function defineNativeModule({
  name,
  placement = 'main',
  constants = {},
  events = [],
  methods = {},
  worker,
  nice,
}) {
  if (typeof name !== 'string' || !name) throw new TypeError('Native module needs a name')
  if (!PLACEMENTS.includes(placement)) {
    throw new TypeError(`${name}: unknown placement '${placement}'`)
  }
  const offThread = placement === 'worker' || placement === 'process'
  if (offThread && !worker) throw new TypeError(`${name}: placement '${placement}' needs a worker`)
  if (!offThread && worker) throw new TypeError(`${name}: only 'worker'/'process' take a worker`)
  return Object.freeze({ name, placement, constants, events: [...events], methods, worker, nice })
}
