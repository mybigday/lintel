// esbuild preset for apps on the native host (docs/design.md §1): Node ESM bundles for
// the app thread, `react-native` and the React Native libraries on their host versions.
// Used by an app's build script: see example/build.mjs.
import { existsSync } from 'node:fs'
import { readFile } from 'node:fs/promises'
import { createRequire } from 'node:module'
import { dirname, isAbsolute, join, relative } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const require = createRequire(import.meta.url)

/** The host package folder. */
export const hostDir = dirname(dirname(fileURLToPath(import.meta.url)))
const src = join(hostDir, 'src')
const compat = join(src, 'compat')
const stubs = join(compat, 'stubs')
const modulesDir = join(src, 'modules')

/** The addon this checkout builds (scripts/build-native.mjs). */

/**
 * Packages that stay outside the bundles: native addons and their loaders. An app adds its own
 * (nodeBundleOptions' `external`, buildPack's `externals`).
 */
export const NATIVE_EXTERNALS = ['*.node']

/** Base options: bundles in `outdir`, assets as file URLs into it. */
export const nodeBundleOptions = (outdir) => ({
  outdir,
  outExtension: { '.js': '.mjs' },
  bundle: true,
  platform: 'node',
  format: 'esm',
  target: 'node22',
  sourcemap: true,
  metafile: true,
  mainFields: ['module', 'main'],
  // esbuild adds 'import' or 'require' by the kind of each import; a fixed 'import' here would
  // give require() calls the ESM build.
  conditions: ['node'],
  // Never .web.js: it uses the DOM (§1).
  resolveExtensions: ['.desktop.js', '.js', '.jsx', '.json', '.mjs', '.cjs'],
  loader: {
    '.js': 'jsx',
    '.png': 'file',
    '.jpg': 'file',
    '.gif': 'file',
    '.ttf': 'file',
    '.otf': 'file',
    '.svg': 'text',
    '.lottie': 'file',
    '.mp3': 'file',
    '.wav': 'file',
  },
  // Asset imports become absolute file URLs: the bundle has no base URL to resolve "./x.png".
  publicPath: `${pathToFileURL(outdir).href}/`,
  jsx: 'automatic',
  external: NATIVE_EXTERNALS,
  banner: {
    // CJS dependencies call require(); give the ESM bundle one.
    js: "import { createRequire as __cr } from 'node:module'; const require = __cr(import.meta.url);",
  },
  logLevel: 'warning',
})

/**
 * esbuild options of a packed build (§12.4): CommonJS for the bytecode wrapper, no source maps,
 * assets as `lintel-app:///` URIs, and `import.meta.url` from the loader (the entry's place in
 * the app folder).
 */
export const packOptions = (outdir, define = {}) => ({
  outdir,
  format: 'cjs',
  banner: {},
  sourcemap: false,
  publicPath: 'lintel-app:///',
  define: { ...define, 'import.meta.url': 'globalThis.__lintelEntryUrl' },
})

const resolveOptional = (name) => {
  try {
    return require.resolve(name)
  } catch {
    return null
  }
}
const webrtcLib = resolveOptional('react-native-webrtc')

/**
 * React Native libraries that draw or need the addon → their host versions (src/components,
 * src/compat). An app adds its own aliases for other libraries: `{ ...reactNativeAliases, ... }`.
 */
export const reactNativeAliases = {
  '@fugood/react-native-video-player': join(stubs, 'video.js'),
  '@lunarr/vlc-player': join(compat, 'vlc-player.js'),
  '@d11/react-native-fast-image': join(stubs, 'fast-image.js'),
  'react-native-linear-gradient': join(stubs, 'linear-gradient.js'),
  '@sbaiahmed1/react-native-blur': join(compat, 'blur.js'),
  'react-native-view-shot': join(compat, 'view-shot.js'),
  'lottie-react-native': join(src, 'components/lottie.js'),
  'rive-react-native': join(src, 'components/rive.js'),
  'react-native-webview': join(src, 'components/webview.js'),
  'expo-gl': join(src, 'components/glview.js'),
  // The library's JS on the host's WebRTCModule (compat/webrtc.js loads the library). Only when
  // it is installed: it is an optional peer.
  ...(webrtcLib && {
    'react-native-webrtc': join(compat, 'webrtc.js'),
    'react-native-webrtc-lib': webrtcLib,
    // The library asks for a path that the package's "exports" hide (Metro ignores exports).
    'event-target-shim/index': createRequire(webrtcLib).resolve('event-target-shim'),
  }),
  'react-native/Libraries/vendor/emitter/EventEmitter': join(compat, 'rn-event-emitter.js'),
  // Not in three's "exports" (Metro ignores exports); the exported name of the same file.
  'three/build/three.tsl.js': 'three/tsl',
}

/** Native libraries that become placeholder components (compat/stubs/stub-factory.cjs). */
export const stubPlugin = (libraries, { log }) => ({
  name: 'native-stubs',
  setup(build) {
    // The names come from the app's build options, not from users.
    const filter = new RegExp( // nosemgrep: regex_injection_dos -- escaped build-time names
      `^(${libraries.map((s) => s.replace(/[\\^$.*+?()[\]{}|/]/g, '\\$&')).join('|')})(/.*)?$`,
    )
    build.onResolve({ filter }, (args) => ({
      path: args.path.match(filter)[1],
      namespace: 'native-stub',
    }))
    build.onLoad({ filter: /.*/, namespace: 'native-stub' }, (args) => ({
      contents: `module.exports = require(${JSON.stringify(
        join(stubs, 'stub-factory.cjs'),
      )})(${JSON.stringify(args.path)}, { log: ${log} })`,
      resolveDir: stubs,
      loader: 'js',
    }))
  },
})

/**
 * `react-native` is the host; `react-native/Libraries/...` deep imports get a host version
 * (compat/rn/<name>.js) or a logging stub. `empty` modules become `{}`.
 */
export const reactNativePlugin = ({ empty = [] } = {}) => ({
  name: 'react-native',
  setup(build) {
    build.onResolve({ filter: /^react-native$/ }, () => ({ path: join(src, 'index.js') }))
    build.onResolve({ filter: /^react-native\// }, (args) => {
      const local = join(compat, 'rn', `${args.path.split('/').pop()}.js`)
      if (existsSync(local)) return { path: local }
      return { path: args.path, namespace: 'native-stub' }
    })
    if (!empty.length) return
    build.onResolve({ filter: new RegExp(`^(${empty.join('|')})$`) }, (args) => ({
      path: args.path,
      namespace: 'empty',
    }))
    build.onLoad({ filter: /.*/, namespace: 'empty' }, () => ({ contents: 'module.exports = {}' }))
  },
})

// react-native-svg: its web build (as react-native-web uses). Its elements are plain SVG elements
// (unstable_createElement), which the host draws with Skia's SVG module (src/svg).
export const svgWebPlugin = {
  name: 'svg-web',
  setup(build) {
    build.onResolve({ filter: /^\.\.?\// }, (args) => {
      if (!/[\\/]react-native-svg[\\/]lib[\\/](module|commonjs)[\\/]/.test(args.importer))
        return undefined
      const web = join(args.resolveDir, `${args.path}.web.js`)
      return existsSync(web) ? { path: web } : undefined
    })
  },
}

/*
 * Package files that need the host: react-native-vector-icons' native module (Flow source, only
 * for getImageSource) becomes a stub.
 */
export const hostModulesPlugin = {
  name: 'host-modules',
  setup(build) {
    build.onResolve({ filter: /^\.\/NativeRNVectorIcons$/ }, (args) =>
      args.importer.includes('react-native-vector-icons')
        ? { path: 'react-native-vector-icons/NativeRNVectorIcons', namespace: 'native-stub' }
        : undefined,
    )
  },
}

/**
 * Folders of module files that load a worker or a process by URL (`new URL('./x.js',
 * import.meta.url)`), by name. Lintel's own is `host`; an app adds its own with the `roots`
 * option of moduleSourceUrlPlugin, moduleEntryPoints and buildPack.
 */
const moduleRoots = (roots = {}) => ({ host: modulesDir, ...roots })

const isInside = (dir, file) => {
  const rel = relative(dir, file)
  return rel !== '' && !rel.startsWith('..') && !isAbsolute(rel)
}

/** The entry name of a module file in a pack: `<root name>/modules/<path>`. */
const moduleEntryName = (roots, file) => {
  for (const [name, dir] of Object.entries(roots)) {
    if (isInside(dir, file)) return `${name}/modules/${relative(dir, file).replaceAll('\\', '/')}`
  }
  return null
}

// Module workers and the RPC runner load from their own files, not from the bundle: give those
// files their own URL. Without a pack, the source file; in a pack (§12.5), the module entry
// (moduleEntryName) in the app folder.
export const moduleSourceUrlPlugin = ({ pack = false, roots } = {}) => ({
  name: 'module-source-url',
  setup(build) {
    const all = moduleRoots(roots)
    build.onLoad({ filter: /\.js$/ }, async (args) => {
      const name = moduleEntryName(all, args.path)
      if (!name) return undefined
      const source = await readFile(args.path, 'utf8')
      if (!source.includes('import.meta.url')) return undefined
      const url = pack
        ? `new URL(${JSON.stringify(name)}, globalThis.__lintelAppUrl).href`
        : JSON.stringify(pathToFileURL(args.path).href)
      return { contents: source.replaceAll('import.meta.url', url), loader: 'js' }
    })
  },
})

/**
 * The module processes of a pack (§12.5): the RPC runner and the given worker files (module
 * workers, each in one of the `roots`), each its own entry at the place moduleSourceUrlPlugin
 * names. esbuild entry points, by output name.
 */
export const moduleEntryPoints = ({ roots, workers = [] } = {}) => {
  const all = moduleRoots(roots)
  return Object.fromEntries(
    [join(modulesDir, 'rpc-runner.js'), ...workers].map((file) => {
      const name = moduleEntryName(all, file)
      if (!name) throw new Error(`${file} is not in a module root (${Object.values(all)})`)
      return [name.replace(/\.js$/, ''), file]
    }),
  )
}
