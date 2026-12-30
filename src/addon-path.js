// Where the napi addon (lintel.node) is: LINTEL_ADDON, else a build from source in native/
// (scripts/build-native.mjs), else the prebuilt package for this platform, which npm installs
// as an optional dependency (react-native-lintel-<platform>-<arch>; on Linux with our WPE build
// in lib/ next to the addon).
import { existsSync } from 'node:fs'
import { createRequire } from 'node:module'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const require = createRequire(import.meta.url)

/** The name of the prebuilt package for this platform. */
export const prebuiltPackage = (platform = process.platform, arch = process.arch) =>
  `react-native-lintel-${platform}-${arch}`

/** The path of the addon; throws when there is none. */
export const resolveAddon = () => {
  if (process.env.LINTEL_ADDON) return process.env.LINTEL_ADDON
  const local = join(dirname(fileURLToPath(import.meta.url)), '../native/lintel.node')
  if (existsSync(local)) return local
  const name = `${prebuiltPackage()}/lintel.node`
  try {
    return require.resolve(name)
  } catch {
    throw new Error(
      `Lintel addon not found: set LINTEL_ADDON, build it (scripts/build-native.mjs) or ` +
        `install ${prebuiltPackage()} (an optional dependency of react-native-lintel).`,
    )
  }
}
