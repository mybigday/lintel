// The GStreamer runtime a Windows or macOS release carries (design.md §12.9): users do not have
// GStreamer, and the addon links it. Linux uses the system's (the AppImage needs the
// distribution's packages). The source is GStreamer's official build (the MSVC MSI on Windows,
// the framework on macOS), whose libraries can be moved.
//
// - The plugins the host uses go to a gstreamer-1.0/ folder; the addon points GStreamer there
//   and only there (src/os.rs gst_init). A plugin the installed GStreamer lacks is left out with
//   a warning.
// - Of the libraries, only what the addon and those plugins import, found by reading each
//   file's import table (PE on Windows, Mach-O load commands on macOS).
// - libsoup, which the soup plugin opens by name at run time (so no import table names it).
// - GIO's TLS module (HTTPS sources), in gio/modules/ next to the plugin folder: GIO looks for it
//   in the build machine's prefix unless told (gst_init sets GIO_MODULE_DIR).
//
// Windows: the libraries next to the addon (Node loads it with LOAD_WITH_ALTERED_SEARCH_PATH, so
// Windows finds them there; gst_init adds that folder for the plugins' own), the plugins in
// gstreamer-1.0/ beside them. The Visual C++ runtime, when GStreamer's bin/ lacks it, comes from
// System32 (an app-local copy, as Microsoft allows for these files).
//
// macOS: codesign takes each folder in Contents/Frameworks and Contents/PlugIns for a bundle, so
// the libraries go flat in Contents/Frameworks, and the plugins and the TLS module under
// Contents/Resources (where Electron apps keep their native modules too), each given an rpath to
// Contents/Frameworks; the addon finds them by its own rpath (native/build.rs). No plugin scanner (an executable needs a bundle place too):
// GStreamer reads the plugins in the process, as on Windows. The framework is universal: each
// file is cut down to the build's architecture, which breaks its signature, so it is signed
// again ad hoc (a release's signing then signs everything in the bundle with its own identity).
import { execFileSync } from 'node:child_process'
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, statSync } from 'node:fs'
import { basename, dirname, join } from 'node:path'

/** The plugins, by what uses them. */
const PLUGINS = [
  // Playback (Video, VideoStreaming, Sound): playbin, decodebin, appsink, conversion, volume.
  ...['coreelements', 'app', 'playback', 'typefindfunctions', 'videoconvertscale', 'videorate'],
  ...['audioconvert', 'audioresample', 'audiorate', 'volume', 'autodetect', 'audiofx'],
  ...['rawparse', 'gio', 'deinterlace', 'videofilter', 'overlaycomposition'],
  // Containers and parsers.
  ...['isomp4', 'matroska', 'audioparsers', 'videoparsersbad', 'id3demux', 'apetag', 'wavparse'],
  ...['flv', 'avi', 'ogg', 'mpegtsdemux', 'mpegpsdemux', 'multipart', 'codectimestamper'],
  // Decoders: FFmpeg's and others.
  ...['libav', 'opus', 'vorbis', 'theora', 'vpx', 'openh264', 'dav1d', 'jpeg', 'png'],
  // Network sources: HTTP, HLS and DASH, RTSP, RTP, UDP and TCP.
  ...['soup', 'adaptivedemux2', 'rtsp', 'rtp', 'rtpmanager', 'udp', 'tcp'],
  // WebRTC.
  ...['webrtc', 'dtls', 'srtp', 'sctp', 'nice', 'webrtcdsp'],
  ...['audiotestsrc', 'videotestsrc'],
]
const OS_PLUGINS = {
  // Hardware decoders (D3D11, D3D12, Media Foundation), audio out and in, cameras.
  win32: ['d3d11', 'd3d12', 'mediafoundation', 'wasapi', 'wasapi2', 'directsound', 'winks'],
  // VideoToolbox decoders and AVFoundation cameras, Core Audio.
  darwin: ['applemedia', 'osxaudio'],
}

// --- Import tables ---

/** The DLL names a PE file imports (normal and delay-loaded), lower case. */
export function peImports(file) {
  const b = readFileSync(file)
  const pe = b.readUInt32LE(0x3c)
  if (b.toString('latin1', pe, pe + 4) !== 'PE\0\0') throw new Error(`${file}: not a PE file`)
  const sections = b.readUInt16LE(pe + 6)
  const optSize = b.readUInt16LE(pe + 20)
  const opt = pe + 24
  const dirs = opt + (b.readUInt16LE(opt) === 0x20b ? 112 : 96)
  const table = opt + optSize
  const offset = (rva) => {
    for (let i = 0; i < sections; i++) {
      const s = table + i * 40
      const va = b.readUInt32LE(s + 12)
      const size = Math.max(b.readUInt32LE(s + 8), b.readUInt32LE(s + 16))
      if (rva >= va && rva < va + size) return rva - va + b.readUInt32LE(s + 20)
    }
    return null
  }
  const cstring = (rva) => {
    const at = offset(rva)
    return at == null ? null : b.toString('latin1', at, b.indexOf(0, at))
  }
  const names = new Set()
  // [directory index, descriptor size, place of the name's RVA in a descriptor]
  for (const [index, size, nameAt] of [
    [1, 20, 12],
    [13, 32, 4],
  ]) {
    let at = offset(b.readUInt32LE(dirs + index * 8))
    if (!b.readUInt32LE(dirs + index * 8) || at == null) continue
    for (; ; at += size) {
      const nameRva = b.readUInt32LE(at + nameAt)
      if (!nameRva) break
      const name = cstring(nameRva)
      if (name) names.add(name.toLowerCase())
    }
  }
  return [...names]
}

/** The `@rpath/` libraries a Mach-O file (thin or universal) loads, by file name. */
export function machoRpathImports(file) {
  const out = execFileSync(process.env.OTOOL ?? 'otool', ['-L', file], { encoding: 'utf8' })
  return [...new Set([...out.matchAll(/^\s+@rpath\/(\S+)/gm)].map((m) => m[1]))]
}

// --- The runtime ---

/**
 * Copy the plugins to `pluginDir` and the libraries they and `roots` need to `libDir`.
 * Returns the number of plugins and the copied library paths.
 */
function copyRuntime(options) {
  const { os, pluginSrc, pluginFile, pluginDir, roots, imports, libraryFor, libDir } = options
  mkdirSync(pluginDir, { recursive: true })
  mkdirSync(libDir, { recursive: true })
  const queue = [...roots]
  const opened = options.opened.map((name) => ({ name, from: libraryFor(name) }))
  for (const { name, from } of opened) {
    if (!from || !existsSync(from)) console.warn(`GStreamer: ${name} not installed`)
  }
  const missing = []
  const plugins = [...PLUGINS, ...OS_PLUGINS[os]]
  for (const name of plugins) {
    const file = join(pluginSrc, pluginFile(name))
    if (!existsSync(file)) {
      missing.push(name)
      continue
    }
    copyFileSync(file, join(pluginDir, basename(file)))
    queue.push(join(pluginDir, basename(file)))
  }
  if (missing.length) console.warn(`GStreamer plugins not installed: ${missing.join(', ')}`)

  const copied = new Map()
  const next = () => {
    const file = queue.pop()
    return file ? imports(file) : opened.splice(0).map((o) => o.name)
  }
  while (queue.length || opened.length) {
    for (const name of next()) {
      const key = name.toLowerCase()
      if (copied.has(key)) continue
      const from = libraryFor(name)
      if (!from || !existsSync(from)) continue // a system library
      const to = join(libDir, basename(from))
      copied.set(key, to)
      copyFileSync(from, to)
      queue.push(to)
    }
  }
  return { plugins: plugins.length - missing.length, libraries: [...copied.values()] }
}

/** Copy GIO's TLS module into `<parent of pluginDir>/gio/modules`, with what it needs. */
function copyTlsModule(fromDir, pluginDir, fileName) {
  const from = join(fromDir, fileName)
  if (!existsSync(from)) {
    console.warn(`GIO TLS module not installed (${from}): HTTPS sources will not work`)
    return null
  }
  const to = join(dirname(pluginDir), 'gio', 'modules', fileName)
  mkdirSync(dirname(to), { recursive: true })
  copyFileSync(from, to)
  return to
}

const sizeOf = (files) => files.map((f) => statSync(f).size).reduce((a, b) => a + b, 0)
const report = (root, { plugins, libraries }, files) =>
  console.log(
    `GStreamer ${root}: ${plugins} plugins, ${libraries.length} libraries, ` +
      `${(sizeOf(files) / 1e6).toFixed(0)} MB`,
  )

// pkg-config escapes a space in a variable with a backslash ("C:/Program\\ Files/..."); its paths
// use '/' on Windows too, so every backslash is an escape.
const pkgConfigPrefix = () =>
  execFileSync('pkg-config', ['--variable=prefix', 'gstreamer-1.0'], { encoding: 'utf8' })
    .trim()
    .replace(/\\(.)/g, '$1')

const VC_RUNTIME = /^(vcruntime140(_1)?|msvcp140(_\d+)?|concrt140)\.dll$/

/** Windows: into `appDir` (next to its lintel.node). */
export function bundleGstreamerWindows(appDir) {
  const fromEnv = process.env.GSTREAMER_1_0_ROOT_MSVC_X86_64
  const root = fromEnv && existsSync(fromEnv) ? fromEnv : pkgConfigPrefix().replaceAll('/', '\\')
  const bin = join(root, 'bin')
  const system32 = join(process.env.SystemRoot ?? 'C:\\Windows', 'System32')
  const binDlls = new Map(
    readdirSync(bin)
      .filter((n) => n.toLowerCase().endsWith('.dll'))
      .map((n) => [n.toLowerCase(), join(bin, n)]),
  )
  const pluginDir = join(appDir, 'gstreamer-1.0')
  const tls = copyTlsModule(join(root, 'lib', 'gio', 'modules'), pluginDir, 'gioopenssl.dll')
  const result = copyRuntime({
    os: 'win32',
    pluginSrc: join(root, 'lib', 'gstreamer-1.0'),
    pluginFile: (name) => `gst${name}.dll`,
    pluginDir,
    roots: [join(appDir, 'lintel.node'), ...(tls ? [tls] : [])],
    imports: peImports,
    opened: readdirSync(bin).filter((n) => /^(lib)?soup-3\.0-0\.dll$/i.test(n)),
    libraryFor: (dll) => binDlls.get(dll) ?? (VC_RUNTIME.test(dll) ? join(system32, dll) : null),
    libDir: appDir,
  })
  const files = readdirSync(pluginDir).map((n) => join(pluginDir, n))
  report(root, result, [...files, ...result.libraries, ...(tls ? [tls] : [])])
}

/**
 * macOS: the libraries in `<bundle>/Contents/Frameworks`, the plugins in
 * `Contents/Resources/gstreamer-1.0` and the TLS module in `Contents/Resources/gio/modules`, for the
 * addon in `appDir`.
 */
export function bundleGstreamerMac(bundleDir, appDir) {
  const root =
    process.env.GSTREAMER_FRAMEWORK ??
    (existsSync('/Library/Frameworks/GStreamer.framework/Versions/1.0')
      ? '/Library/Frameworks/GStreamer.framework/Versions/1.0'
      : pkgConfigPrefix())
  const lib = join(root, 'lib')
  const libDir = join(bundleDir, 'Contents', 'Frameworks')
  const pluginDir = join(bundleDir, 'Contents', 'Resources', 'gstreamer-1.0')
  const tls = copyTlsModule(join(lib, 'gio', 'modules'), pluginDir, 'libgioopenssl.so')
  const result = copyRuntime({
    os: 'darwin',
    pluginSrc: join(lib, 'gstreamer-1.0'),
    pluginFile: (name) => `libgst${name}.dylib`,
    pluginDir,
    roots: [join(appDir, 'lintel.node'), ...(tls ? [tls] : [])],
    imports: machoRpathImports,
    opened: ['libsoup-3.0.0.dylib'],
    libraryFor: (name) => join(lib, name),
    libDir,
  })
  const plugins = readdirSync(pluginDir).map((n) => join(pluginDir, n))
  // Where each file finds the libraries now (the framework's own rpaths point at its lib/).
  const rpaths = [
    ...result.libraries.map((f) => [f, '@loader_path']),
    ...plugins.map((f) => [f, '@loader_path/../../Frameworks']),
    ...(tls ? [[tls, '@loader_path/../../../Frameworks']] : []),
  ]
  if (process.platform === 'darwin') {
    const arch = { arm64: 'arm64', x64: 'x86_64' }[process.arch]
    for (const [file, rpath] of rpaths) {
      const archs = execFileSync('lipo', ['-archs', file], { encoding: 'utf8' }).trim().split(' ')
      if (archs.length > 1) execFileSync('lipo', ['-thin', arch, file, '-output', file])
      execFileSync('install_name_tool', ['-add_rpath', rpath, file], { stdio: 'ignore' })
      execFileSync('codesign', ['--force', '--sign', '-', file])
    }
  }
  report(
    root,
    result,
    rpaths.map(([f]) => f),
  )
}
