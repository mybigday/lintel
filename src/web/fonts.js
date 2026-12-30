// FontFace and the `fonts` FontFaceSet, as a web worker has them (`self.fonts`): app fonts such
// as icon fonts and downloaded fonts. A face's own file gives its weight and style; the
// descriptors are kept but not used to match. Text that already uses the family lays out again.
import { readFile } from 'node:fs/promises'
import { fileURLToPath } from 'node:url'

import native from '../native.js'
import { appFilePath } from '../pack/app-uri.js'

// The first url(...) of a CSS `src` value, or the value itself (a path or URL).
const urlOf = (source) => {
  const m = /url\(\s*(['"]?)(.*?)\1\s*\)/.exec(source)
  return m ? m[2] : source.trim()
}

const bytesOf = async (source) => {
  if (typeof source !== 'string') {
    if (ArrayBuffer.isView(source))
      return Buffer.from(source.buffer, source.byteOffset, source.byteLength)
    if (source instanceof ArrayBuffer) return Buffer.from(source)
    throw new TypeError('FontFace: the source is a CSS src string, an ArrayBuffer or a view')
  }
  const url = urlOf(source)
  if (/^(data|https?):/i.test(url)) {
    const res = await fetch(url)
    if (!res.ok) throw new Error(`HTTP ${res.status}`)
    return Buffer.from(await res.arrayBuffer())
  }
  // A path, file:// URL or app asset URL.
  const path = appFilePath(url) ?? (/^file:/i.test(url) ? fileURLToPath(url) : url)
  return readFile(path)
}

const DESCRIPTORS = {
  style: 'normal',
  weight: 'normal',
  stretch: 'normal',
  unicodeRange: 'U+0-10FFFF',
  featureSettings: 'normal',
  display: 'auto',
}

export class FontFace {
  #source
  #data = null
  #loaded = null
  #resolve
  #reject

  constructor(family, source, descriptors = {}) {
    this.family = String(family)
    this.#source = source
    for (const [name, value] of Object.entries(DESCRIPTORS)) this[name] = descriptors[name] ?? value
    this.status = 'unloaded'
    this.loaded = new Promise((resolve, reject) => {
      this.#resolve = resolve
      this.#reject = reject
    })
    // As a browser: binary data loads at once.
    if (typeof source !== 'string') this.load().catch(() => {})
  }

  load() {
    this.#loaded ??= (async () => {
      this.status = 'loading'
      try {
        this.#data = await bytesOf(this.#source)
        this.status = 'loaded'
        this.#resolve(this)
      } catch (e) {
        this.status = 'error'
        const error = new DOMException(`FontFace ${this.family}: ${e.message}`, 'NetworkError')
        this.#reject(error)
      }
      return this.loaded
    })()
    return this.#loaded
  }

  /** The font file's bytes, once loaded (for FontFaceSet). */
  static dataOf(face) {
    return face.#data
  }
}

/** The FontFaceSet of the app: `fonts.add(face)` makes a face usable by text. */
export class FontFaceSet extends EventTarget {
  #faces = new Set()
  #pending = new Set()
  status = 'loaded'
  ready = Promise.resolve(this)

  get size() {
    return this.#faces.size
  }

  has(face) {
    return this.#faces.has(face)
  }

  forEach(callback, thisArg) {
    for (const face of this.#faces) callback.call(thisArg, face, face, this)
  }

  values() {
    return this.#faces.values()
  }

  keys() {
    return this.#faces.values()
  }

  entries() {
    return [...this.#faces].map((face) => [face, face]).values()
  }

  [Symbol.iterator]() {
    return this.#faces.values()
  }

  add(face) {
    if (!(face instanceof FontFace)) throw new TypeError('fonts.add: not a FontFace')
    if (this.#faces.has(face)) return this
    this.#faces.add(face)
    this.#track(
      face.load().then(() => {
        // Deleted while it loaded.
        if (this.#faces.has(face)) native.registerFontData(face.family, FontFace.dataOf(face))
      }),
    )
    return this
  }

  delete(face) {
    if (!this.#faces.delete(face)) return false
    // A family cannot drop one face: register the ones left again (none left: empty data
    // removes the family).
    const left = [...this.#faces].filter((f) => f.family === face.family && f.status === 'loaded')
    if (!left.length) native.registerFontData(face.family, Buffer.alloc(0), true)
    left.forEach((f, i) => native.registerFontData(f.family, FontFace.dataOf(f), i === 0))
    return true
  }

  clear() {
    // A Set may lose the current item while it is iterated.
    for (const face of this.#faces) this.delete(face)
  }

  /** The faces of the families in a CSS font value (`16px "My Font", sans-serif`), loaded. */
  async load(font) {
    const faces = this.#matching(font)
    await Promise.all(faces.map((f) => f.load()))
    return faces
  }

  check(font) {
    return this.#matching(font).every((f) => f.status === 'loaded')
  }

  // The faces whose family the CSS font value names (in the family list after the size).
  #matching(font) {
    const value = String(font).toLowerCase()
    return [...this.#faces].filter((f) => value.includes(f.family.toLowerCase()))
  }

  #track(promise) {
    this.#pending.add(promise)
    this.status = 'loading'
    this.dispatchEvent(new Event('loading'))
    this.ready = (async () => {
      while (this.#pending.size) await Promise.allSettled(this.#pending)
      return this
    })()
    promise
      .catch(() => this.dispatchEvent(new Event('loadingerror')))
      .finally(() => {
        this.#pending.delete(promise)
        if (this.#pending.size) return
        this.status = 'loaded'
        this.dispatchEvent(new Event('loadingdone'))
      })
  }
}

export const fonts = new FontFaceSet()
