// App updates of a packed app (design.md §12.10). An update is a new app.pack and the
// app's own files, put in the user's data folder; the loader (boot.cjs) starts it at the next
// start, checks it each time, and goes back to the previous version if it does not confirm
// itself. The native layer (the addon, node_modules) stays: a version with another one, or
// another Node, is a full install, from the installer the feed names.
//
// The feed (packaging/pack.mjs `feed`), per platform: <feed>/<platform>-<arch>/latest.json, a
// manifest { version, node, base, pack, installer? } signed with the pack key, and <version>/
// with app.pack, the app's files and the installer. Nothing from the feed counts before a
// signature check of the installed addon: the manifest's, then the pack's.
import { spawn } from 'node:child_process'
import { createHash } from 'node:crypto'
import { createReadStream, createWriteStream } from 'node:fs'
import { chmod, copyFile, mkdir, open, readdir, rename, rm, stat } from 'node:fs/promises'
import { dirname, isAbsolute, join, resolve } from 'node:path'
import { Readable, Transform } from 'node:stream'
import { pipeline } from 'node:stream/promises'
import { isMainThread, workerData } from 'node:worker_threads'

import { releaseSingleInstanceLock } from '../apis/single-instance.js'

/** Start a process that outlives this one. */
const detached = (cmd, argv) => spawn(cmd, argv, { detached: true, stdio: 'ignore' }).unref()

/** The loader's update API, or null when the app does not run from a pack with updates. */
const packOf = () => {
  const pack = globalThis.__lintelPack
  return pack?.updatesDir ? pack : null
}

// The feed's URL with or without the last slash, as in packaging/pack.mjs
const platformFeed = (feedUrl) =>
  new URL(`${process.platform}-${process.arch}/`, String(feedUrl).replace(/\/?$/, '/'))
const versionUrl = (feedUrl, version) =>
  new URL(`${encodeURIComponent(version)}/`, platformFeed(feedUrl))

/** The feed's manifest, after its signature check. */
const readManifest = async (pack, feedUrl) => {
  const res = await fetch(new URL('latest.json', platformFeed(feedUrl)))
  if (!res.ok) throw new Error(`update feed: HTTP ${res.status}`)
  const { manifest, signature } = await res.json()
  if (typeof manifest !== 'string' || !pack.verifyManifest(manifest, String(signature))) {
    throw new Error('update feed: the manifest signature does not match')
  }
  return JSON.parse(manifest)
}

/**
 * The newer version in the feed, or null. `kind`: 'pack' (an app update) or 'full' (another
 * Node or native layer: a full install, if the feed has an installer).
 */
export async function checkForUpdate(feedUrl) {
  const pack = packOf()
  if (!pack || !feedUrl) return null
  const manifest = await readManifest(pack, feedUrl)
  const currentVersion = pack.index.appVersion
  if (pack.compareVersions(manifest.version, currentVersion) <= 0) return null
  // It was rolled back (it did not confirm itself): wait for a newer one.
  if (manifest.version === pack.readState().failed) return null
  const fits = manifest.node === process.versions.node && manifest.base === pack.index.base
  return { version: manifest.version, currentVersion, kind: fits ? 'pack' : 'full', manifest }
}

const counter = (onBytes) =>
  new Transform({
    transform(chunk, _, done) {
      onBytes?.(chunk.length)
      done(null, chunk)
    },
  })

const download = async (url, file, onBytes) => {
  const res = await fetch(url)
  if (!res.ok || !res.body) throw new Error(`${url}: HTTP ${res.status}`)
  await mkdir(dirname(file), { recursive: true })
  await pipeline(Readable.fromWeb(res.body), counter(onBytes), createWriteStream(file))
}

const sha256File = async (file) => {
  const hash = createHash('sha256')
  await pipeline(createReadStream(file), hash)
  return hash.digest('hex')
}

/** Bytes `start`..`end` (inclusive) of `url`, or null when the server does not give ranges. */
const range = async (url, start, end) => {
  const res = await fetch(url, { headers: { Range: `bytes=${start}-${end}` } })
  if (res.status !== 206) {
    await res.body?.cancel()
    return null
  }
  const data = Buffer.from(await res.arrayBuffer())
  if (data.length !== end - start + 1) throw new Error(`${url}: short range`)
  return data
}

const readAt = async (file, position, length) => {
  const fh = await open(file, 'r')
  try {
    const data = Buffer.alloc(length)
    await fh.read(data, 0, length, position)
    return data
  } finally {
    await fh.close()
  }
}

/**
 * Get the pack of the update into `file`: with ranges, only the entries the running pack does not
 * have (most of an update is often the same bytecode); else all of it. Gives the bytes downloaded.
 */
const fetchPack = async (pack, url, file, expected, onBytes) => {
  await mkdir(dirname(file), { recursive: true })
  const head = await range(url, 0, 11)
  const index = head && (await range(url, 12, 12 + head.readUInt32LE(8) - 1))
  const entries = index && Object.values(JSON.parse(index.toString()).entries)
  const blobs = 12 + (index?.length ?? 0)
  const covered = entries && blobs + entries.reduce((n, e) => n + e.size, 0) + 72
  if (!entries || covered !== expected.size) {
    await download(url, file, onBytes)
    return
  }
  onBytes?.(head.length + index.length)
  const runningFile = join(pack.appDir, 'app.pack')
  const runningBlobs = 12 + (await readAt(runningFile, 0, 12)).readUInt32LE(8)
  const running = Object.values(pack.index.entries)
  const fh = await open(file, 'w')
  try {
    await fh.write(head, 0, head.length, 0)
    await fh.write(index, 0, index.length, 12)
    for (const entry of entries) {
      const same = running.find((r) => r.sha256 === entry.sha256 && r.size === entry.size)
      const position = blobs + entry.offset
      const data = same
        ? await readAt(runningFile, runningBlobs + same.offset, same.size)
        : await range(url, position, position + entry.size - 1)
      if (!data) throw new Error(`${url}: the server stopped giving ranges`)
      if (!same) onBytes?.(data.length)
      await fh.write(data, 0, data.length, position)
    }
    const trailer = await range(url, expected.size - 72, expected.size - 1)
    if (!trailer) throw new Error(`${url}: the server stopped giving ranges`)
    onBytes?.(trailer.length)
    await fh.write(trailer, 0, trailer.length, expected.size - 72)
  } finally {
    await fh.close()
  }
}

/**
 * Download the update `info` (from checkForUpdate) and stage it: the loader starts it at the
 * next start. `onProgress(bytes)` reports the bytes downloaded so far.
 */
export async function downloadUpdate(feedUrl, info, { onProgress } = {}) {
  const pack = packOf()
  if (!pack) throw new Error('updates need a packed app')
  if (info.kind !== 'pack') {
    throw new Error(`version ${info.version} needs a full install (another Node or native layer)`)
  }
  const base = versionUrl(feedUrl, info.version)
  const staging = join(pack.updatesDir, `${info.version}.partial`)
  await rm(staging, { recursive: true, force: true })
  let bytes = 0
  const onBytes = (n) => {
    bytes += n
    onProgress?.(bytes)
  }

  // The pack first: its signature says which files belong to it.
  const packFile = join(staging, 'app.pack')
  await fetchPack(pack, new URL('app.pack', base), packFile, info.manifest.pack, onBytes)
  if ((await sha256File(packFile)) !== info.manifest.pack.sha256) {
    throw new Error('update: the pack is not the one the manifest names')
  }
  const index = pack.inspect(packFile, false)
  const running = pack.index
  if (index.appVersion !== info.version) throw new Error('update: the pack has another version')
  if (index.node !== process.versions.node || index.base !== running.base) {
    throw new Error('update: the pack needs another Node or native layer')
  }

  for (const [name, file] of Object.entries(index.files)) {
    if (file.base) continue
    // Signed names, but checked before they become paths to write.
    if (isAbsolute(name) || name.split(/[\\/]/).includes('..')) {
      throw new Error(`update: bad file name ${name}`)
    }
    const target = join(staging, name)
    const same = running.files[name]
    if (same && !same.base && same.sha256 === file.sha256) {
      await mkdir(dirname(target), { recursive: true })
      await copyFile(join(pack.appDir, name), target)
    } else {
      const url = new URL(name.split('/').map(encodeURIComponent).join('/'), base)
      await download(url, target, onBytes)
    }
  }
  // Every file, hashed (native code too), against the signed index.
  pack.inspect(packFile, true)

  const dir = join(pack.updatesDir, info.version)
  await rm(dir, { recursive: true, force: true })
  await rename(staging, dir)
  pack.writeState({ ...pack.readState(), pending: { version: info.version, tries: 0 } })
  return { version: info.version, dir, bytes }
}

/**
 * Download the full installer of `info` (kind 'full') and check it against the signed manifest.
 * Gives its path.
 */
export async function downloadInstaller(feedUrl, info, { onProgress } = {}) {
  const pack = packOf()
  const installer = info.manifest?.installer
  if (!pack || !installer) throw new Error(`version ${info.version}: the feed has no installer`)
  if (installer.file.includes('/') || installer.file.includes('\\')) {
    throw new Error(`update: bad installer name ${installer.file}`)
  }
  const file = join(pack.updatesDir, 'installers', info.version, installer.file)
  let bytes = 0
  await download(
    new URL(encodeURIComponent(installer.file), versionUrl(feedUrl, info.version)),
    file,
    (n) => {
      bytes += n
      onProgress?.(bytes)
    },
  )
  if ((await stat(file)).size !== installer.size || (await sha256File(file)) !== installer.sha256) {
    await rm(file, { force: true })
    throw new Error('update: the installer is not the one the manifest names')
  }
  return file
}

/**
 * Hand the installer over to the platform; the caller exits after it.
 * - Linux, from an AppImage: the installer is the new AppImage. It takes the place of the running
 *   one ($APPIMAGE) and starts.
 * - Windows: the NSIS installer runs silently (as electron-updater: /S --updated) and starts the
 *   app when done.
 * - macOS: a zip with the .app bundle; the bundle takes the place of the running one and starts.
 */
export async function installFull(file, args = process.argv.slice(2)) {
  if (process.platform === 'linux') {
    const target = process.env.APPIMAGE
    if (!target) throw new Error(`not an AppImage: install ${file} by hand`)
    const next = `${target}.new`
    await copyFile(file, next)
    await chmod(next, 0o755)
    await rename(next, target)
    detached(target, args)
  } else if (process.platform === 'win32') {
    detached(file, ['/S', '--updated', '--force-run'])
  } else if (process.platform === 'darwin') {
    const bundle = resolve(process.execPath, '../../..')
    const unpacked = `${bundle}.new`
    await rm(unpacked, { recursive: true, force: true })
    await new Promise((done, fail) =>
      spawn('ditto', ['-x', '-k', file, unpacked])
        .on('exit', (code) => (code === 0 ? done() : fail(new Error(`ditto: ${code}`))))
        .on('error', fail),
    )
    const [app] = (await readdir(unpacked)).filter((n) => n.endsWith('.app'))
    if (!app) throw new Error(`${file}: no .app bundle`)
    await rm(`${bundle}.old`, { recursive: true, force: true })
    await rename(bundle, `${bundle}.old`)
    await rename(join(unpacked, app), bundle)
    await rm(unpacked, { recursive: true, force: true })
    detached('open', ['-n', bundle, '--args', ...args])
  } else {
    throw new Error(`no full install on ${process.platform}`)
  }
}

/** The running version works (call it once the app is up): a pending update becomes current. */
export const confirmStarted = () => packOf()?.confirm()

/** Start the app again with `args` (to run a staged update, or to restart); the caller exits
 * after it. Without a pack, the same Node and main module start again (app.js). Each call starts
 * one process: the caller exits after it. */
export const relaunch = (args) => {
  // Any pack (with updates or not) starts through its loader.
  const pack = globalThis.__lintelPack
  // The next process must not find this one holding the lock (it would exit as a second start).
  releaseSingleInstanceLock()
  if (pack?.relaunch) return pack.relaunch(args)
  const main = isMainThread ? [...process.execArgv, process.argv[1]] : workerData?.relaunch
  if (!main) throw new Error('relaunch: not on the main thread or the app thread of startApp()')
  detached(process.execPath, [...main, ...args])
}
