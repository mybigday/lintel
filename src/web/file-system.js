// The web's File System Access API on the system file dialogs (native/src/dialog.rs):
// showOpenFilePicker, showSaveFilePicker and showDirectoryPicker give FileSystemFileHandle and
// FileSystemDirectoryHandle objects on real files. The app owns the window, so permissions are
// always 'granted'. A closed dialog rejects with an AbortError, as on the web.
// `getPathForFile(file)` (as Electron's webUtils) gives the path of a File from a handle.
import { openAsBlob } from 'node:fs'
import { mkdir, open, readdir, rm, rmdir, stat } from 'node:fs/promises'
import { homedir } from 'node:os'
import { basename, extname, join, resolve } from 'node:path'

import native from '../native.js'

const paths = new WeakMap()

/** The path of a File that a FileSystemFileHandle gave, else ''. */
export const getPathForFile = (file) => paths.get(file) ?? ''

const notFound = (name) => new DOMException(`${name} was not found`, 'NotFoundError')

const typeMismatch = (name) =>
  new DOMException(`${name} is not of the kind asked for`, 'TypeMismatchError')

// A small table for File.type; the web leaves unknown types empty too.
const TYPES = {
  '.png': 'image/png',
  '.jpg': 'image/jpeg',
  '.jpeg': 'image/jpeg',
  '.gif': 'image/gif',
  '.webp': 'image/webp',
  '.svg': 'image/svg+xml',
  '.mp3': 'audio/mpeg',
  '.wav': 'audio/wav',
  '.ogg': 'audio/ogg',
  '.mp4': 'video/mp4',
  '.webm': 'video/webm',
  '.json': 'application/json',
  '.pdf': 'application/pdf',
  '.zip': 'application/zip',
  '.txt': 'text/plain',
  '.csv': 'text/csv',
  '.html': 'text/html',
}

class FileSystemHandle {
  constructor(kind, path) {
    this.kind = kind
    this.name = basename(path)
    this._path = path
  }

  async isSameEntry(other) {
    return (
      other instanceof FileSystemHandle && other.kind === this.kind && other._path === this._path
    )
  }

  async queryPermission() {
    return 'granted'
  }

  async requestPermission() {
    return 'granted'
  }
}

export class FileSystemWritableFileStream extends WritableStream {
  #fd
  #position = 0

  constructor(fd) {
    let self
    super({
      write: (chunk) => self.#write(chunk),
      close: () => fd.close(),
      abort: () => fd.close(),
    })
    self = this
    this.#fd = fd
  }

  async #write(chunk) {
    if (chunk && typeof chunk === 'object' && 'type' in chunk && !ArrayBuffer.isView(chunk)) {
      if (chunk.type === 'seek') return void (this.#position = chunk.position)
      if (chunk.type === 'truncate') {
        await this.#fd.truncate(chunk.size)
        this.#position = Math.min(this.#position, chunk.size)
        return
      }
      if ('position' in chunk && chunk.position != null) this.#position = chunk.position
      return this.#write(chunk.data)
    }
    let data
    if (typeof chunk === 'string') data = Buffer.from(chunk)
    else if (chunk instanceof Blob) data = Buffer.from(await chunk.arrayBuffer())
    else if (chunk instanceof ArrayBuffer) data = Buffer.from(chunk)
    else if (ArrayBuffer.isView(chunk))
      data = Buffer.from(chunk.buffer, chunk.byteOffset, chunk.byteLength)
    else throw new TypeError('write: give a string, BufferSource, Blob or a write command')
    const { bytesWritten } = await this.#fd.write(data, 0, data.length, this.#position)
    this.#position += bytesWritten
  }

  async write(data) {
    const writer = this.getWriter()
    try {
      await writer.write(data)
    } finally {
      writer.releaseLock()
    }
  }

  seek(position) {
    return this.write({ type: 'seek', position })
  }

  truncate(size) {
    return this.write({ type: 'truncate', size })
  }
}

export class FileSystemFileHandle extends FileSystemHandle {
  constructor(path) {
    super('file', path)
  }

  async getFile() {
    const info = await stat(this._path).catch(() => {
      throw notFound(this.name)
    })
    const blob = await openAsBlob(this._path)
    const file = new File([blob], this.name, {
      type: TYPES[extname(this.name).toLowerCase()] ?? '',
      lastModified: info.mtimeMs,
    })
    paths.set(file, this._path)
    return file
  }

  // Not as the web, which writes a swap file and swaps it in on close: the stream writes the file
  // in place (without keepExistingData, it is emptied first).
  async createWritable({ keepExistingData = false } = {}) {
    const fd = await open(this._path, keepExistingData ? 'r+' : 'w').catch(async (e) => {
      if (e.code === 'ENOENT' && keepExistingData) return open(this._path, 'w')
      throw e
    })
    return new FileSystemWritableFileStream(fd)
  }
}

export class FileSystemDirectoryHandle extends FileSystemHandle {
  constructor(path) {
    super('directory', path)
  }

  async getFileHandle(name, { create = false } = {}) {
    const path = this.#child(name)
    const info = await stat(path).catch(() => null)
    if (info && !info.isFile()) throw typeMismatch(name)
    if (!info) {
      if (!create) throw notFound(name)
      await (await open(path, 'a')).close()
    }
    return new FileSystemFileHandle(path)
  }

  async getDirectoryHandle(name, { create = false } = {}) {
    const path = this.#child(name)
    const info = await stat(path).catch(() => null)
    if (info && !info.isDirectory()) throw typeMismatch(name)
    if (!info) {
      if (!create) throw notFound(name)
      await mkdir(path)
    }
    return new FileSystemDirectoryHandle(path)
  }

  async removeEntry(name, { recursive = false } = {}) {
    const path = this.#child(name)
    const info = await stat(path).catch(() => {
      throw notFound(name)
    })
    // As the web: a folder that is not empty needs `recursive`.
    if (info.isDirectory() && !recursive) {
      await rmdir(path).catch((e) => {
        throw e.code === 'ENOTEMPTY'
          ? new DOMException(`${name} is not empty`, 'InvalidModificationError')
          : e
      })
    } else await rm(path, { recursive })
  }

  async resolve(handle) {
    const rel =
      handle._path.startsWith(this._path + '/') || handle._path.startsWith(this._path + '\\')
    if (handle._path === this._path) return []
    return rel ? handle._path.slice(this._path.length + 1).split(/[\\/]/) : null
  }

  async *entries() {
    for (const entry of await readdir(this._path, { withFileTypes: true })) {
      const path = join(this._path, entry.name)
      if (entry.isDirectory()) yield [entry.name, new FileSystemDirectoryHandle(path)]
      else if (entry.isFile()) yield [entry.name, new FileSystemFileHandle(path)]
    }
  }

  async *keys() {
    for await (const [name] of this.entries()) yield name
  }

  async *values() {
    for await (const [, handle] of this.entries()) yield handle
  }

  [Symbol.asyncIterator]() {
    return this.entries()
  }

  #child(name) {
    if (!name || name === '.' || name === '..' || /[\\/]/.test(name)) {
      throw new TypeError(`${name} is not a valid file name`)
    }
    return join(this._path, name)
  }
}

// The web's well-known folders for `startIn`.
const WELL_KNOWN = {
  desktop: 'Desktop',
  documents: 'Documents',
  downloads: 'Downloads',
  music: 'Music',
  pictures: 'Pictures',
  videos: 'Videos',
}

const startPath = (startIn) => {
  if (startIn instanceof FileSystemHandle) return startIn._path
  return WELL_KNOWN[startIn] ? join(homedir(), WELL_KNOWN[startIn]) : undefined
}

// The web's `types` ([{ description, accept: { mime: ['.ext'] } }]) as dialog filters.
const filtersOf = (types = [], excludeAcceptAllOption = false) => {
  const filters = types.map((t) => ({
    name: String(t.description ?? ''),
    extensions: Object.values(t.accept ?? {})
      .flat()
      .map((e) => String(e).replace(/^\./, '')),
  }))
  if (!excludeAcceptAllOption || !filters.length)
    filters.push({ name: 'All files', extensions: ['*'] })
  return filters
}

const pick = async (options) => {
  const picked = await native.showOpenDialog(options)
  if (!picked.length) throw new DOMException('The user aborted a request.', 'AbortError')
  return picked
}

export const showOpenFilePicker = async ({
  multiple = false,
  types,
  excludeAcceptAllOption,
  startIn,
} = {}) =>
  (
    await pick({
      multiple,
      filters: filtersOf(types, excludeAcceptAllOption),
      defaultPath: startPath(startIn),
    })
  ).map((path) => new FileSystemFileHandle(path))

export const showSaveFilePicker = async ({
  suggestedName,
  types,
  excludeAcceptAllOption,
  startIn,
} = {}) => {
  const folder = startPath(startIn)
  const name = suggestedName ? basename(String(suggestedName)) : undefined
  const [path] = await pick({
    save: true,
    filters: filtersOf(types, excludeAcceptAllOption),
    defaultPath: name ? join(folder ?? homedir(), name) : folder,
  })
  // As the web: the picked file exists afterwards, and is empty.
  const fd = await open(resolve(path), 'w')
  await fd.close()
  return new FileSystemFileHandle(path)
}

export const showDirectoryPicker = async ({ startIn } = {}) => {
  const [path] = await pick({ directory: true, defaultPath: startPath(startIn) })
  return new FileSystemDirectoryHandle(path)
}

export const installFileSystemGlobals = () => {
  Object.assign(globalThis, {
    showOpenFilePicker,
    showSaveFilePicker,
    showDirectoryPicker,
    FileSystemHandle,
    FileSystemFileHandle,
    FileSystemDirectoryHandle,
    FileSystemWritableFileStream,
  })
}
