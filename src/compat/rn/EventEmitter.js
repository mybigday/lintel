// react-native/Libraries/vendor/emitter/EventEmitter: addListener returns { remove }.
export default class EventEmitter {
  #listeners = new Map()

  addListener(type, listener, context) {
    const set = this.#listeners.get(type) ?? new Set()
    this.#listeners.set(type, set)
    const entry = { listener, context }
    set.add(entry)
    return { remove: () => set.delete(entry) }
  }

  emit(type, ...args) {
    for (const { listener, context } of [...(this.#listeners.get(type) ?? [])]) {
      listener.apply(context, args)
    }
  }

  removeAllListeners(type) {
    if (type === undefined) this.#listeners.clear()
    else this.#listeners.delete(type)
  }

  listenerCount(type) {
    return this.#listeners.get(type)?.size ?? 0
  }
}
