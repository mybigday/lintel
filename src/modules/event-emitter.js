// Event delivery with the React Native shape: native modules emit on one global bus
// (RCTDeviceEventEmitter), and `NativeEventEmitter` subscribes to it on behalf of a module.

// Also react-native/Libraries/vendor/emitter/EventEmitter (src/compat/rn-event-emitter.js).
export class EventBus {
  #listeners = new Map()

  addListener(eventType, listener, context) {
    if (typeof listener !== 'function') throw new TypeError('listener must be a function')
    const entry = { listener, context }
    if (!this.#listeners.has(eventType)) this.#listeners.set(eventType, new Set())
    this.#listeners.get(eventType).add(entry)
    return { remove: () => this.#listeners.get(eventType)?.delete(entry) }
  }

  emit(eventType, ...args) {
    // Copy: a listener may remove itself while the event is delivered.
    for (const { listener, context } of [...(this.#listeners.get(eventType) ?? [])]) {
      listener.apply(context, args)
    }
  }

  removeAllListeners(eventType) {
    if (eventType === undefined) this.#listeners.clear()
    else this.#listeners.delete(eventType)
  }

  listenerCount(eventType) {
    return this.#listeners.get(eventType)?.size ?? 0
  }
}

export const DeviceEventEmitter = new EventBus()

export class NativeEventEmitter {
  #nativeModule

  constructor(nativeModule) {
    this.#nativeModule = nativeModule
  }

  addListener(eventType, listener, context) {
    this.#nativeModule?.addListener?.(eventType)
    const subscription = DeviceEventEmitter.addListener(eventType, listener, context)
    let removed = false
    return {
      remove: () => {
        if (removed) return
        removed = true
        this.#nativeModule?.removeListeners?.(1)
        subscription.remove()
      },
    }
  }

  emit(eventType, ...args) {
    DeviceEventEmitter.emit(eventType, ...args)
  }

  removeAllListeners(eventType) {
    const count = DeviceEventEmitter.listenerCount(eventType)
    if (count > 0) this.#nativeModule?.removeListeners?.(count)
    DeviceEventEmitter.removeAllListeners(eventType)
  }

  listenerCount(eventType) {
    return DeviceEventEmitter.listenerCount(eventType)
  }
}
