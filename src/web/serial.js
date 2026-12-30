// `navigator.serial`: the Web Serial API on the system's serial ports (native/src/serial.rs).
// The app owns the device, so there is no chooser: getPorts() gives every port, and
// requestPort({ filters }) the first port that matches. With no filter, or when none matches,
// requestPort() throws NotFoundError, as a browser when the user closes its chooser.
// SerialPort.getInfo() has the web's usbVendorId and usbProductId, and also the port's `path`
// (/dev/ttyUSB0, COM3), `manufacturer`, `product` and `serialNumber` when the system knows them.
// setSignals() and getSignals() are not done.
import native from '../native.js'

const DEFAULTS = { dataBits: 8, stopBits: 1, parity: 'none', bufferSize: 255, flowControl: 'none' }

export class SerialPort extends EventTarget {
  #path
  #info
  #id = null
  #readable = null
  #writable = null
  #controller = null

  constructor(port) {
    super()
    this.#path = port.name
    this.#info = {
      usbVendorId: port.vendorId,
      usbProductId: port.productId,
      path: port.name,
      manufacturer: port.manufacturer,
      product: port.product,
      serialNumber: port.serialNumber,
    }
    this.onconnect = null
    this.ondisconnect = null
  }

  get connected() {
    return native.serialList().some((p) => p.name === this.#path)
  }

  get readable() {
    return this.#readable
  }

  get writable() {
    return this.#writable
  }

  getInfo() {
    return Object.fromEntries(Object.entries(this.#info).filter(([, v]) => v != null))
  }

  async open(options = {}) {
    if (this.#id != null) throw new DOMException('The port is already open.', 'InvalidStateError')
    const baudRate = Number(options.baudRate)
    if (!(baudRate > 0)) throw new TypeError('open: baudRate is required')
    const o = { ...DEFAULTS, ...options, baudRate }
    let controller
    this.#readable = new ReadableStream(
      {
        start: (c) => {
          controller = c
        },
      },
      { highWaterMark: o.bufferSize, size: (chunk) => chunk.byteLength },
    )
    try {
      this.#id = native.serialOpen(
        this.#path,
        {
          baudRate,
          dataBits: o.dataBits,
          stopBits: o.stopBits,
          parity: o.parity,
        },
        (data) => {
          try {
            controller.enqueue(new Uint8Array(data.buffer, data.byteOffset, data.byteLength))
          } catch {
            // The app canceled the stream: drop the data.
          }
        },
        (message) => this.#lost(controller, message),
      )
    } catch (e) {
      this.#readable = null
      throw new DOMException(`Failed to open serial port: ${e.message}`, 'NetworkError')
    }
    const id = this.#id
    this.#writable = new WritableStream(
      {
        write: async (chunk) => {
          const bytes = ArrayBuffer.isView(chunk)
            ? Buffer.from(chunk.buffer, chunk.byteOffset, chunk.byteLength)
            : Buffer.from(chunk)
          await native.serialWrite(id, bytes)
        },
      },
      { highWaterMark: o.bufferSize, size: (chunk) => chunk.byteLength ?? chunk.length },
    )
    this.#controller = controller
  }

  // As the web, close() waits for the streams; it also cancels and closes them when the app
  // still holds them (the web would reject instead).
  async close() {
    if (this.#id == null) throw new DOMException('The port is already closed.', 'InvalidStateError')
    const id = this.#id
    this.#id = null
    try {
      this.#controller?.close()
    } catch {
      // Already errored or closed.
    }
    if (!this.#writable.locked) await this.#writable.close().catch(() => {})
    this.#readable = null
    this.#writable = null
    this.#controller = null
    await native.serialClose(id)
  }

  async forget() {
    if (this.#id != null) await this.close()
  }

  async setSignals() {
    throw new DOMException('setSignals is not supported', 'NotSupportedError')
  }

  async getSignals() {
    throw new DOMException('getSignals is not supported', 'NotSupportedError')
  }

  // Reading stopped: the device is gone.
  #lost(controller, message) {
    try {
      controller.error(new DOMException(message, 'NetworkError'))
    } catch {
      // Already closed.
    }
    const event = new Event('disconnect', { bubbles: true })
    this.ondisconnect?.(event)
    this.dispatchEvent(event)
    serial._disconnected(this)
  }
}

const matches = (port, filters) =>
  filters.some(
    (f) =>
      (f.usbVendorId == null || f.usbVendorId === port.vendorId) &&
      (f.usbProductId == null || f.usbProductId === port.productId),
  )

class Serial extends EventTarget {
  // One SerialPort object per path, as the web gives the same object again.
  #ports = new Map()
  onconnect = null
  ondisconnect = null

  #port(info) {
    let port = this.#ports.get(info.name)
    if (!port) {
      port = new SerialPort(info)
      this.#ports.set(info.name, port)
    }
    return port
  }

  async getPorts() {
    return native.serialList().map((info) => this.#port(info))
  }

  async requestPort({ filters = [] } = {}) {
    // Without a filter, the first port would be any device.
    const info = filters.length ? native.serialList().find((p) => matches(p, filters)) : null
    if (!info) throw new DOMException('No port selected by the user.', 'NotFoundError')
    return this.#port(info)
  }

  /** @internal */
  _disconnected(port) {
    const event = new Event('disconnect')
    Object.defineProperty(event, 'target', { value: port })
    this.ondisconnect?.(event)
    this.dispatchEvent(event)
  }
}

export const serial = new Serial()
