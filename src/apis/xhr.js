// XMLHttpRequest, as React Native and browsers have (Node has none): many app and library paths
// use it (asset preload sizes, binary downloads, streaming in React Native style). Built on the
// host's fetch, so file: URLs work as in React Native. Text responses grow while they arrive, with
// a progress event per chunk, as streaming readers of `responseText` expect.

const UNSENT = 0
const OPENED = 1
const HEADERS_RECEIVED = 2
const LOADING = 3
const DONE = 4

const EVENTS = [
  'readystatechange',
  'loadstart',
  'progress',
  'load',
  'error',
  'abort',
  'timeout',
  'loadend',
]

class XMLHttpRequestEventTarget extends EventTarget {
  constructor() {
    super()
    for (const type of EVENTS) this[`on${type}`] = null
  }

  // `onX` handlers run with the listeners, as in a browser
  dispatchEvent(event) {
    this[`on${event.type}`]?.call(this, event)
    return super.dispatchEvent(event)
  }
}

const progressEvent = (type, loaded = 0, total = 0) => {
  const Progress = globalThis.ProgressEvent ?? Event
  return new Progress(type, { lengthComputable: total > 0, loaded, total })
}

export class XMLHttpRequest extends XMLHttpRequestEventTarget {
  static UNSENT = UNSENT
  static OPENED = OPENED
  static HEADERS_RECEIVED = HEADERS_RECEIVED
  static LOADING = LOADING
  static DONE = DONE

  UNSENT = UNSENT
  OPENED = OPENED
  HEADERS_RECEIVED = HEADERS_RECEIVED
  LOADING = LOADING
  DONE = DONE

  constructor() {
    super()
    this.readyState = UNSENT
    this.status = 0
    this.statusText = ''
    this.responseURL = ''
    this.responseType = ''
    this.timeout = 0
    this.withCredentials = false
    // Upload progress is not reported (fetch has none); listeners may still be added
    this.upload = new XMLHttpRequestEventTarget()
    this.reset()
  }

  reset() {
    this.requestHeaders = new Headers()
    this.responseHeaders = null
    this.chunks = []
    this.text = ''
    this.result = null
    this.controller = null
    this.timer = null
    this.status = 0
    this.statusText = ''
  }

  setState(state) {
    this.readyState = state
    this.dispatchEvent(new Event('readystatechange'))
  }

  open(method, url, async = true) {
    if (async === false) throw new Error('XMLHttpRequest: synchronous requests are not supported')
    this.abortRequest()
    this.reset()
    this.method = String(method).toUpperCase()
    this.url = String(url)
    this.setState(OPENED)
  }

  setRequestHeader(name, value) {
    if (this.readyState !== OPENED) throw new Error('XMLHttpRequest: setRequestHeader before open')
    this.requestHeaders.append(name, String(value))
  }

  overrideMimeType() {}

  getResponseHeader(name) {
    return this.responseHeaders?.get(name) ?? null
  }

  getAllResponseHeaders() {
    if (!this.responseHeaders) return ''
    let all = ''
    for (const [name, value] of this.responseHeaders) all += `${name}: ${value}\r\n`
    return all
  }

  get responseText() {
    if (this.responseType !== '' && this.responseType !== 'text') {
      throw new Error(`XMLHttpRequest: responseText with responseType "${this.responseType}"`)
    }
    return this.text
  }

  get response() {
    if (this.responseType === '' || this.responseType === 'text') return this.text
    return this.readyState === DONE ? this.result : null
  }

  send(body = null) {
    if (this.readyState !== OPENED) throw new Error('XMLHttpRequest: send before open')
    const controller = new AbortController()
    this.controller = controller
    if (this.timeout > 0) this.timer = setTimeout(() => this.finishWithTimeout(), this.timeout)
    const withBody = this.method !== 'GET' && this.method !== 'HEAD'
    this.dispatchEvent(progressEvent('loadstart'))
    this.run(controller, withBody ? body : null).catch((e) => {
      if (controller.signal.aborted || this.controller !== controller) return
      this.fail('error')
    })
  }

  async run(controller, body) {
    const response = await globalThis.fetch(this.url, {
      method: this.method,
      headers: this.requestHeaders,
      body,
      signal: controller.signal,
      credentials: this.withCredentials ? 'include' : 'same-origin',
    })
    if (this.controller !== controller) return
    this.status = response.status
    this.statusText = response.statusText
    this.responseURL = response.url || this.url
    this.responseHeaders = response.headers
    this.setState(HEADERS_RECEIVED)
    const total = Number(response.headers.get('content-length')) || 0
    let loaded = 0
    const decoder = new TextDecoder()
    const asText = this.responseType === '' || this.responseType === 'text'
    if (response.body && this.method !== 'HEAD') {
      for await (const chunk of response.body) {
        if (this.controller !== controller) return
        loaded += chunk.byteLength
        if (asText) this.text += decoder.decode(chunk, { stream: true })
        else this.chunks.push(chunk)
        if (this.readyState !== LOADING) this.setState(LOADING)
        this.dispatchEvent(progressEvent('progress', loaded, total))
      }
    }
    if (this.controller !== controller) return
    if (asText) this.text += decoder.decode()
    else this.result = this.decodeResult(response.headers.get('content-type'))
    this.finish()
    this.setState(DONE)
    this.dispatchEvent(progressEvent('load', loaded, total))
    this.dispatchEvent(progressEvent('loadend', loaded, total))
  }

  decodeResult(contentType) {
    const bytes = Buffer.concat(this.chunks)
    this.chunks = []
    switch (this.responseType) {
      case 'arraybuffer':
        return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength)
      case 'blob':
        return new Blob([bytes], { type: contentType ?? '' })
      case 'json':
        try {
          return JSON.parse(bytes.toString('utf8'))
        } catch {
          return null
        }
      default:
        return bytes.toString('utf8')
    }
  }

  finish() {
    clearTimeout(this.timer)
    this.timer = null
    this.controller = null
  }

  // A network error, a timeout or an abort: no response, then the event of the cause
  fail(type) {
    this.finish()
    this.status = 0
    this.statusText = ''
    this.text = ''
    this.result = null
    this.setState(DONE)
    this.dispatchEvent(progressEvent(type))
    this.dispatchEvent(progressEvent('loadend'))
  }

  finishWithTimeout() {
    const { controller } = this
    if (!controller) return
    this.controller = null
    controller.abort()
    this.fail('timeout')
  }

  abortRequest() {
    const { controller } = this
    if (!controller) return false
    this.controller = null
    controller.abort()
    return true
  }

  abort() {
    if (this.abortRequest()) this.fail('abort')
    this.readyState = UNSENT
  }
}

export const installXMLHttpRequest = () => {
  globalThis.XMLHttpRequest ??= XMLHttpRequest
}
