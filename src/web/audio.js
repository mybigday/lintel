// `Audio`: the part of the web's HTMLAudioElement that plays a sound, on one GStreamer playbin per
// element (native/src/sound.rs). Sources: file paths, file:, http(s), data: and app URLs.
// Properties: src, currentSrc, paused, ended, duration, currentTime, volume, muted, loop,
// playbackRate, readyState, error. Methods: play() (a Promise), pause(), load(). Events:
// loadstart, durationchange, loadedmetadata, loadeddata, canplay, canplaythrough, play, playing,
// pause, ended, seeking, seeked, volumechange, ratechange, emptied, error.
// An element without a source (`src = ''`) frees its player, as does garbage collection.
import { resolve } from 'node:path'
import { pathToFileURL } from 'node:url'

import native from '../native.js'
import { appFilePath } from '../pack/app-uri.js'

const HAVE_NOTHING = 0
const HAVE_ENOUGH_DATA = 4

// MediaError codes.
const MEDIA_ERR_DECODE = 3
const MEDIA_ERR_SRC_NOT_SUPPORTED = 4

const elements = new Map()
let nextId = 1
let handlerSet = false

// Events come through a weak native callback: while an element plays, a timer keeps the event
// loop alive so that the end can come.
const playing = new Set()
let keepAlive = null
const setPlaying = (audio, on) => {
  if (on) playing.add(audio)
  else playing.delete(audio)
  if (playing.size && !keepAlive) keepAlive = setInterval(() => {}, 1 << 30)
  if (!playing.size && keepAlive) {
    clearInterval(keepAlive)
    keepAlive = null
  }
}

// napi passes the (id, kind, detail) tuple as one array argument.
const onEvent = (...args) => {
  const [id, kind, detail] = args.length === 1 ? args[0] : args
  const audio = elements.get(id)?.deref()
  if (!audio) return
  if (kind === 'end' && detail === '1') audio._ended()
  else if (kind === 'error') audio._failed(MEDIA_ERR_DECODE, String(detail))
}

// A player whose element was collected without `src = ''`.
const players = new FinalizationRegistry((id) => {
  elements.delete(id)
  native.soundRelease(id)
})

const toUri = (src) => {
  if (/^[a-z][\d+.a-z-]*:/i.test(src) && !/^file:/i.test(src)) {
    const path = appFilePath(src)
    return path ? pathToFileURL(path).href : src
  }
  return /^file:/i.test(src) ? src : pathToFileURL(resolve(src)).href
}

class MediaError {
  static MEDIA_ERR_ABORTED = 1
  static MEDIA_ERR_NETWORK = 2
  static MEDIA_ERR_DECODE = 3
  static MEDIA_ERR_SRC_NOT_SUPPORTED = 4

  constructor(code, message) {
    this.code = code
    this.message = message
  }
}

export class Audio extends EventTarget {
  #src = ''
  #id = 0
  #load = null
  #paused = true
  #ended = false
  #duration = NaN
  #volume = 1
  #muted = false
  #loop = false
  #rate = 1
  #token = {}

  readyState = HAVE_NOTHING
  error = null
  preload = 'auto'
  autoplay = false

  constructor(src) {
    super()
    if (!handlerSet) {
      handlerSet = true
      native.soundSetHandler(onEvent)
    }
    if (src !== undefined) this.src = src
  }

  get src() {
    return this.#src
  }

  set src(value) {
    this.#src = value == null ? '' : String(value)
    this.load()
  }

  get currentSrc() {
    return this.#id ? this.#src : ''
  }

  get paused() {
    return this.#paused
  }

  get ended() {
    return this.#ended
  }

  get duration() {
    return this.#duration
  }

  get currentTime() {
    if (!this.#loaded()) return 0
    return native.soundPosition(this.#id)[0]
  }

  set currentTime(seconds) {
    if (!this.#loaded()) return
    this.#emit('seeking')
    this.#ended = false
    native.soundSeek(this.#id, Number(seconds) || 0)
    this.#emit('timeupdate')
    this.#emit('seeked')
  }

  get volume() {
    return this.#volume
  }

  set volume(value) {
    const v = Number(value)
    if (!(v >= 0 && v <= 1)) throw new DOMException('volume is outside 0 to 1', 'IndexSizeError')
    if (v === this.#volume) return
    this.#volume = v
    this.#applyVolume()
    this.#emit('volumechange')
  }

  get muted() {
    return this.#muted
  }

  set muted(value) {
    if (!!value === this.#muted) return
    this.#muted = !!value
    this.#applyVolume()
    this.#emit('volumechange')
  }

  get loop() {
    return this.#loop
  }

  set loop(value) {
    this.#loop = !!value
    if (this.#loaded()) native.soundSetLoops(this.#id, this.#loop ? -1 : 0)
  }

  get playbackRate() {
    return this.#rate
  }

  set playbackRate(value) {
    const rate = Number(value)
    if (!(rate > 0)) throw new DOMException('playbackRate must be above 0', 'NotSupportedError')
    if (rate === this.#rate) return
    this.#rate = rate
    if (this.#loaded()) native.soundSetRate(this.#id, rate)
    this.#emit('ratechange')
  }

  // As the web: preload 'none' waits for play().
  load() {
    this.#release()
    this.error = null
    this.#token = {}
    if (!this.#src) return
    this.#emit('loadstart')
    if (this.preload !== 'none' || this.autoplay) this.#start()
    if (this.autoplay) this.play().catch(() => {})
  }

  play() {
    if (!this.#src) {
      return Promise.reject(new DOMException('no source', 'NotSupportedError'))
    }
    const wasPaused = this.#paused
    this.#paused = false
    if (wasPaused) this.#emit('play')
    const token = this.#token
    return this.#start().then(() => {
      // Paused, or another source, while it loaded.
      if (this.#paused || token !== this.#token) return
      if (this.#ended) {
        this.#ended = false
      }
      setPlaying(this, true)
      native.soundPlay(this.#id)
      this.#emit('playing')
    })
  }

  pause() {
    if (this.#paused) return
    this.#paused = true
    setPlaying(this, false)
    if (this.#loaded()) native.soundPause(this.#id)
    this.#emit('timeupdate')
    this.#emit('pause')
  }

  canPlayType(type) {
    return String(type).startsWith('audio/') ? 'maybe' : ''
  }

  // The native player, loaded once per source.
  #start() {
    if (this.#load) return this.#load
    const id = nextId++
    const token = this.#token
    elements.set(id, new WeakRef(this))
    players.register(this, id, this)
    this.#id = id
    this.#load = native.soundLoad(id, toUri(this.#src)).then(
      (duration) => {
        if (token !== this.#token) return
        this.#duration = duration < 0 ? Infinity : duration
        this.#applyVolume()
        if (this.#loop) native.soundSetLoops(id, -1)
        if (this.#rate !== 1) native.soundSetRate(id, this.#rate)
        this.readyState = HAVE_ENOUGH_DATA
        for (const type of [
          'durationchange',
          'loadedmetadata',
          'loadeddata',
          'canplay',
          'canplaythrough',
        ])
          this.#emit(type)
      },
      (e) => {
        if (token !== this.#token) return
        this._failed(MEDIA_ERR_SRC_NOT_SUPPORTED, e?.message ?? String(e))
        throw new DOMException(`cannot play ${this.#src}: ${e?.message ?? e}`, 'NotSupportedError')
      },
    )
    return this.#load
  }

  #loaded() {
    return this.#id !== 0 && this.readyState === HAVE_ENOUGH_DATA
  }

  #applyVolume() {
    if (this.#loaded()) native.soundSetVolume(this.#id, this.#muted ? 0 : this.#volume)
  }

  #release() {
    const had = this.#id !== 0
    if (had) {
      players.unregister(this)
      elements.delete(this.#id)
      native.soundRelease(this.#id)
    }
    setPlaying(this, false)
    this.#id = 0
    this.#load = null
    this.#paused = true
    this.#ended = false
    this.#duration = NaN
    this.readyState = HAVE_NOTHING
    if (had) this.#emit('emptied')
  }

  #emit(type) {
    const event = new Event(type)
    this[`on${type}`]?.call(this, event)
    this.dispatchEvent(event)
  }

  /** @internal The native player reached the end (loops done). */
  _ended() {
    this.#paused = true
    this.#ended = true
    setPlaying(this, false)
    this.#emit('timeupdate')
    this.#emit('pause')
    this.#emit('ended')
  }

  /** @internal */
  _failed(code, message) {
    this.error = new MediaError(code, message)
    this.#paused = true
    setPlaying(this, false)
    this.#emit('error')
  }
}

export { MediaError }
