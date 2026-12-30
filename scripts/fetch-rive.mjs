// Fetch the Rive C++ runtime and its dependencies, pinned, into native/third_party/ (not
// committed). The addon's `rive` feature compiles them (native/build.rs, docs §11.7).
// Usage: node scripts/fetch-rive.mjs   (needs git; a pinned copy that is already there is kept)
import { spawnSync } from 'node:child_process'
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const thirdParty = join(dirname(fileURLToPath(import.meta.url)), '..', 'native', 'third_party')

// The versions rive-runtime builds with: dependencies/premake5_harfbuzz.lua (tag rive_13.1.1),
// premake5_sheenbidi.lua (v2.6) and yoga.ref (rive_yoga_b40b7659aa14).
export const RIVE_DEPENDENCIES = [
  {
    dir: 'rive-runtime',
    url: 'https://github.com/rive-app/rive-runtime',
    sha: 'fb8d711d95ad1dcb6ed42ca62fc536f502b64c2e',
    // The runtime only; its renderers, tests and tools are not needed.
    sparse: ['include', 'src', 'dependencies'],
  },
  {
    dir: 'harfbuzz',
    url: 'https://github.com/rive-app/harfbuzz',
    sha: '08d34675f64b1ac4880f4f10c9fd474a56dd4399',
    sparse: ['src'],
  },
  {
    dir: 'SheenBidi',
    url: 'https://github.com/Tehreer/SheenBidi',
    sha: 'adfccc46504b1be37b8894f064121c56c31312f7',
  },
  {
    dir: 'yoga',
    url: 'https://github.com/rive-app/yoga',
    sha: 'cbece6cbc19a70f0c0d62e340a9a5e4a443eea57',
  },
]

const git = (cwd, ...args) => {
  const { status } = spawnSync('git', args, { cwd, stdio: ['ignore', 'ignore', 'inherit'] })
  if (status !== 0) throw new Error(`git ${args.join(' ')} failed in ${cwd}`)
}

const fetchOne = ({ dir, url, sha, sparse }) => {
  const target = join(thirdParty, dir)
  const pin = join(target, '.lintel-pin')
  const stamp = [sha, ...(sparse ?? [])].join(' ')
  if (existsSync(pin) && readFileSync(pin, 'utf8').trim() === stamp) return false
  rmSync(target, { recursive: true, force: true })
  mkdirSync(target, { recursive: true })
  git(target, 'init', '-q')
  git(target, 'remote', 'add', 'origin', url)
  if (sparse) git(target, 'sparse-checkout', 'set', ...sparse)
  git(target, 'fetch', '-q', '--depth', '1', '--filter=blob:none', 'origin', sha)
  git(target, 'checkout', '-q', 'FETCH_HEAD')
  writeFileSync(pin, `${stamp}\n`)
  return true
}

export const fetchRive = () => {
  mkdirSync(thirdParty, { recursive: true })
  for (const dep of RIVE_DEPENDENCIES) {
    if (fetchOne(dep)) console.log(`[fetch-rive] ${dep.dir} ${dep.sha.slice(0, 12)}`)
  }
  return thirdParty
}

if (process.argv[1] === fileURLToPath(import.meta.url)) fetchRive()
