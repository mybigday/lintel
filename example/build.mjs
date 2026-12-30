// Bundle the example with the esbuild preset (react-native-lintel/packaging):
// dist/main.mjs (main thread: the platform loop) and dist/app.mjs (app thread: React).
import * as esbuild from 'esbuild'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

import {
  hostModulesPlugin,
  nodeBundleOptions,
  reactNativeAliases,
  reactNativePlugin,
  svgWebPlugin,
} from '../packaging/esbuild.mjs'

const here = dirname(fileURLToPath(import.meta.url))

await esbuild.build({
  ...nodeBundleOptions(join(here, 'dist')),
  entryPoints: { main: join(here, 'src/main.js'), app: join(here, 'src/app.js') },
  alias: reactNativeAliases,
  plugins: [reactNativePlugin(), hostModulesPlugin, svgWebPlugin],
  define: {
    'process.env.NODE_ENV': JSON.stringify(process.env.NODE_ENV || 'development'),
    __DEV__: 'true',
  },
})
console.log('bundled → example/dist/main.mjs, example/dist/app.mjs')
