// The key that signs app packs (§12.5). LINTEL_PACK_PRIVATE_KEY (a PKCS#8 PEM, or the path of one:
// a CI secret), else the development key in LINTEL_PACK_KEY_DIR, else .pack-keys/ in the working
// folder (keep it out of git), made on first use. The
// addon trusts the public key in its pack key slot (native/build.rs): the pack builder writes
// the key into its copy of the addon (writeAddonKey), before the OS code signing.
import { execFileSync } from 'node:child_process'
import { createPrivateKey, createPublicKey, generateKeyPairSync } from 'node:crypto'
import { copyFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'

/** The folder of the development key. */
export const keyDir = () => process.env.LINTEL_PACK_KEY_DIR ?? join(process.cwd(), '.pack-keys')

const publicHexOf = (privateKey) =>
  Buffer.from(createPublicKey(privateKey).export({ format: 'jwk' }).x, 'base64url').toString('hex')

/** The signing key: `{ privateKey, publicHex, dev }` (dev: the development key). */
export const loadPackKey = () => {
  const fromEnv = process.env.LINTEL_PACK_PRIVATE_KEY
  if (fromEnv?.includes('-----BEGIN')) {
    const privateKey = createPrivateKey(fromEnv)
    return { privateKey, publicHex: publicHexOf(privateKey), dev: false }
  }
  const file = fromEnv ?? join(keyDir(), 'dev.key')
  if (!fromEnv && !existsSync(file)) {
    const { privateKey } = generateKeyPairSync('ed25519')
    mkdirSync(keyDir(), { recursive: true })
    writeFileSync(file, privateKey.export({ format: 'pem', type: 'pkcs8' }), { mode: 0o600 })
    console.log(`made a development signing key: ${file}`)
  }
  const privateKey = createPrivateKey(readFileSync(file))
  const publicHex = publicHexOf(privateKey)
  return { privateKey, publicHex, dev: !fromEnv }
}

// The marker of the pack key slot (native/build.rs: PACK_KEY_MARKER), then a state byte
// (1: development key, 2: release key), 7 bytes of padding and the 32-byte public key.
const SLOT_MARKER = Buffer.from('LINTEL:PACK-KEY-SLOT:V1\0', 'latin1')

/**
 * Copy the addon `from` to `to` with `publicHex` in its pack key slot. On macOS the copy is
 * signed again (ad hoc), since the change breaks the linker's signature; a release signs it
 * with its own identity later.
 */
export const writeAddonKey = (from, to, publicHex, { dev = false } = {}) => {
  const bytes = readFileSync(from)
  const at = bytes.indexOf(SLOT_MARKER)
  if (at < 0 || bytes.indexOf(SLOT_MARKER, at + 1) >= 0) {
    throw new Error(`${from}: no single pack key slot (an addon older than this packaging?)`)
  }
  const key = Buffer.from(publicHex, 'hex')
  if (key.length !== 32) throw new Error('pack public key: give 64 hex digits')
  bytes[at + SLOT_MARKER.length] = dev ? 1 : 2
  key.copy(bytes, at + SLOT_MARKER.length + 8)
  if (from !== to) copyFileSync(from, to)
  writeFileSync(to, bytes)
  if (process.platform === 'darwin') execFileSync('codesign', ['--force', '--sign', '-', to])
}
