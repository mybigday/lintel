// The macOS release of a single-executable bundle (design.md §12.9): sign it with the release
// identity (hardened runtime, the app's entitlements), notarize and staple it, then make the zip
// (the full installer of an update, the format electron-updater hands to Squirrel.Mac) and the
// disk image (downloads).
//
// The identity comes from the same variables as electron-builder's: CSC_LINK (a .p12 file as
// base64, a path or an https URL) and CSC_KEY_PASSWORD, imported into a keychain of its own for
// the build. Notarization: APPLE_ID, APPLE_APP_SPECIFIC_PASSWORD and APPLE_TEAM_ID. Without
// CSC_LINK the bundle keeps the build's ad-hoc signature (a development build), and without the
// Apple ID it is not notarized; both are said in the log.
//
// electron-builder's mac targets cannot do this part: with `prepackaged` they do not sign.
import { execFileSync } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { existsSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { tmpdir } from 'node:os'
import { basename, join } from 'node:path'

const require = createRequire(import.meta.url)

const run = (cmd, args, options = {}) => execFileSync(cmd, args, { encoding: 'utf8', ...options })

/** The identity file from CSC_LINK, in `dir`. */
async function identityFile(dir) {
  const link = process.env.CSC_LINK
  const file = join(dir, 'identity.p12')
  if (link.startsWith('https://')) {
    const res = await fetch(link)
    if (!res.ok) throw new Error(`CSC_LINK: HTTP ${res.status}`)
    writeFileSync(file, Buffer.from(await res.arrayBuffer()))
  } else if (existsSync(link.replace(/^file:\/\//, ''))) {
    return link.replace(/^file:\/\//, '')
  } else {
    writeFileSync(file, Buffer.from(link, 'base64'))
  }
  return file
}

/** Run `fn(keychain)` with the identity in a keychain of its own, then remove it. */
async function withKeychain(fn) {
  const dir = mkdtempSync(join(tmpdir(), 'lintel-sign-'))
  const keychain = join(dir, 'build.keychain')
  const password = randomBytes(24).toString('hex')
  const searchList = run('security', ['list-keychains', '-d', 'user'])
    .split('\n')
    .map((l) => l.trim().replace(/^"|"$/g, ''))
    .filter(Boolean)
  try {
    run('security', ['create-keychain', '-p', password, keychain])
    run('security', ['set-keychain-settings', '-t', '3600', '-u', keychain])
    run('security', ['unlock-keychain', '-p', password, keychain])
    const p12 = await identityFile(dir)
    try {
      run('security', [
        'import',
        p12,
        '-k',
        keychain,
        '-P',
        process.env.CSC_KEY_PASSWORD ?? '',
        '-T',
        '/usr/bin/codesign',
      ])
    } catch (e) {
      // Not the error itself: its message holds the command line, with the password.
      throw new Error(`security import of CSC_LINK failed: ${String(e.stderr).trim()}`)
    }
    run('security', [
      'set-key-partition-list',
      '-S',
      'apple-tool:,apple:,codesign:',
      '-s',
      '-k',
      password,
      keychain,
    ])
    run('security', ['list-keychains', '-d', 'user', '-s', keychain, ...searchList])
    return await fn(keychain)
  } finally {
    run('security', ['list-keychains', '-d', 'user', '-s', ...searchList])
    try {
      run('security', ['delete-keychain', keychain])
    } catch {}
    rmSync(dir, { recursive: true, force: true })
  }
}

/** The Developer ID Application identity in `keychain`. */
function developerId(keychain) {
  const out = run('security', ['find-identity', '-v', '-p', 'codesigning', keychain])
  const match = out.match(/"(Developer ID Application: [^"]+)"/)
  if (!match) throw new Error(`CSC_LINK has no Developer ID Application identity:\n${out}`)
  return match[1]
}

/**
 * The entitlements a bundle is signed with when the app gives none: what Node's V8 needs under
 * the hardened runtime, and nothing more. Library validation stays on: the release signs every
 * binary of the bundle with its own identity, so they all load, and a library that someone else
 * signed (or no one) does not. An app that loads such a library at run time (a plugin from
 * outside the bundle) adds `com.apple.security.cs.disable-library-validation` itself, and an
 * app that uses the camera, the microphone or other protected resources adds theirs
 * (`mac.entitlements`).
 */
export const defaultEntitlements = Object.freeze({
  'com.apple.security.cs.allow-jit': true,
  'com.apple.security.cs.allow-unsigned-executable-memory': true,
})

const xml = (text) =>
  String(text).replace(/[&<>]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;' })[c])

const plistValue = (value) => {
  if (value === true || value === false) return value ? '<true/>' : '<false/>'
  if (typeof value === 'number') return `<integer>${Math.trunc(value)}</integer>`
  if (Array.isArray(value)) return `<array>${value.map(plistValue).join('')}</array>`
  return `<string>${xml(value)}</string>`
}

/** The entitlements plist of `entries` (booleans, strings, numbers, lists of them). */
export const entitlementsPlist = (entries) =>
  `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
  <dict>
${Object.entries(entries)
  .map(([key, value]) => `    <key>${xml(key)}</key>${plistValue(value)}\n`)
  .join('')}  </dict>
</plist>
`

/**
 * The entitlements of one file as an object, or the path of a plist. `setting` (buildPack's
 * `mac.entitlements`): nothing (the defaults), the path of a plist (used as it is), an object
 * (over the defaults; `false` or `null` takes a default away) or a function
 * `(defaults, { file, bundleDir }) => object | path`, called for each file that is signed.
 */
export const resolveEntitlements = (setting, context) => {
  const value =
    typeof setting === 'function' ? setting({ ...defaultEntitlements }, context) : setting
  if (typeof value === 'string') return value
  if (typeof setting === 'function' && value) return value
  return Object.fromEntries(
    Object.entries({ ...defaultEntitlements, ...value }).filter(([, v]) => v !== false && v != null),
  )
}

/**
 * Sign and notarize `bundleDir` when the release identity is set. Returns whether it signed.
 *
 * @param {object} options
 * @param {string} options.bundleDir
 * @param {string | object | Function} [options.entitlements] See resolveEntitlements.
 * @param {boolean} [options.hardenedRuntime] Default true (notarization needs it).
 * @param {(file: string, defaults: object) => object} [options.optionsForFile] The
 *   `@electron/osx-sign` options of one file, in place of Lintel's (`defaults`: `hardenedRuntime`
 *   and `entitlements`, the path of that file's plist).
 */
export async function signMacBundle({
  bundleDir,
  entitlements,
  hardenedRuntime = true,
  optionsForFile,
}) {
  if (!process.env.CSC_LINK) {
    console.warn('CSC_LINK is not set: the bundle keeps its ad-hoc signature')
    return false
  }
  const { signAsync } = require('@electron/osx-sign')
  const plistDir = mkdtempSync(join(tmpdir(), 'lintel-entitlements-'))
  // One plist file per set of entitlements (most apps have one set for every file).
  const plists = new Map()
  const plistOf = (file) => {
    const value = resolveEntitlements(entitlements, { file, bundleDir })
    if (typeof value === 'string') return value
    const text = entitlementsPlist(value)
    if (!plists.has(text)) {
      const path = join(plistDir, `entitlements-${plists.size}.plist`)
      writeFileSync(path, text)
      plists.set(text, path)
      console.log(`entitlements: ${Object.keys(value).join(', ') || 'none'}`)
    }
    return plists.get(text)
  }
  try {
    await withKeychain(async (keychain) => {
      const identity = developerId(keychain)
      console.log(`signing ${basename(bundleDir)} as ${identity}`)
      // Every binary file under Contents, deepest first, then the bundle (osx-sign does not
      // need an Electron bundle).
      await signAsync({
        app: bundleDir,
        identity,
        keychain,
        platform: 'darwin',
        preAutoEntitlements: false,
        // A secure timestamp (codesign's default server), which notarization needs.
        optionsForFile: (file) => {
          const defaults = { hardenedRuntime, entitlements: plistOf(file) }
          return optionsForFile ? optionsForFile(file, defaults) : defaults
        },
      })
    })
  } finally {
    rmSync(plistDir, { recursive: true, force: true })
  }
  run('codesign', ['--verify', '--deep', '--strict', '--verbose=2', bundleDir], {
    stdio: 'inherit',
  })

  const { APPLE_ID, APPLE_APP_SPECIFIC_PASSWORD, APPLE_TEAM_ID } = process.env
  if (!APPLE_ID || !APPLE_APP_SPECIFIC_PASSWORD || !APPLE_TEAM_ID) {
    console.warn('APPLE_ID, APPLE_APP_SPECIFIC_PASSWORD or APPLE_TEAM_ID is not set: not notarized')
    return true
  }
  const { notarize } = require('@electron/notarize')
  console.log(`notarizing ${basename(bundleDir)}`)
  // It sends a zip of the bundle, waits for Apple, and staples the ticket to the bundle.
  await notarize({
    appPath: bundleDir,
    appleId: APPLE_ID,
    appleIdPassword: APPLE_APP_SPECIFIC_PASSWORD,
    teamId: APPLE_TEAM_ID,
  })
  return true
}

/** The zip of the bundle (the update installer), as Squirrel.Mac and electron-updater read it. */
export function zipMacBundle(bundleDir, file) {
  rmSync(file, { force: true })
  run('ditto', ['-c', '-k', '--sequesterRsrc', '--keepParent', bundleDir, file])
  return file
}

/** A compressed disk image with the bundle and a link to /Applications. */
export function dmgMacBundle(bundleDir, file, volumeName) {
  const dir = mkdtempSync(join(tmpdir(), 'lintel-dmg-'))
  try {
    run('ditto', [bundleDir, join(dir, basename(bundleDir))])
    symlinkSync('/Applications', join(dir, 'Applications'))
    rmSync(file, { force: true })
    run('hdiutil', [
      'create',
      '-volname',
      volumeName,
      '-srcfolder',
      dir,
      '-ov',
      '-format',
      'UDZO',
      file,
    ])
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
  // The image itself carries a signature when the release identity signed the bundle (Gatekeeper
  // checks the app inside either way).
  return file
}
