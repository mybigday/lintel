// Build the Rust addon and copy it to native/lintel.node.
// Usage: node scripts/build-native.mjs [--prebuilt] [--novideo] [--norive] [--noweb] [--nortc]
//        [extra cargo args]
//
// Linux: LINTEL_WPE_DIR (our WPE build, unpacked: the lintel-wpe/ folder that wpe/build.sh
// makes) copies its libraries to native/lib/, which the pack ships. The addon loads that WPE
// at run time, else the system's, else WebKitGTK (src/webview.rs): no build needs them.
//   --prebuilt for the npm packages (scripts/prebuilt.mjs): no pack key, no path of this machine
//              in the binary (source paths remapped; macOS: only the installed GStreamer)
//   --novideo  without GStreamer (Video, Camera, WebRTC)
//   --norive   without the Rive C++ runtime (it is fetched into native/third_party/ otherwise)
//   --noweb    without the web views (react-native-webview)
//   --nortc    without WebRTC (GStreamer webrtcbin; on Linux it needs the plugins-bad dev package)
//   --target <triple>  a cross build (cargo's option), such as x86_64-apple-darwin on an Apple
//              silicon Mac; the addon is then not loaded once
// Skia comes prebuilt from our releases (native/.cargo/config.toml).
import { spawnSync } from 'node:child_process'
import { copyFileSync, cpSync, readdirSync, rmSync } from 'node:fs'
import { homedir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

import { fetchRive } from './fetch-rive.mjs'

const native = join(dirname(fileURLToPath(import.meta.url)), '..', 'native')
const flags = ['--prebuilt', '--novideo', '--norive', '--noweb', '--nortc']
const args = process.argv.slice(2)
const features = [
  ...(args.includes('--novideo') ? [] : ['video']),
  ...(args.includes('--norive') ? [] : ['rive']),
  ...(args.includes('--noweb') ? [] : ['webview']),
  ...(args.includes('--novideo') || args.includes('--nortc') ? [] : ['webrtc']),
]
if (features.includes('rive') && !process.env.RIVE_DIR) fetchRive()
// The pack key slot (build.rs) stays empty unless LINTEL_PACK_PUBLIC_KEY is set: the pack
// builder writes the app's key into its copy of the addon.
const cargoArgs = [
  'build',
  '--release',
  ...(features.length ? ['--features', features.join(',')] : []),
  ...args.filter((a) => !flags.includes(a)),
]
const env = { ...process.env }
// The oldest macOS the addon runs on (as Electron's). Without it the C/C++ and Rust code would
// need the build machine's macOS.
if (process.platform === 'darwin') env.MACOSX_DEPLOYMENT_TARGET ??= '12.0'
if (args.includes('--prebuilt')) {
  env.LINTEL_PREBUILT = '1'
  delete env.LINTEL_PACK_PUBLIC_KEY
  // Panic messages and C/C++ asserts name source files: name them without this machine's paths.
  const cargoHome = env.CARGO_HOME ?? join(homedir(), '.cargo')
  const rustupHome = env.RUSTUP_HOME ?? join(homedir(), '.rustup')
  const root = resolve(native, '..')
  const maps = [
    [join(cargoHome, 'registry/src'), '/cargo'],
    [join(cargoHome, 'git/checkouts'), '/cargo-git'],
    [rustupHome, '/rustup'],
    [root, '/lintel'],
  ]
  env.RUSTFLAGS = [env.RUSTFLAGS, ...maps.map(([from, to]) => `--remap-path-prefix=${from}=${to}`)]
    .filter(Boolean)
    .join(' ')
  if (process.platform !== 'win32') {
    const cflags = maps.map(([from, to]) => `-ffile-prefix-map=${from}=${to}`).join(' ')
    for (const name of ['CFLAGS', 'CXXFLAGS']) {
      env[name] = [env[name], cflags].filter(Boolean).join(' ')
    }
  }
}
const { status } = spawnSync('cargo', cargoArgs, { cwd: native, stdio: 'inherit', env })
if (status !== 0) process.exit(status ?? 1)

// The cdylib file name per OS.
const lib =
  {
    win32: 'lintel.dll',
    darwin: 'liblintel.dylib',
  }[process.platform] ?? 'liblintel.so'
const addon = join(native, 'lintel.node')
const target = args.includes('--target') ? args[args.indexOf('--target') + 1] : null
copyFileSync(join(native, 'target', ...(target ? [target] : []), 'release', lib), addon)

// Load it once: a linker can leave symbols undefined in a shared library without an error (GNU
// ld and the order of static archives), and the addon would fail only on the device.
// A prebuilt macOS addon names only the installed GStreamer: point dyld at GSTREAMER_FRAMEWORK.
const loadEnv =
  args.includes('--prebuilt') && process.platform === 'darwin' && process.env.GSTREAMER_FRAMEWORK
    ? { ...process.env, DYLD_LIBRARY_PATH: join(process.env.GSTREAMER_FRAMEWORK, 'lib') }
    : process.env
const load = target
  ? { status: 0 }
  : spawnSync(process.execPath, ['-e', `require(${JSON.stringify(addon)})`], {
      stdio: 'inherit',
      env: loadEnv,
    })
if (load.status !== 0) {
  console.error('build-native: the addon does not load')
  process.exit(1)
}

// The libraries that go with the addon: only those of this build.
const libDir = join(native, 'lib')
rmSync(libDir, { recursive: true, force: true })
const wpeDir =
  features.includes('webview') && process.platform === 'linux'
    ? process.env.LINTEL_WPE_DIR
    : undefined
if (wpeDir) {
  const wpeLib = join(wpeDir, 'lib')
  for (const name of readdirSync(wpeLib)) {
    // The runtime files: sonames and the helper processes (not the link names or pkgconfig).
    if (/\.so\.\d/.test(name) || name === 'wpe-webkit-2.0') {
      cpSync(join(wpeLib, name), join(libDir, name), { recursive: true })
    }
  }
}
