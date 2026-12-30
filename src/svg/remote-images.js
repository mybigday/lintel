// Remote `<image>` sources of SVG documents. Skia's SVG module loads image hrefs while it
// parses, on the render thread, so it reads only data URIs and local files (native/src/svg.rs).
// The app thread downloads http(s) images here and the serializer writes them as data URIs.

// Downloads kept, oldest first out. An SVG that shows more images than this downloads again.
const MAX_ENTRIES = 64

// url → { image: Image | null (failed) } or { waiters: Set<() => void> } while it downloads.
// Image: { uri: data URI, width, height } (the size is undefined for an unknown format).
const entries = new Map()

/**
 * The pixel size in the header of a PNG, GIF, JPEG or WebP image, or undefined. An `<image>`
 * without width/height takes this size in SVG 2 (browsers); Skia reads SVG 1.1, where the
 * size is 0.
 */
export const imageSize = (b) => {
  const be16 = (i) => (b[i] << 8) | b[i + 1]
  const le16 = (i) => b[i] | (b[i + 1] << 8)
  const le24 = (i) => le16(i) | (b[i + 2] << 16)
  const ascii = (i, s) => String.fromCharCode(...b.subarray(i, i + s.length)) === s
  if (ascii(1, 'PNG') && b.length >= 24)
    return { width: b.readUInt32BE(16), height: b.readUInt32BE(20) }
  if (ascii(0, 'GIF8') && b.length >= 10) return { width: le16(6), height: le16(8) }
  if (ascii(0, 'RIFF') && ascii(8, 'WEBP') && b.length >= 30) {
    if (ascii(12, 'VP8 ')) return { width: le16(26) & 0x3fff, height: le16(28) & 0x3fff }
    if (ascii(12, 'VP8L')) {
      const bits = b.readUInt32LE(21)
      return { width: (bits & 0x3fff) + 1, height: ((bits >> 14) & 0x3fff) + 1 }
    }
    if (ascii(12, 'VP8X')) return { width: le24(24) + 1, height: le24(27) + 1 }
    return undefined
  }
  if (b[0] === 0xff && b[1] === 0xd8) {
    // JPEG: the first start-of-frame segment (SOF0..SOF15 but DHT, JPG and DAC).
    for (let i = 2; i + 9 < b.length; i += 2 + be16(i + 2)) {
      if (b[i] !== 0xff) return undefined
      const marker = b[i + 1]
      if (marker >= 0xc0 && marker <= 0xcf && ![0xc4, 0xc8, 0xcc].includes(marker)) {
        return { width: be16(i + 7), height: be16(i + 5) }
      }
    }
  }
  return undefined
}

const download = async (url) => {
  const response = await fetch(url)
  if (!response.ok) throw new Error(`HTTP ${response.status}`)
  const type = response.headers.get('content-type')?.split(';')[0] || 'image/png'
  const bytes = Buffer.from(await response.arrayBuffer())
  return { uri: `data:${type};base64,${bytes.toString('base64')}`, ...imageSize(bytes) }
}

const remember = (url, entry) => {
  entries.delete(url)
  entries.set(url, entry)
  if (entries.size > MAX_ENTRIES) entries.delete(entries.keys().next().value)
}

export const isRemote = (href) => /^https?:\/\//i.test(href)

/**
 * A remote image as an Image (above) when it is downloaded, null when the download failed,
 * undefined while it downloads. `onLoad` runs once when a download that this call waits for ends.
 */
export const remoteImage = (url, onLoad) => {
  const entry = entries.get(url)
  if (entry && 'image' in entry) return entry.image
  if (entry) {
    entry.waiters.add(onLoad)
    return undefined
  }
  const waiters = new Set([onLoad])
  entries.set(url, { waiters })
  download(url)
    .catch((error) => {
      console.warn(`[lintel] svg image ${url}: ${error.message}`)
      return null
    })
    .then((image) => {
      remember(url, { image })
      for (const waiter of waiters) waiter()
    })
  return undefined
}
