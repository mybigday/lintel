// Build an app on the native host as a packed app (docs/design.md §12): an app folder
// with app.pack (the V8 bytecode of every JS entry, signed), the loader, the addon, the assets and
// the native packages the code loads at run time. No JS source of the app goes into the folder.
// Optionally: the single executable (Node SEA, §12.9), the Linux AppImage and the update feed
// (§12.10).
//
// The app gives its identity (`product`) and its bundles (`bundle(outdir)`, packOptions in
// esbuild.mjs); everything else is the host's.
//
// Signing key: pack-key.mjs, which also writes its public key into the app's copy of the addon
// (the pack key slot, native/build.rs).
import * as esbuild from 'esbuild'
import { execFileSync } from 'node:child_process'
import { createHash, createPublicKey, sign, verify } from 'node:crypto'
import { createRequire } from 'node:module'
import {
  cpSync,
  closeSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  openSync,
  readdirSync,
  readFileSync,
  readSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join, relative, sep } from 'node:path'

import {
  hostDir,
  moduleEntryPoints,
  moduleSourceUrlPlugin,
  NATIVE_EXTERNALS,
  nodeBundleOptions,
  packOptions,
} from './esbuild.mjs'
import { bundleGstreamerMac, bundleGstreamerWindows } from './gstreamer-runtime.mjs'
import { dmgMacBundle, signMacBundle, zipMacBundle } from './mac-release.mjs'
import { resolveAddon } from '../src/addon-path.js'
import { loadPackKey, writeAddonKey } from './pack-key.mjs'

const require = createRequire(import.meta.url)

// --- Bytecode (§12.4), with this Node: the app must run on the same one ---

// The CommonJS wrapper that an entry's source is compiled in.
const WRAP_START = '(function (exports, require, module, __filename, __dirname) {'

const COMPILE = `
const v8 = require('node:v8'), vm = require('node:vm'), fs = require('node:fs')
v8.setFlagsFromString('--no-lazy')
v8.setFlagsFromString('--no-flush-bytecode')
const [file, out] = process.argv.slice(1)
const source = ${JSON.stringify(WRAP_START)} + fs.readFileSync(file, 'utf8') + '\\n})'
fs.writeFileSync(out, new vm.Script(source, { filename: file }).createCachedData())
process.stdout.write(String(source.length))
`

// The line lengths of an entry's wrapped source (as COMPILE wraps it; UTF-16 units, LEB128,
// base64). The loader puts the line breaks back into its placeholder source, so the stack traces
// of the bytecode give the bundle's lines and columns, and its source maps apply.
const lineLengths = (file) => {
  const source = WRAP_START + readFileSync(file, 'utf8') + '\n})'
  const bytes = []
  let start = 0
  for (let end = source.indexOf('\n'); end !== -1; end = source.indexOf('\n', start)) {
    let n = end - start
    while (n > 0x7f) {
      bytes.push((n & 0x7f) | 0x80)
      n = Math.floor(n / 0x80)
    }
    bytes.push(n)
    start = end + 1
  }
  return Buffer.from(bytes).toString('base64')
}

const walk = (dir) =>
  readdirSync(dir, { withFileTypes: true }).flatMap((d) =>
    d.isDirectory() ? walk(join(dir, d.name)) : [join(dir, d.name)],
  )
const isEntry = (file) => /\.(m?js|cjs)$/.test(file)
const sha256 = (data) => createHash('sha256').update(data).digest('hex')

// The last release's bytecode, by entry: { sourceSha256, node, data() }.
/**
 * The last release's app.pack from the update feed `feedUrl` (this platform's), as the updater
 * reads it: the manifest must carry the signature of the pack key (`publicKey`) and the pack
 * must match its size and SHA-256, because its bytecode goes into this release as it is. Null
 * when the feed has no release yet.
 */
export async function fetchPreviousPack(feedUrl, publicKey) {
  const dir = new URL(`${process.platform}-${process.arch}/`, `${feedUrl.replace(/\/?$/, '/')}`)
  const res = await fetch(new URL('latest.json', dir))
  if (res.status === 403 || res.status === 404) {
    console.log(`previous: no release in ${dir}`)
    return null
  }
  if (!res.ok) throw new Error(`previous: ${dir}latest.json: HTTP ${res.status}`)
  const { manifest, signature } = await res.json()
  const signed =
    typeof manifest === 'string' &&
    /^[0-9a-f]{128}$/i.test(String(signature)) &&
    verify(null, Buffer.from(manifest), publicKey, Buffer.from(String(signature), 'hex'))
  if (!signed) {
    throw new Error(`previous: the manifest signature in ${dir} does not match`)
  }
  const { version, pack } = JSON.parse(manifest)
  const packRes = await fetch(new URL(`${encodeURIComponent(version)}/app.pack`, dir))
  if (!packRes.ok) throw new Error(`previous: ${version}/app.pack: HTTP ${packRes.status}`)
  const data = Buffer.from(await packRes.arrayBuffer())
  if (data.length !== pack.size || sha256(data) !== pack.sha256) {
    throw new Error(`previous: ${version}/app.pack does not match its manifest`)
  }
  const file = join(mkdtempSync(join(tmpdir(), 'lintel-previous-')), 'app.pack')
  writeFileSync(file, data)
  console.log(`previous: ${version} (${data.length} bytes, checked)`)
  return file
}

const readPrevious = (path) => {
  if (!path) return {}
  const data = readFileSync(path)
  const length = data.readUInt32LE(8)
  const index = JSON.parse(data.subarray(12, 12 + length).toString())
  const blobs = 12 + length
  return Object.fromEntries(
    Object.entries(index.entries).map(([name, e]) => [
      name,
      {
        ...e,
        node: index.node,
        data: () => data.subarray(blobs + e.offset, blobs + e.offset + e.size),
      },
    ]),
  )
}

// --- Native packages the bundles load at run time, with their dependencies ---

// The files of a package that run: not the C/C++ sources, types and docs some native
// packages ship. Each file is hashed at every
// start (packOpen), so each one costs start time.
const RUNTIME_FILE = /\.(node|dylib|metallib|so|so\.[\d.]+|dll|lib|cat|bin|wasm|cjs|mjs|js|json)$/i
const isRuntimeFile = (path) => {
  // A cache folder (CACHEDIR.TAG: e.g. cargo's target/ in a workspace package) is never shipped.
  if (statSync(path).isDirectory()) return !existsSync(join(path, 'CACHEDIR.TAG'))
  if (RUNTIME_FILE.test(path)) return true
  // Native code without an extension (an ELF or Mach-O helper).
  const head = Buffer.alloc(4)
  const fd = openSync(path, 'r')
  try {
    readSync(fd, head, 0, 4, 0)
  } finally {
    closeSync(fd)
  }
  return isNative(head)
}

const copyPackages = (names, appDir, filter) => {
  const requireFromHost = createRequire(join(hostDir, 'package.json'))
  const packageDir = (name, from) => {
    try {
      return dirname(from.resolve(`${name}/package.json`))
    } catch {
      // "exports" without ./package.json: look in the node_modules folders.
      for (const base of from.resolve.paths(name) ?? []) {
        if (existsSync(join(base, name, 'package.json'))) return join(base, name)
      }
      return null
    }
  }
  const copied = new Set()
  const copy = (name, from) => {
    const dir = packageDir(name, from)
    if (!dir || copied.has(dir)) return
    copied.add(dir)
    cpSync(dir, join(appDir, 'node_modules', name), {
      recursive: true,
      dereference: true,
      filter: (path) => {
        const included = isRuntimeFile(path)
        if (!filter) return included
        const inPackage = relative(dir, path).split(sep).join('/')
        return filter({ path: inPackage, from: 'package', package: name, included })
      },
    })
    const pkg = JSON.parse(readFileSync(join(dir, 'package.json'), 'utf8'))
    const fromPkg = createRequire(join(dir, 'package.json'))
    for (const dep of [
      ...Object.keys(pkg.dependencies ?? {}),
      ...Object.keys(pkg.optionalDependencies ?? {}),
    ]) {
      copy(dep, fromPkg)
    }
  }
  for (const name of names) copy(name, requireFromHost)
  console.log(`native packages: ${names.join(', ')} (${copied.size} with dependencies)`)
}

// Native code by its header, not its name: codesign rewrites every Mach-O file of a bundle,
// with or without an extension.
const NATIVE_MAGIC = [
  [0x7f, 0x45, 0x4c, 0x46], // ELF
  [0xcf, 0xfa, 0xed, 0xfe], // Mach-O 64
  [0xce, 0xfa, 0xed, 0xfe], // Mach-O 32
  [0xca, 0xfe, 0xba, 0xbe], // Mach-O universal (also Java class files: checked by size only)
  [0x4d, 0x5a], // PE (MZ)
]
const isNative = (data) => NATIVE_MAGIC.some((m) => m.every((b, i) => data[i] === b))

// The native layer: the addon, the libraries next to it (lib/: our WPE build on Linux) and the
// packages it loads. An update keeps it (it stays in the installed app folder, under the OS
// code signing); a new one needs a full install.
const isBase = (name) =>
  name === 'lintel.node' ||
  name.startsWith('lib/') ||
  name.startsWith('node_modules/') ||
  // The GStreamer runtime of a Windows release (gstreamer-runtime.mjs).
  name.startsWith('gstreamer-1.0/') ||
  name.startsWith('gio/') ||
  (!name.includes('/') && name.toLowerCase().endsWith('.dll'))

/**
 * @param {object} options
 * @param {string} options.outDir The output folder (emptied).
 * @param {(outdir: string) => Promise<void>} options.bundle Builds the app's entries into
 *   `outdir` with packOptions (CommonJS, `lintel-app:///` assets).
 * @param {string} options.main The entry the loader runs on the main thread (e.g. 'boot.mjs').
 * @param {object} options.product The app's identity: `name` (product name), `exeName`,
 *   `bundleId`, `icon` (a PNG, 1024 px), `wmClass`, `artifactName` (AppImage file name without
 *   the extension), `updates` (the update folder under the home folder), `feed` (the update
 *   feed URL), `plist` (more macOS Info.plist entries).
 * @param {string} options.version The app version.
 * @param {boolean} [options.sea] The single executable.
 * @param {boolean} [options.nodeCliInspect] With `sea`, as Electron's fuse of this name: whether
 *   the SIGUSR1 signal starts Node's inspector in the running app (a debugger port on
 *   127.0.0.1, which runs any code in the app). Default true, as in Electron and Node; most
 *   apps can set it to false for a release. The `--inspect` options never apply in the
 *   executable, with either value.
 * @param {boolean} [options.osSigned] The release signs the native binaries after this build.
 * @param {boolean} [options.appImage] Linux, with `sea`.
 * @param {boolean} [options.nsis] Windows, with `sea`: the NSIS installer (`product.packageName`
 *   names the install folder; with the `bundleId` of an earlier Electron build, it replaces that install;
 *   `product.nsisArtifactName` is its file name, with electron-builder's macros).
 * @param {(file: string) => void | Promise<void>} [options.signInstaller] Signs the installer
 *   (NSIS) in place, before the feed takes its hash.
 * @param {boolean | MacOptions} [options.mac] macOS, with `sea`: sign the bundle with the
 *   release identity and notarize it (mac-release.mjs), then the zip (the update installer) and
 *   the disk image, named by `product.macArtifactName` (`${arch}`, `${ext}`).
 * @param {string} [options.previous] The last release's app.pack, for its bytecode; 'feed': the
 *   one in `product.feed`, checked as the updater checks it.
 * @param {string} [options.feed] Write the update feed into this folder.
 * @param {string} [options.installer] The full installer for the feed ('appimage', 'nsis' or
 *   'zip': the one this build made).
 * @param {string[]} [options.externals] More packages that stay outside the bundles.
 * @param {(file: PackFile) => boolean} [options.filter] Whether a file goes into the app: a
 *   bundle output (a pack entry or an asset) or a file of a copied package. Return `included`
 *   to keep Lintel's choice. Every file of the app folder is in the pack's index, so a file
 *   that is not wanted must stay out of the folder (or be deleted in `afterAppFolder`).
 * @param {PackHooks} [options.hooks] Calls at each stage of the build, as electron-builder's.
 * @param {boolean} [options.crashReports] The app writes crash reports (`crashReporter` of
 *   `react-native-lintel/app`): the single executable starts Node with
 *   `--disable-wasm-trap-handler`.
 * @param {object} [options.modules] The app's own module folders (moduleSourceUrlPlugin):
 *   `roots` (name → folder) and `workers` (the worker files in them, each a pack entry).
 */
/**
 * How the macOS release is signed (buildPack's `mac`), as electron-builder's `mac` settings.
 *
 * @typedef {object} MacOptions
 * @property {string | object | ((defaults: object, context: { file: string, bundleDir: string })
 *   => object | string)} [entitlements] Default: `defaultEntitlements` of mac-release.mjs (JIT
 *   and unsigned executable memory, for V8; library validation stays on). The path of a plist
 *   takes their place; an object goes over them (`false` takes one away); a function is called
 *   for each signed file with a copy of them, and gives that file's entitlements (an object, or
 *   the path of a plist). `product.entitlements` (a path) is the older name of the same.
 * @property {boolean} [hardenedRuntime] Default true.
 * @property {(file: string, defaults: object) => object} [optionsForFile] The
 *   `@electron/osx-sign` options of one file, in place of Lintel's `defaults`.
 */
/**
 * A file that can go into the app (buildPack's `filter`).
 *
 * @typedef {object} PackFile
 * @property {string} path With `/`: in the bundle output (`from: 'bundle'`), or in the package
 *   (`from: 'package'`; a folder too: false leaves out all of it).
 * @property {'bundle' | 'package'} from
 * @property {string} [package] The package's name, for `from: 'package'`.
 * @property {boolean} included Lintel's choice: true for bundle outputs; for a package, its
 *   files that run (binaries, JS, JSON, files with a native header), not its sources and docs.
 */

/**
 * The hooks of buildPack. Each one gets the context `{ platform, arch, version, product, outDir,
 * appDir }` and the fields of its stage, and may be async; an error stops the build.
 *
 * @typedef {object} PackHooks
 * @property {(context: object & { buildDir: string }) => unknown} [afterBundle] The app's bundles
 *   and module entries are in `buildDir` (a scratch folder), before they are compiled to
 *   bytecode and their assets are copied into the app folder.
 * @property {(context: object) => unknown} [afterAppFolder] The app folder has all its files
 *   (assets, copied packages, the addon, the GStreamer runtime), before they are indexed and
 *   signed (app.pack) and put into the executable and installers: the app can add, change or
 *   delete files there (for example a native package's builds for other systems). As
 *   electron-builder's `afterPack`.
 * @property {(context: object & { exePath: string }) => unknown} [afterExecutable] With `sea`:
 *   the single executable is made, before the release signs it and the installers take it.
 * @property {(context: object & { bundleDir: string }) => unknown} [afterSign] With `mac`: the
 *   bundle is signed and notarized, before the zip and the disk image.
 * @property {(context: object & { path: string, kind: 'appimage' | 'nsis' | 'zip' | 'dmg' }) =>
 *   unknown} [afterArtifact] Each installer or archive, after `signInstaller`, before the feed
 *   takes its hash.
 * @property {(context: object & { result: object }) => unknown} [afterAll] At the end, with the
 *   feed written: `result` is what buildPack returns.
 */
export async function buildPack({
  outDir,
  bundle,
  main,
  product,
  version,
  sea = false,
  osSigned = sea && process.platform === 'darwin',
  nodeCliInspect = true,
  appImage: withAppImage = false,
  nsis: withNsis = false,
  signInstaller,
  mac: withMac = false,
  previous: previousPack,
  feed,
  installer,
  externals: appExternals = [],
  filter,
  hooks = {},
  crashReports = false,
  modules = {},
}) {
  const bundleDir = join(outDir, `${product.name}.app`)
  // The places boot.cjs looks for the app folder.
  const exePath = !sea
    ? null
    : process.platform === 'darwin'
      ? join(bundleDir, 'Contents/MacOS', product.exeName)
      : join(outDir, process.platform === 'win32' ? `${product.exeName}.exe` : product.exeName)
  const appDir = !sea
    ? outDir
    : process.platform === 'darwin'
      ? join(bundleDir, 'Contents/Resources/app')
      : join(outDir, 'resources/app')
  // The hooks' context (PackHooks)
  const hook = (name, more) =>
    hooks[name]?.({
      platform: process.platform,
      arch: process.arch,
      version,
      product,
      outDir,
      appDir,
      ...more,
    })
  const addonPath = resolveAddon()
  // The loader's settings (§12.10): in the executable (signed), or next to boot.cjs.
  const bootConfig = { appVersion: version, updates: product.updates, feed: product.feed }

  // The app's copy of the addon, with the key that signs this pack in its slot. The addon is not
  // loaded here, so a build machine needs none of its libraries.
  const key = loadPackKey()
  const keyedAddon = join(mkdtempSync(join(tmpdir(), 'lintel-addon-')), 'lintel.node')
  writeAddonKey(addonPath, keyedAddon, key.publicHex, { dev: key.dev })

  // --- Bundles (CommonJS, into a scratch folder: their source never reaches the app folder) ---

  rmSync(outDir, { recursive: true, force: true })
  mkdirSync(appDir, { recursive: true })
  const buildDir = mkdtempSync(join(tmpdir(), 'lintel-pack-'))

  await bundle(buildDir)
  await esbuild.build({
    ...nodeBundleOptions(buildDir),
    entryPoints: moduleEntryPoints(modules),
    outExtension: { '.js': '.js' },
    external: [...NATIVE_EXTERNALS, ...appExternals],
    plugins: [moduleSourceUrlPlugin({ pack: true, roots: modules.roots })],
    ...packOptions(buildDir),
  })
  await hook('afterBundle', { buildDir })

  // 'feed': the last release in this channel's feed (product.feed).
  const previous = readPrevious(
    previousPack === 'feed' ? await fetchPreviousPack(product.feed, createPublicKey(key.privateKey)) : previousPack,
  )
  const entries = {}
  const blobs = []
  let offset = 0
  for (const file of walk(buildDir)) {
    const name = relative(buildDir, file).split(sep).join('/')
    if (filter && !filter({ path: name, from: 'bundle', included: true })) continue
    if (!isEntry(file)) {
      // Assets: next to the pack, at the place their lintel-app:/// URIs name.
      mkdirSync(dirname(join(appDir, name)), { recursive: true })
      cpSync(file, join(appDir, name))
      continue
    }
    const sourceSha256 = sha256(readFileSync(file))
    const before = previous[name]
    const reuse = before?.sourceSha256 === sourceSha256 && before.node === process.versions.node
    const cache = `${file}.cache`
    const t0 = performance.now()
    const sourceLength = reuse
      ? before.sourceLength
      : Number(execFileSync(process.execPath, ['-e', COMPILE, file, cache]))
    const data = reuse ? before.data() : readFileSync(cache)
    entries[name] = {
      offset,
      size: data.length,
      sourceLength,
      lines: lineLengths(file),
      sha256: sha256(data),
      sourceSha256,
    }
    blobs.push(data)
    offset += data.length
    const how = reuse ? 'from --previous' : `${Math.round(performance.now() - t0)} ms`
    console.log(`bytecode ${name}: ${(data.length / 1e6).toFixed(1)} MB (${how})`)
  }

  // Other `require("x")` left in the bundles are optional loads in try/catch.
  copyPackages(
    [...NATIVE_EXTERNALS, ...appExternals].filter((n) => !n.includes('*')),
    appDir,
    filter,
  )

  const bootPath = join(hostDir, 'src/pack/boot.cjs')
  const bootConfigPath = join(buildDir, 'boot.json')
  writeFileSync(bootConfigPath, JSON.stringify(bootConfig))
  // In the executable, the loader is not a file of the app folder.
  if (!sea) {
    cpSync(bootPath, join(appDir, 'boot.cjs'))
    cpSync(bootConfigPath, join(appDir, 'boot.json'))
  }
  cpSync(keyedAddon, join(appDir, 'lintel.node'))
  // Our WPE build, which the addon loads from lib/ next to it (scripts/build-native.mjs or
  // the prebuilt Linux package puts it there; src/webview/wpe.rs).
  const addonLibs = join(dirname(addonPath), 'lib')
  if (existsSync(addonLibs)) cpSync(addonLibs, join(appDir, 'lib'), { recursive: true })
  // Windows and macOS: the GStreamer runtime, which users do not have (the single executable is
  // what a release ships; a build for `node boot.cjs` runs on the build machine's GStreamer).
  if (sea && process.platform === 'win32') bundleGstreamerWindows(appDir)
  if (sea && process.platform === 'darwin') bundleGstreamerMac(bundleDir, appDir)
  await hook('afterAppFolder')

  // --- The pack: index, blobs, signature over their SHA-256 (§12.3) ---

  const files = {}
  for (const file of walk(appDir)) {
    const name = relative(appDir, file).split(sep).join('/')
    const data = readFileSync(file)
    files[name] = {
      size: statSync(file).size,
      sha256: sha256(data),
      ...(isNative(data) && { native: true }),
      ...(isBase(name) && { base: true }),
    }
  }
  // One id for the native layer: an update needs the same one (and the same Node).
  const baseId = sha256(
    Object.keys(files)
      .filter(isBase)
      .sort()
      .map((n) => `${n} ${files[n].size} ${files[n].sha256}\n`)
      .join(''),
  )
  const index = Buffer.from(
    JSON.stringify({
      version: 1,
      appVersion: version,
      node: process.versions.node,
      main,
      binaries: osSigned ? 'os-signed' : 'size',
      base: baseId,
      entries,
      files,
    }),
  )
  const header = Buffer.alloc(12)
  header.write('BRKPACK1', 0, 'latin1')
  header.writeUInt32LE(index.length, 8)
  const body = Buffer.concat([header, index, ...blobs])
  const signature = sign(null, createHash('sha256').update(body).digest(), key.privateKey)
  writeFileSync(join(appDir, 'app.pack'), Buffer.concat([body, signature, Buffer.from('BRKSIG01')]))
  console.log(
    `app.pack: ${Object.keys(entries).length} entries, ${Object.keys(files).length} files, ` +
      `${(body.length / 1e6).toFixed(1)} MB → ${appDir}`,
  )

  if (sea) {
    await buildExecutable({
      buildDir,
      exePath,
      bootPath,
      bootConfigPath,
      nodeCliInspect,
      crashReports,
    })
    if (process.platform === 'darwin') {
      writeFileSync(join(bundleDir, 'Contents/Info.plist'), infoPlist(product, version))
    }
    // An ad-hoc signature, so that the build runs on this Mac; the release signs it for real.
    if (process.platform === 'darwin') execFileSync('codesign', ['--sign', '-', exePath])
    console.log(`executable: ${exePath}${osSigned ? ' (binaries: os-signed)' : ''}`)
    await hook('afterExecutable', { exePath })
  }

  let appImage = null
  if (withAppImage) {
    if (!sea) throw new Error('appImage needs sea')
    appImage = buildAppImage({ outDir, buildDir, product, version })
    await hook('afterArtifact', { path: appImage, kind: 'appimage' })
  }
  let nsis = null
  if (withNsis) {
    if (!sea) throw new Error('nsis needs sea')
    nsis = await buildNsis({ outDir, buildDir, product, version })
    if (signInstaller) await signInstaller(nsis)
    await hook('afterArtifact', { path: nsis, kind: 'nsis' })
  }
  let macZip = null
  let dmg = null
  if (withMac) {
    if (!sea || process.platform !== 'darwin') throw new Error('mac needs sea, on macOS')
    const macOptions = withMac === true ? {} : withMac
    await signMacBundle({
      bundleDir,
      ...macOptions,
      entitlements: macOptions.entitlements ?? product.entitlements,
    })
    await hook('afterSign', { bundleDir })
    const artifact = (ext) =>
      join(
        dirname(outDir),
        product.macArtifactName.replace('${arch}', process.arch).replace('${ext}', ext),
      )
    macZip = zipMacBundle(bundleDir, artifact('zip'))
    dmg = dmgMacBundle(bundleDir, artifact('dmg'), product.name)
    await hook('afterArtifact', { path: macZip, kind: 'zip' })
    await hook('afterArtifact', { path: dmg, kind: 'dmg' })
    console.log(`macOS: ${macZip}, ${dmg}`)
  }
  rmSync(buildDir, { recursive: true, force: true })

  if (feed) {
    if (installer === 'appimage' && !appImage) throw new Error('installer=appimage needs appImage')
    if (installer === 'nsis' && !nsis) throw new Error('installer=nsis needs nsis')
    if (installer === 'zip' && !macZip) throw new Error('installer=zip needs mac')
    const installerPath = { appimage: appImage, nsis, zip: macZip }[installer] ?? installer
    writeFeed({ feed, appDir, files, baseId, version, installer: installerPath, key })
  }
  const result = { appDir, exePath, appImage, nsis, macZip, dmg }
  await hook('afterAll', { result })
  return result
}

// --- The single executable (§12.9): this Node with boot.cjs as its main script ---

async function buildExecutable({
  buildDir,
  exePath,
  bootPath,
  bootConfigPath,
  nodeCliInspect,
  crashReports,
}) {
  const seaConfig = join(buildDir, 'sea.json')
  const blob = join(buildDir, 'sea.blob')
  writeFileSync(
    seaConfig,
    JSON.stringify({
      main: bootPath,
      output: blob,
      disableExperimentalSEAWarning: true,
      // Worker threads load the loader from here (they have no main script).
      assets: { 'boot.cjs': bootPath, 'boot.json': bootConfigPath },
      // NODE_OPTIONS and Node's command-line options do not apply: they could load code
      // (--require, --import) or change the V8 flags before the loader runs.
      execArgvExtension: 'none',
      execArgv: [
        // Node starts its inspector on SIGUSR1 unless it is told not to (nodeCliInspect).
        ...(nodeCliInspect ? [] : ['--disable-sigusr1']),
        // With crash reports, V8 checks WebAssembly bounds in the code: else the crash handler
        // would take its out-of-bounds traps (memory faults) for crashes (src/crash-reporter.js).
        ...(crashReports ? ['--disable-wasm-trap-handler'] : []),
      ],
    }),
  )
  execFileSync(process.execPath, ['--experimental-sea-config', seaConfig], { stdio: 'inherit' })
  mkdirSync(dirname(exePath), { recursive: true })
  cpSync(process.execPath, exePath)
  // Node's own signature breaks with the injection; the release signs again.
  if (process.platform === 'darwin') execFileSync('codesign', ['--remove-signature', exePath])
  if (process.platform === 'win32') {
    // The release signs the installer (sign-windows-release.js); without signtool, the
    // executable keeps a broken signature.
    try {
      execFileSync('signtool', ['remove', '/s', exePath])
    } catch {
      console.warn('signtool not found: the executable keeps the broken signature of node.exe')
    }
  }
  const { inject } = require('postject')
  await inject(exePath, 'NODE_SEA_BLOB', readFileSync(blob), {
    sentinelFuse: 'NODE_SEA_FUSE_fce680ab2cc467b6e072b8b5df1996b2',
    machoSegmentName: process.platform === 'darwin' ? 'NODE_SEA' : undefined,
  })
}

// --- The AppImage (Linux): what the release ships, and the installer of a full update ---

function buildAppImage({ outDir, buildDir, product, version }) {
  if (process.platform !== 'linux') throw new Error('appImage: Linux only')
  const arch = process.arch === 'arm64' ? 'arm64' : 'x64'
  const artifact = join(dirname(outDir), `${product.artifactName(arch)}.AppImage`)
  const stage = join(buildDir, 'appimage-stage')
  mkdirSync(stage, { recursive: true })
  const desktopEntry = [
    '[Desktop Entry]',
    `Name=${product.name}`,
    'Exec=AppRun %U',
    'Terminal=false',
    'Type=Application',
    `Icon=${product.exeName}`,
    `StartupWMClass=${product.wmClass}`,
    `X-AppImage-Version=${version}`,
    'Categories=Utility;',
    '',
  ].join('\n')
  const configuration = {
    productName: product.name,
    productFilename: product.exeName,
    executableName: product.exeName,
    desktopEntry,
    icons: [{ file: product.icon, size: 1024 }],
  }
  // electron-builder's app-builder: it fetches and checks its own tools.
  const { appBuilderPath } = require('app-builder-bin')
  execFileSync(
    appBuilderPath,
    [
      'appimage',
      `--app=${outDir}`,
      `--stage=${stage}`,
      `--output=${artifact}`,
      `--arch=${arch}`,
      `--configuration=${JSON.stringify(configuration)}`,
    ],
    { stdio: ['ignore', 'ignore', 'inherit'] },
  )
  console.log(`AppImage: ${artifact}`)
  return artifact
}

// --- The NSIS installer (Windows): what the release ships, and the installer of a full update ---

/*
 * electron-builder's NSIS target on the executable's folder (`prepackaged`): the installer
 * electron-updater runs for Electron apps, with the same per-user, one-click defaults. The uninstall
 * key comes from `appId` and the install folder (`%LOCALAPPDATA%\Programs\<packageName>`) from
 * the package name, so with an earlier Electron build's identity it runs the old uninstaller first and
 * takes its place. electron-builder only packs here: it does not touch or sign the executable
 * (the release signs the installer). Building on Linux or macOS needs Wine for the uninstaller.
 */
async function buildNsis({ outDir, buildDir, product, version }) {
  const { build, Platform, Arch } = require('electron-builder')
  const arch = process.arch === 'arm64' ? 'arm64' : 'x64'
  // electron-builder reads the name, version and author from a project folder's package.json.
  const projectDir = join(buildDir, 'nsis-project')
  mkdirSync(projectDir, { recursive: true })
  writeFileSync(
    join(projectDir, 'package.json'),
    JSON.stringify({
      name: product.packageName,
      productName: product.name,
      version,
      description: product.name,
      author: product.author ?? product.name,
    }),
  )
  const [artifact] = await build({
    projectDir,
    prepackaged: outDir,
    targets: Platform.WINDOWS.createTarget('nsis', Arch[arch]),
    publish: 'never',
    config: {
      appId: product.bundleId,
      productName: product.name,
      executableName: product.exeName,
      // It asks for one, as for any app; nothing of Electron is packed.
      electronVersion: '39.0.0',
      directories: { output: join(dirname(outDir), 'nsis') },
      // electron-builder's macros (`${arch}`, `${ext}`): not a template literal.
      artifactName: product.nsisArtifactName ?? '${productName} Setup ${version}.${ext}',
      win: { icon: product.icon, signAndEditExecutable: false },
      // No elevate.exe: it is for per-machine installs, and it would be written into outDir.
      nsis: { oneClick: true, perMachine: false, packElevateHelper: false },
    },
  }).then((files) => files.filter((f) => f.endsWith('.exe')))
  if (!artifact) throw new Error('nsis: electron-builder made no installer')
  console.log(`NSIS installer: ${artifact}`)
  return artifact
}

// --- The update feed (§12.10), per platform ---

function writeFeed({ feed, appDir, files, baseId, version, installer, key }) {
  const feedDir = join(feed, `${process.platform}-${process.arch}`)
  const dir = join(feedDir, version)
  rmSync(dir, { recursive: true, force: true })
  mkdirSync(dir, { recursive: true })
  cpSync(join(appDir, 'app.pack'), join(dir, 'app.pack'))
  for (const name of Object.keys(files).filter((n) => !isBase(n))) {
    mkdirSync(dirname(join(dir, name)), { recursive: true })
    cpSync(join(appDir, name), join(dir, name))
  }
  const fileInfo = (file) => {
    const data = readFileSync(file)
    return { size: data.length, sha256: sha256(data) }
  }
  const manifest = {
    version,
    node: process.versions.node,
    base: baseId,
    pack: fileInfo(join(dir, 'app.pack')),
  }
  if (installer) {
    const name = installer.split(/[\\/]/).pop()
    cpSync(installer, join(dir, name))
    manifest.installer = { file: name, ...fileInfo(installer) }
  }
  // Signed as text: the updater checks these bytes, then parses them.
  const text = JSON.stringify(manifest)
  const signature = sign(null, Buffer.from(text), key.privateKey).toString('hex')
  writeFileSync(
    join(feedDir, 'latest.json'),
    JSON.stringify({ manifest: text, signature }, null, 2),
  )
  console.log(`feed: ${dir} (latest.json → ${version})`)
}

function infoPlist(product, version) {
  const extra = Object.entries(product.plist ?? {})
    .map(([k, v]) => `    <key>${k}</key><string>${v}</string>\n`)
    .join('')
  return `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
  <dict>
    <key>CFBundleExecutable</key><string>${product.exeName}</string>
    <key>CFBundleIdentifier</key><string>${product.bundleId}</string>
    <key>CFBundleName</key><string>${product.name}</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>${version}</string>
${extra}  </dict>
</plist>
`
}
