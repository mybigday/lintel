// One registry behind TurboModuleRegistry and NativeModules (design.md §6.2).

import { DeviceEventEmitter } from './event-emitter.js'
import { closeWorker, createWorker } from './rpc.js'

function buildModule(definition) {
  const { name, placement, events } = definition

  const emit = (eventName, payload) => {
    if (!events.includes(eventName)) {
      throw new TypeError(`${name}: event '${eventName}' is not declared in 'events'`)
    }
    DeviceEventEmitter.emit(eventName, payload)
  }
  // Creating the proxy does not start anything: the first call starts the worker.
  const worker = definition.worker
    ? createWorker(definition.worker, { placement, nice: definition.nice, onEvent: emit })
    : undefined

  const constants =
    typeof definition.constants === 'function' ? definition.constants() : definition.constants
  const methods =
    typeof definition.methods === 'function'
      ? definition.methods({ emit, worker })
      : definition.methods

  // NativeEventEmitter calls these. Delivery does not depend on them; they only count.
  let listenerCount = 0
  const listenerMethods = {
    addListener: () => void listenerCount++,
    removeListeners: (count) => void (listenerCount = Math.max(0, listenerCount - count)),
  }

  // Legacy NativeModules also show the constants as properties of the module. Not frozen: as on
  // React Native, libraries add properties to their module (netinfo adds `eventEmitter`).
  const module = {
    ...constants,
    ...listenerMethods,
    ...methods,
    getConstants: () => constants,
  }
  return { module, worker }
}

export function createRegistry() {
  const definitions = new Map()
  const built = new Map()

  const get = (name) => {
    if (!built.has(name)) {
      const definition = definitions.get(name)
      if (!definition) return null
      built.set(name, buildModule(definition))
    }
    return built.get(name).module
  }

  return {
    register(definition) {
      if (definitions.has(definition.name)) {
        throw new Error(`Native module '${definition.name}' is already registered`)
      }
      definitions.set(definition.name, definition)
    },
    get,
    getDefinition: (name) => definitions.get(name),
    names: () => [...definitions.keys()],
    // Stop every worker and process. A later call starts them again.
    shutdown() {
      for (const { worker } of built.values()) if (worker) closeWorker(worker)
    },
  }
}

export function createTurboModuleRegistry(registry) {
  return {
    get: (name) => registry.get(name),
    getEnforcing(name) {
      const module = registry.get(name)
      if (!module) {
        throw new Error(
          `TurboModuleRegistry.getEnforcing(...): '${name}' could not be found. ` +
            'Verify that a module by this name is registered in the native binary.',
        )
      }
      return module
    },
  }
}

export function createNativeModules(registry) {
  const lookup = (name) =>
    typeof name === 'string' ? (registry.get(name) ?? undefined) : undefined
  return new Proxy(
    {},
    {
      get: (_, name) => lookup(name),
      has: (_, name) => lookup(name) !== undefined,
      ownKeys: () => registry.names(),
      getOwnPropertyDescriptor: (_, name) => {
        const value = lookup(name)
        return value && { value, enumerable: true, configurable: true }
      },
    },
  )
}

export const registry = createRegistry()
export const TurboModuleRegistry = createTurboModuleRegistry(registry)
export const NativeModules = createNativeModules(registry)
