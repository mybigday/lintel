'use strict'
// The loader of a packed app (design.md §12.5). It starts every thread and process:
// the main entry, and each Worker or fork (src/pack/entries.js) on the entry it names.
//
// Two ways to run it:
// - In the single executable (Node SEA, packaging/pack.mjs `sea`): the executable holds this file
//   (as its main script and as the asset `boot.cjs`, for Worker threads) and its settings
//   (`boot.json`). The installed app folder is fixed by the executable's place, and the
//   environment cannot change it, the addon or Node's options: the OS code signing of the
//   executable covers the loader and what it trusts (§12.9).
// - `node <app>/boot.cjs`, for development: the app folder is this file's folder.
//
// Updates (§12.10) are app folders in the user's data folder, with app.pack and the app's own
// files; the native layer (the addon, node_modules) stays in the installed folder. The main
// process starts the newest update that passes its checks, else the installed app.
const { fork, spawn } = require('node:child_process')
const {
  closeSync,
  openSync,
  readdirSync,
  readFileSync,
  readSync,
  realpathSync,
  renameSync,
  rmSync,
  writeFileSync,
} = require('node:fs')
const { builtinModules, createRequire, registerHooks } = require('node:module')
const { homedir } = require('node:os')
const { dirname, join, resolve, sep } = require('node:path')
const { fileURLToPath, pathToFileURL } = require('node:url')
const v8 = require('node:v8')
const vm = require('node:vm')
const { isMainThread, Worker } = require('node:worker_threads')

const sea = (() => {
  try {
    const mod = require('node:sea')
    return mod.isSea() ? mod : null
  } catch {
    return null
  }
})()

const readJson = (file) => {
  try {
    return JSON.parse(readFileSync(file, 'utf8'))
  } catch {
    return null
  }
}

// The installed app folder: next to the executable (`resources/app`, or `Contents/Resources/app`
// in a macOS bundle), or this file's folder.
const installedDir = !sea
  ? __dirname
  : process.platform === 'darwin'
    ? resolve(dirname(process.execPath), '../Resources/app')
    : join(dirname(process.execPath), 'resources/app')
const config =
  (sea ? JSON.parse(sea.getAsset('boot.json', 'utf8')) : readJson(join(__dirname, 'boot.json'))) ??
  {}
const updatesDir = config.updates ? join(homedir(), config.updates) : null
const addonPath = sea
  ? join(installedDir, 'lintel.node')
  : (process.env.LINTEL_ADDON ?? join(installedDir, 'lintel.node'))
// For the host code (the renderer loads the addon by this name).
process.env.LINTEL_ADDON = addonPath

// Packages come from the installed app folder only, as in a packaged Electron app (its
// reset-search-paths). Node looks for a package name in every `node_modules` above the app
// folder, then in NODE_PATH and the home folder: places that others can write (`/tmp` above a
// mounted AppImage), where a package the app does not ship would load from. So a package name
// that code of the app folder asks for, and that resolves outside the folder, is not found.
// Paths and URLs load as they are: the app names those itself. Once per thread.
const packageRoots = [installedDir]
try {
  const real = realpathSync(installedDir)
  if (real !== installedDir) packageRoots.push(real)
} catch {
  // No app folder: the addon fails to load below, with the reason.
}
const inApp = (file) => packageRoots.some((root) => file.startsWith(root + sep))
const isPackageName = (specifier) =>
  !/^(\.{0,2}[\\/]|[A-Za-z]:[\\/]|#|[a-z][a-z0-9+.-]+:)/i.test(specifier) &&
  !builtinModules.includes(specifier)
registerHooks?.({
  resolve(specifier, context, nextResolve) {
    const result = nextResolve(specifier, context)
    if (!isPackageName(specifier) || !result.url?.startsWith('file:')) return result
    const parent = context.parentURL
    if (!parent?.startsWith('file:') || !inApp(fileURLToPath(parent))) return result
    if (inApp(fileURLToPath(result.url))) return result
    const error = new Error(
      `Cannot find module '${specifier}' (it is not in the app; outside it: ${fileURLToPath(result.url)})`,
    )
    error.code = 'MODULE_NOT_FOUND'
    throw error
  },
})

// The crash monitor of the app (src/crash-reporter.js): this executable, with no app. It writes
// the minidumps of the app process and ends when the app is gone.
if (isMainThread && require.main === module && process.env.LINTEL_CRASH_MONITOR) {
  const { socket, directory, pid } = JSON.parse(process.env.LINTEL_CRASH_MONITOR)
  createRequire(join(installedDir, 'boot.cjs'))(addonPath).crashMonitorRun(socket, directory, pid)
  process.exit(0)
}

const isEntryProcess = isMainThread && Boolean(process.env.LINTEL_PACK_ENTRY)
if (sea && isEntryProcess) {
  // A fork of the executable: Node gives [exe, exe, <module path>, ...args]. Drop the module
  // path, so that the entry reads its arguments from argv[2], as without the executable.
  process.argv.splice(2, 1)
}

/** -1, 0 or 1: version `a` against `b` (x.y.z, then a pre-release such as -beta.4). */
const compareVersions = (a, b) => {
  const parse = (v) => {
    const [main, pre] = String(v).split('-', 2)
    return { main: main.split('.').map(Number), pre: pre?.split('.') ?? null }
  }
  const x = parse(a)
  const y = parse(b)
  for (let i = 0; i < 3; i++) {
    if ((x.main[i] ?? 0) !== (y.main[i] ?? 0)) return (x.main[i] ?? 0) > (y.main[i] ?? 0) ? 1 : -1
  }
  if (!x.pre || !y.pre) return x.pre === y.pre ? 0 : x.pre ? -1 : 1
  for (let i = 0; i < Math.max(x.pre.length, y.pre.length); i++) {
    const [p, q] = [x.pre[i], y.pre[i]]
    if (p === q) continue
    if (p === undefined) return -1
    if (q === undefined) return 1
    const [n, m] = [Number(p), Number(q)]
    if (!Number.isNaN(n) && !Number.isNaN(m)) return n > m ? 1 : -1
    return p > q ? 1 : -1
  }
  return 0
}

// --- Update state: <updates>/state.json { current, previous, pending: { version, tries } } ---

const statePath = () => join(updatesDir, 'state.json')
const readState = () => (updatesDir && readJson(statePath())) || {}
const writeState = (state) => {
  const tmp = `${statePath()}.${process.pid}.tmp`
  writeFileSync(tmp, JSON.stringify(state, null, 2))
  renameSync(tmp, statePath())
}
// A pending update gets this many starts to confirm itself (pack.confirm()).
const MAX_TRIES = 2

// The index of a pack, read without a check: only to choose which pack to check.
const peekIndex = (file) => {
  let fd
  try {
    fd = openSync(file, 'r')
    const head = Buffer.alloc(12)
    readSync(fd, head, 0, 12, 0)
    const json = Buffer.alloc(head.readUInt32LE(8))
    readSync(fd, json, 0, json.length, 12)
    return JSON.parse(json.toString())
  } catch {
    return null
  } finally {
    if (fd !== undefined) closeSync(fd)
  }
}

let native
let index
let appDir

/** Open the pack at `dir` with the installed addon: its signature, and every file it lists. */
const openAt = (dir) => {
  index = JSON.parse(
    native.packOpen(
      join(dir, 'app.pack'),
      process.env.LINTEL_PACK_FULL_CHECK === '1',
      installedDir,
    ),
  )
  appDir = dir
}

/** The folders to try, newest first: a pending update, the current one, the installed app. */
const candidates = () => {
  if (!updatesDir) return []
  const state = readState()
  const list = []
  if (state.pending) {
    const tries = (state.pending.tries ?? 0) + 1
    if (tries > MAX_TRIES) {
      console.warn(
        `[pack] update ${state.pending.version} did not start ${MAX_TRIES} times: dropped`,
      )
      writeState({ ...state, pending: undefined, failed: state.pending.version })
    } else {
      writeState({ ...state, pending: { ...state.pending, tries } })
      list.push(state.pending.version)
    }
  }
  if (state.current) list.push(state.current)
  return list
}

const choose = () => {
  // A thread or process of a running app uses the folder its main process chose: an update
  // folder (checked again here), or the installed one.
  const inherited = process.env.LINTEL_APP_DIR
  if ((isEntryProcess || !isMainThread) && inherited) {
    const inUpdates = updatesDir && inherited.startsWith(join(updatesDir, sep))
    if (inherited === installedDir || inUpdates) return openAt(inherited)
  }
  for (const version of candidates()) {
    const dir = join(updatesDir, version)
    const peek = peekIndex(join(dir, 'app.pack'))
    const fits =
      peek?.appVersion === version &&
      peek.node === process.versions.node &&
      compareVersions(version, config.appVersion) > 0
    if (!fits) continue
    try {
      openAt(dir)
      if (index.appVersion !== version) throw new Error('app pack: the version changed')
      return
    } catch (error) {
      console.warn(`[pack] update ${version}: ${error.message}; trying the next`)
      if (index) throw error // opened, but not the pack it said it was: stop
    }
  }
  openAt(installedDir)
}

const open = () => {
  if (index) return index
  native = createRequire(join(installedDir, 'boot.cjs'))(addonPath)
  const key = native.packKey()
  if (key.dev && isMainThread && !isEntryProcess) {
    console.warn('[pack] this build trusts the development key')
  }
  choose()
  process.env.LINTEL_APP_DIR = appDir
  if (isMainThread && !isEntryProcess) {
    const from = appDir === installedDir ? 'installed' : `update in ${appDir}`
    console.log(`[pack] app ${index.appVersion} (${from})`)
  }
  index.read = native.packRead
  // As at build time: every function compiled up front, and never dropped, as V8 could only
  // compile it again from the placeholder source (§12.4). Same flags, or V8 rejects the cache.
  v8.setFlagsFromString('--no-lazy')
  v8.setFlagsFromString('--no-flush-bytecode')
  return index
}

// The code a Worker thread runs to load this file and start an entry.
const workerCode = (name) =>
  sea
    ? `const m = { exports: {} }
new Function('exports', 'require', 'module', '__filename', '__dirname',
  require('node:sea').getAsset('boot.cjs', 'utf8'))(m.exports, require, m, ${JSON.stringify(process.execPath)}, '')
m.exports.runEntry(${JSON.stringify(name)})`
    : `require(${JSON.stringify(__filename)}).runEntry(${JSON.stringify(name)})`

// The placeholder source of an entry's bytecode: V8 checks only its length. With the entry's
// line lengths (`lines`, pack.mjs), it has the source's line breaks, so stack traces give the
// bundle's lines and columns (else every frame is on line 1).
const placeholder = ({ sourceLength, lines }) => {
  const text = Buffer.alloc(sourceLength, 0x20)
  let at = 0
  let n = 0
  let scale = 1
  for (const byte of lines ? Buffer.from(lines, 'base64') : []) {
    n += (byte & 0x7f) * scale
    scale *= 0x80
    if (byte & 0x80) continue
    at += n
    if (at >= sourceLength) break
    text[at] = 0x0a
    at += 1
    n = 0
    scale = 1
  }
  return text.toString('latin1')
}

/** Run the pack entry `name` in this thread, and give its exports. */
const runEntry = (name) => {
  const { entries, node, read } = open()
  const entry = entries[name]
  if (!entry) throw new Error(`[pack] no entry ${name}`)
  const filename = join(appDir, name)
  const appUrl = pathToFileURL(appDir + sep).href
  pack.appUrl = appUrl
  globalThis.__lintelPack = pack
  globalThis.__lintelAppUrl = appUrl
  globalThis.__lintelEntryUrl = pathToFileURL(filename).href
  const script = new vm.Script(placeholder(entry), {
    filename,
    cachedData: read(name),
  })
  if (script.cachedDataRejected) {
    throw new Error(
      `[pack] V8 rejected the bytecode of ${name}: it was built with Node ${node} ` +
        `(this is ${process.versions.node}), and V8 flags (NODE_OPTIONS) must match too`,
    )
  }
  const module = { exports: {}, filename, id: filename, loaded: false }
  script.runInThisContext()(
    module.exports,
    // Packages (the native layer) are in the installed folder, also for an update.
    createRequire(join(installedDir, name)),
    module,
    filename,
    dirname(filename),
  )
  module.loaded = true
  return module.exports
}

// What src/pack/entries.js and src/pack/updater.js use (globalThis.__lintelPack).
const pack = {
  appUrl: null,
  has: (name) => Object.hasOwn(open().entries, name),
  runEntry,
  /** A Worker thread on entry `name`. */
  startWorker: (name, options = {}) => new Worker(workerCode(name), { ...options, eval: true }),
  /** A process on entry `name` (`child_process.fork`). */
  fork: (name, args = [], options = {}) => {
    const env = { ...(options.env ?? process.env), LINTEL_PACK_ENTRY: name }
    // The executable runs its own loader, whatever the module path; Node only needs one.
    return fork(sea ? process.execPath : __filename, args, { ...options, env })
  },

  // --- For the updater ---
  get index() {
    return open()
  },
  get appDir() {
    return open() && appDir
  },
  installedDir,
  updatesDir,
  config,
  compareVersions,
  readState,
  writeState,
  /** Check the update feed's manifest signature (the addon's verifyManifest). */
  verifyManifest: (text, signature) => {
    open()
    return native.verifyManifest(text, signature)
  },
  /** Check a pack without opening it (the addon's packInspect). */
  inspect: (file, checkFiles) => {
    open()
    return JSON.parse(native.packInspect(file, installedDir, checkFiles))
  },
  /**
   * The running version works: a pending update becomes the current one. Old update folders go,
   * but the previous one stays.
   */
  confirm: () => {
    if (!updatesDir) return
    const state = readState()
    const version = open().appVersion
    if (state.pending?.version !== version) return
    const next = { current: version, previous: state.current }
    writeState(next)
    for (const name of readdirSync(updatesDir)) {
      if (name === 'state.json' || name === next.current || name === next.previous) continue
      rmSync(join(updatesDir, name), { recursive: true, force: true })
    }
  },
  /** Start the app again (a new process, with the same arguments); the caller then exits. */
  relaunch: (args) => {
    const argv = sea ? args : [__filename, ...args]
    spawn(process.execPath, argv, { detached: true, stdio: 'ignore' }).unref()
  },
}

exports.runEntry = runEntry
exports.pack = pack

if (require.main === module) {
  try {
    runEntry(process.env.LINTEL_PACK_ENTRY || open().main)
  } catch (error) {
    // A pack that fails its checks must not start: say why, without a stack.
    console.error(error.message)
    process.exit(1)
  }
}
