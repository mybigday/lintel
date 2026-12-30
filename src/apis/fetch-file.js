// fetch() of file: URLs, as Electron and React Native allow (Node's fetch does not). Apps load
// local assets this way, e.g. 3D models and textures through three.js loaders.
import { readFile } from 'node:fs/promises'
import { extname } from 'node:path'
import { fileURLToPath } from 'node:url'

const TYPES = {
  '.png': 'image/png',
  '.jpg': 'image/jpeg',
  '.jpeg': 'image/jpeg',
  '.webp': 'image/webp',
  '.gif': 'image/gif',
  '.svg': 'image/svg+xml',
  '.json': 'application/json',
  '.gltf': 'model/gltf+json',
  '.glb': 'model/gltf-binary',
  '.hdr': 'image/vnd.radiance',
  '.exr': 'image/x-exr',
  '.wasm': 'application/wasm',
  '.txt': 'text/plain',
  '.html': 'text/html',
  '.js': 'text/javascript',
}

const urlOf = (input) =>
  typeof input === 'string' ? input : input instanceof URL ? input.href : input?.url

// ProgressEvent, as browsers and web workers have: loaders report fetch progress with it
// (three's FileLoader). Node has Event but not this one.
class ProgressEvent extends Event {
  constructor(type, init = {}) {
    super(type, init)
    this.lengthComputable = !!init.lengthComputable
    this.loaded = init.loaded ?? 0
    this.total = init.total ?? 0
  }
}

export const installFileFetch = () => {
  globalThis.ProgressEvent ??= ProgressEvent
  const fetchUrl = globalThis.fetch
  if (!fetchUrl || fetchUrl.__fileUrls) return
  const fetchWithFiles = async (input, init) => {
    const url = urlOf(input)
    if (typeof url !== 'string' || !url.startsWith('file:')) return fetchUrl(input, init)
    init?.signal?.throwIfAborted()
    let body
    try {
      body = await readFile(fileURLToPath(url))
    } catch (e) {
      // As a browser: a missing file is a network error, not an HTTP status.
      throw new TypeError(`fetch failed: ${e.message}`, { cause: e })
    }
    const type = TYPES[extname(new URL(url).pathname).toLowerCase()] ?? 'application/octet-stream'
    const response = new Response(body, { status: 200, headers: { 'content-type': type } })
    Object.defineProperty(response, 'url', { value: url })
    return response
  }
  fetchWithFiles.__fileUrls = true
  globalThis.fetch = fetchWithFiles
}
