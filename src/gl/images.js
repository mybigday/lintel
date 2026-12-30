// createImageBitmap and ImageBitmap for WebGL texture uploads (§11.9). Skia decodes the image
// on a worker thread (native decodeImage); the bitmap keeps RGBA pixels for texImage2D. There is
// no `document` on the host, so these are the image path that three.js uses (ImageBitmapLoader);
// an app can route three's ImageLoader to NativeImageDecoder.
import native from '../native.js'

export class ImageBitmap {
  constructor(width, height, rgba) {
    this.width = width
    this.height = height
    this._rgba = rgba
    this._isBitmap = true
  }

  close() {
    this._rgba = null
    this.width = 0
    this.height = 0
  }
}

const bytesOf = async (source) => {
  if (source instanceof Uint8Array) return source
  if (source instanceof ArrayBuffer) return new Uint8Array(source)
  if (ArrayBuffer.isView(source)) {
    return new Uint8Array(source.buffer, source.byteOffset, source.byteLength)
  }
  if (typeof source?.arrayBuffer === 'function') return new Uint8Array(await source.arrayBuffer())
  return null
}

export const decodeImage = async (source, { flipY = false, premultiply = false } = {}) => {
  const bytes = await bytesOf(source)
  if (!bytes) throw new TypeError('decodeImage: not encoded image data')
  const { width, height, data } = await native.decodeImage(bytes, flipY, premultiply)
  return { width, height, data: new Uint8Array(data.buffer, data.byteOffset, data.byteLength) }
}

// createImageBitmap(source [, sx, sy, sw, sh] [, options]): sources are a Blob, a decoded
// image, ImageData or another ImageBitmap. Cropping is not written yet.
export const createImageBitmap = async (source, ...args) => {
  const options = (args.length === 1 || args.length === 5 ? args[args.length - 1] : null) ?? {}
  const flipY = options.imageOrientation === 'flipY'
  const premultiply = options.premultiplyAlpha === 'premultiply'
  if (source?._rgba || source?.data instanceof Uint8ClampedArray) {
    const rgba = new Uint8Array(source._rgba ?? source.data)
    const { width, height } = source
    if (flipY) {
      const row = width * 4
      const tmp = new Uint8Array(row)
      for (let y = 0; y < height >> 1; y++) {
        const a = y * row
        const b = (height - 1 - y) * row
        tmp.set(rgba.subarray(a, a + row))
        rgba.copyWithin(a, b, b + row)
        rgba.set(tmp, b)
      }
    }
    return new ImageBitmap(width, height, rgba)
  }
  const { width, height, data } = await decodeImage(source, { flipY, premultiply })
  return new ImageBitmap(width, height, data)
}

// Host extension (as NativeAnimation): decode to an ImageData-shaped object, which WebGL uploads
// as an image element (UNPACK_FLIP_Y_WEBGL and UNPACK_PREMULTIPLY_ALPHA_WEBGL apply).
export const NativeImageDecoder = {
  decode: async (source) => {
    const { width, height, data } = await decodeImage(source)
    return {
      width,
      height,
      data: new Uint8ClampedArray(data.buffer, data.byteOffset, data.byteLength),
      colorSpace: 'srgb',
    }
  },
}

export const installImageGlobals = () => {
  globalThis.createImageBitmap ??= createImageBitmap
  globalThis.ImageBitmap ??= ImageBitmap
}
