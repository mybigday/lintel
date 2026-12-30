// Module RPC (design.md §6.4): a small RPC on structured clone, for 'worker'
// (worker_threads) and 'process' (child_process.fork with advanced serialization) modules.
//
// Messages: call {id, method, args}, result {id, value}, error {id, error},
// callback {id, cbId, args}, cancel {id}, event {name, payload}, and ready {error?} once at start.
// Both ends come from the same build, so there is no protocol version.

import { setPriority } from 'node:os'
import { isAbsolute } from 'node:path'
import { pathToFileURL } from 'node:url'

import { forkEntry, startEntryWorker } from '../pack/entries.js'
import { codedError } from './define.js'

const RUNNER_URL = new URL('./rpc-runner.js', import.meta.url)
const DEFAULT_START_TIMEOUT_MS = 30000

// --- Values on the wire ---

const transferLists = new WeakMap()

/**
 * Mark `value` (an argument or a return value) so that the ArrayBuffers in `list` move to the
 * other thread without a copy. The sender loses them. The 'process' placement always copies.
 */
export function transfer(value, list) {
  transferLists.set(value, list)
  return value
}

const transferListOf = (value) =>
  value !== null && typeof value === 'object' ? (transferLists.get(value) ?? []) : []

const ERROR_TYPES = { Error, TypeError, RangeError, ReferenceError, SyntaxError }

// Structured clone drops custom Error properties such as `code`, so errors go as plain objects.
export function encodeError(error) {
  if (!(error instanceof Error)) return { name: 'Error', message: String(error) }
  const { name, message, stack, code } = error
  return { name, message, stack, code }
}

export function decodeError({ name, message, stack, code }) {
  const error = new (ERROR_TYPES[name] ?? Error)(message)
  if (!(name in ERROR_TYPES)) error.name = name
  if (stack) error.stack = stack
  if (code !== undefined) error.code = code
  return error
}

const abortError = (signal) =>
  signal.reason instanceof Error ? signal.reason : codedError('ABORT_ERR', 'The call was aborted')

async function callMethod(instance, method, args) {
  if (typeof instance[method] !== 'function') {
    throw codedError('E_NO_METHOD', `Worker has no method '${method}'`)
  }
  return instance[method](...args)
}

// --- Worker side ---

/**
 * Serve the methods of `instance` on `port` ({ send(msg, transferList), onMessage(fn) }).
 * A `{ $cb }` argument becomes a function that sends `callback` messages until the call settles.
 * A `{ $signal }` argument becomes an AbortSignal that a `cancel` message aborts.
 */
export function serveWorker(port, instance) {
  const running = new Map()

  port.onMessage(async (message) => {
    if (message.type === 'cancel') {
      running.get(message.id)?.abort(codedError('ABORT_ERR', 'The call was cancelled'))
      return
    }
    if (message.type !== 'call') return

    const { id, method, args } = message
    const controller = new AbortController()
    let settled = false
    running.set(id, controller)
    const localArgs = args.map((arg) => {
      if (arg?.$cb !== undefined) {
        return (...cbArgs) => {
          if (!settled) port.send({ type: 'callback', id, cbId: arg.$cb, args: cbArgs })
        }
      }
      if (arg?.$signal) return controller.signal
      return arg
    })

    try {
      const value = await callMethod(instance, method, localArgs)
      settled = true
      if (!controller.signal.aborted) {
        port.send({ type: 'result', id, value }, transferListOf(value))
      }
    } catch (error) {
      settled = true
      if (!controller.signal.aborted) port.send({ type: 'error', id, error: encodeError(error) })
    } finally {
      running.delete(id)
    }
  })
}

// --- Caller side: transports ---

// Each transport gives { send(msg, transferList), kill(), pid } and reports every message
// with onMessage and exactly one death with onExit(error).
function spawnThread(moduleUrl, { onMessage, onExit }) {
  const worker = startEntryWorker(RUNNER_URL, { workerData: { moduleUrl } })
  let lastError
  worker.on('message', onMessage)
  worker.on('error', (error) => (lastError = error))
  worker.on('exit', (code) => {
    onExit(lastError ?? codedError('E_WORKER_EXITED', `Worker exited with code ${code}`))
  })
  return {
    send: (message, transferList) => worker.postMessage(message, transferList),
    kill: () => worker.terminate(),
  }
}

function spawnProcess(moduleUrl, { onMessage, onExit, nice }) {
  const child = forkEntry(RUNNER_URL, [moduleUrl], { serialization: 'advanced' })
  let exited = false
  const exit = (error) => {
    if (exited) return
    exited = true
    onExit(error)
  }
  child.on('message', onMessage)
  child.on('error', exit)
  child.on('exit', (code, signal) => {
    exit(codedError('E_WORKER_EXITED', `Worker process exited with ${signal ?? `code ${code}`}`))
  })
  if (nice !== undefined && child.pid) {
    try {
      setPriority(child.pid, nice)
    } catch (error) {
      // A negative nice value needs privileges. Run at the default priority instead.
      console.warn(`[lintel] Cannot set nice ${nice} on worker process:`, error.message)
    }
  }
  return {
    pid: child.pid,
    send: (message, _transferList, onSendError) =>
      child.send(message, (error) => error && onSendError?.(error)),
    kill: () => child.kill(),
  }
}

// Do not leave orphan workers when the host exits.
const liveConnections = new Set()
process.once('exit', () => liveConnections.forEach((connection) => connection.kill()))

// --- Caller side: lifecycle ---

class WorkerHost {
  #moduleUrl
  #options
  #connection = null
  #ready = null
  #nextId = 0
  #pending = new Map()

  constructor(moduleUrl, options) {
    this.#moduleUrl = moduleUrl
    this.#options = options
  }

  get pid() {
    return this.#connection?.pid
  }

  // Lazy start: the first call starts the worker. After a crash, the next call starts a new one.
  start() {
    if (this.#ready) return this.#ready
    const { placement, nice, startTimeoutMs = DEFAULT_START_TIMEOUT_MS } = this.#options
    const spawn = placement === 'process' ? spawnProcess : spawnThread
    let connection
    this.#ready = new Promise((resolve, reject) => {
      let timer
      connection = spawn(this.#moduleUrl, {
        nice,
        onMessage: (message) => {
          if (message.type !== 'ready') return this.#onMessage(message)
          clearTimeout(timer)
          if (!message.error) return resolve()
          reject(decodeError(message.error))
          connection.kill()
        },
        onExit: (error) => {
          clearTimeout(timer)
          reject(error)
          this.#onExit(connection, error)
        },
      })
      timer = setTimeout(() => {
        reject(codedError('E_WORKER_TIMEOUT', `Worker did not start in ${startTimeoutMs} ms`))
        connection.kill()
      }, startTimeoutMs)
    })
    if (!connection) {
      // spawn() threw: keep the rejection for this call, and let the next call try again.
      const failed = this.#ready
      this.#ready = null
      return failed
    }
    this.#connection = connection
    liveConnections.add(connection)
    this.#ready.catch(() => {}) // A failed start rejects the calls that wait on it.
    return this.#ready
  }

  async call(method, args) {
    await this.start()
    const connection = this.#connection
    const id = this.#nextId++
    const callbacks = new Map()
    const transferList = []
    let signal
    const wireArgs = args.map((arg, index) => {
      if (typeof arg === 'function') {
        callbacks.set(index, arg)
        return { $cb: index }
      }
      if (arg instanceof AbortSignal) {
        signal = arg
        return { $signal: true }
      }
      transferList.push(...transferListOf(arg))
      return arg
    })

    return new Promise((resolve, reject) => {
      if (signal?.aborted) return reject(abortError(signal))
      const call = { connection, resolve, reject, callbacks, cleanup: () => {} }
      this.#pending.set(id, call)
      if (signal) {
        const onAbort = () => {
          this.#take(id)?.reject(abortError(signal))
          connection.send({ type: 'cancel', id })
        }
        signal.addEventListener('abort', onAbort, { once: true })
        call.cleanup = () => signal.removeEventListener('abort', onAbort)
      }
      try {
        connection.send({ type: 'call', id, method, args: wireArgs }, transferList, (error) =>
          this.#take(id)?.reject(error),
        )
      } catch (error) {
        // For example a DataCloneError: a function nested inside an argument.
        this.#take(id)?.reject(error)
      }
    })
  }

  close() {
    this.#connection?.kill()
  }

  #take(id) {
    const call = this.#pending.get(id)
    if (!call) return undefined
    this.#pending.delete(id)
    call.cleanup()
    return call
  }

  #onMessage(message) {
    switch (message.type) {
      case 'result':
        this.#take(message.id)?.resolve(message.value)
        break
      case 'error': {
        const error = decodeError(message.error)
        if (message.id === undefined) this.#reportError(error)
        else this.#take(message.id)?.reject(error)
        break
      }
      case 'callback': {
        const callback = this.#pending.get(message.id)?.callbacks.get(message.cbId)
        try {
          callback?.(...message.args)
        } catch (error) {
          this.#reportError(error)
        }
        break
      }
      case 'event':
        this.#options.onEvent?.(message.name, message.payload)
        break
    }
  }

  // The worker died: reject what waits on it. The next call starts a new worker.
  #onExit(connection, error) {
    liveConnections.delete(connection)
    if (this.#connection !== connection) return
    this.#connection = null
    this.#ready = null
    for (const [id, call] of this.#pending) {
      if (call.connection === connection) this.#take(id).reject(error)
    }
    this.#options.onExit?.(error)
  }

  #reportError(error) {
    if (this.#options.onError) this.#options.onError(error)
    else console.error('[lintel] Unhandled worker error:', error)
  }
}

// --- Caller side: proxy ---

const hosts = new WeakMap()

const toModuleUrl = (target) => {
  if (target instanceof URL) return target.href
  if (isAbsolute(target)) return pathToFileURL(target).href
  return target
}

const isMethodName = (property) => typeof property === 'string' && property !== 'then'

function createLocalWorker(WorkerClass, { onEvent }) {
  const instance = new WorkerClass({ emit: (name, payload) => onEvent?.(name, payload) })
  return new Proxy(
    {},
    {
      get: (_, property) =>
        isMethodName(property) ? (...args) => callMethod(instance, property, args) : undefined,
    },
  )
}

/**
 * Create a proxy to a worker. Every property is a method that returns a Promise.
 *
 * `target` is the URL or absolute path of a module whose default export is the worker class
 * (its constructor gets `{ emit(name, payload) }`). For placement 'main', `target` may be the
 * class itself, which then runs in this thread (useful for tests).
 *
 * Options: placement ('worker' | 'process' | 'main'), nice (process only), startTimeoutMs,
 * onEvent(name, payload), onError(error) for errors outside a call, onExit(error).
 *
 * Function arguments become callbacks. An AbortSignal argument cancels the call.
 */
export function createWorker(target, options = {}) {
  const { placement = 'worker' } = options
  if (placement === 'main') {
    if (typeof target !== 'function') throw new TypeError("Placement 'main' needs a worker class")
    return createLocalWorker(target, options)
  }
  if (placement !== 'worker' && placement !== 'process') {
    throw new TypeError(`createWorker: unknown placement '${placement}'`)
  }
  if (typeof target === 'function') {
    throw new TypeError(`Placement '${placement}' needs the worker module URL, not the class`)
  }
  const host = new WorkerHost(toModuleUrl(target), { ...options, placement })
  const proxy = new Proxy(
    {},
    {
      get: (_, property) =>
        isMethodName(property) ? (...args) => host.call(property, args) : undefined,
    },
  )
  hosts.set(proxy, host)
  return proxy
}

// Lifecycle controls stay off the proxy, so that they cannot hide a worker method.
export const startWorker = (proxy) => hosts.get(proxy)?.start()
export const closeWorker = (proxy) => hosts.get(proxy)?.close()
export const workerPid = (proxy) => hosts.get(proxy)?.pid
