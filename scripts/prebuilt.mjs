// The prebuilt packages: react-native-lintel-<platform>-<arch> holds the addon of one platform
// (and on Linux our WPE build in lib/), and react-native-lintel lists them all as optional
// dependencies, so npm installs only the one for the machine.
//
//   node scripts/prebuilt.mjs pack <out> [arch]   the package of this machine's platform (and
//                                          arch, or the given one: a cross build), from
//                                          native/lintel.node and native/lib/ (build-native.mjs)
//   node scripts/prebuilt.mjs main         add the optional dependencies to package.json (before
//                                          npm publish; the version is package.json's)
import { cpSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

import { prebuiltPackage } from '../src/addon-path.js'

const root = join(dirname(fileURLToPath(import.meta.url)), '..')
const pkgPath = join(root, 'package.json')
const pkg = JSON.parse(readFileSync(pkgPath, 'utf8'))

/** The platforms we build (.github/workflows/release.yml). */
const PLATFORMS = [
  ['linux', 'x64'],
  ['linux', 'arm64'],
  ['darwin', 'x64'],
  ['darwin', 'arm64'],
  ['win32', 'x64'],
  ['win32', 'arm64'],
]

const packThis = (out, arch = process.arch) => {
  const name = prebuiltPackage(process.platform, arch)
  const dir = join(out, name)
  rmSync(dir, { recursive: true, force: true })
  mkdirSync(dir, { recursive: true })
  const addon = join(root, 'native/lintel.node')
  if (!existsSync(addon)) throw new Error(`${addon} not found: run scripts/build-native.mjs`)
  cpSync(addon, join(dir, 'lintel.node'))
  const lib = join(root, 'native/lib')
  const hasLib = existsSync(lib)
  if (hasLib) cpSync(lib, join(dir, 'lib'), { recursive: true })
  cpSync(join(root, 'LICENSE'), join(dir, 'LICENSE'))
  writeFileSync(
    join(dir, 'README.md'),
    `# ${name}\n\nThe ${process.platform}-${arch} addon of ` +
      `[react-native-lintel](https://www.npmjs.com/package/react-native-lintel). ` +
      'Install react-native-lintel, not this package.\n',
  )
  const manifest = {
    name,
    version: pkg.version,
    description: `The ${process.platform}-${arch} addon of react-native-lintel`,
    license: pkg.license,
    repository: pkg.repository,
    os: [process.platform],
    cpu: [arch],
    ...(process.platform === 'linux' && { libc: ['glibc'] }),
    main: 'lintel.node',
    files: ['lintel.node', ...(hasLib ? ['lib'] : []), 'LICENSE', 'README.md'],
  }
  writeFileSync(join(dir, 'package.json'), `${JSON.stringify(manifest, null, 2)}\n`)
  console.log(`prebuilt: ${dir}`)
}

const addOptionalDependencies = () => {
  pkg.optionalDependencies = Object.fromEntries(
    PLATFORMS.map(([platform, arch]) => [prebuiltPackage(platform, arch), pkg.version]),
  )
  writeFileSync(pkgPath, `${JSON.stringify(pkg, null, 2)}\n`)
  console.log(`prebuilt: optionalDependencies of ${pkg.name} ${pkg.version}`)
}

const [command, out, arch] = process.argv.slice(2)
if (command === 'pack' && out) packThis(out, arch)
else if (command === 'main') addOptionalDependencies()
else {
  console.error('usage: node scripts/prebuilt.mjs pack <out> [arch] | main')
  process.exit(2)
}
