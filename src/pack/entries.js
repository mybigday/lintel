// Start a thread or process on a JS entry, packed or not (design.md §12.5).
//
// The code names an entry by its URL, as without a pack: `new URL('./launcher.mjs',
// import.meta.url)`. In a packed app, `import.meta.url` is the entry's place in the app folder
// (`<app>/launcher.mjs`), and the pack loader (boot.cjs) sets `globalThis.__lintelPack`. A URL in
// the app folder is then a pack entry: it starts through the loader, which runs its bytecode.
import { fork } from 'node:child_process'
import { fileURLToPath } from 'node:url'
import { Worker } from 'node:worker_threads'

/** The pack entry name of `url`, or null (no pack, or not an entry). */
const entryOf = (url) => {
  const pack = globalThis.__lintelPack
  const href = String(url)
  if (!pack || !href.startsWith(pack.appUrl)) return null
  const name = href.slice(pack.appUrl.length)
  return pack.has(name) ? name : null
}

/** `new Worker(url, options)`. */
export const startEntryWorker = (url, options = {}) => {
  const name = entryOf(url)
  return name ? globalThis.__lintelPack.startWorker(name, options) : new Worker(url, options)
}

/** `child_process.fork` of the module at `url`. */
export const forkEntry = (url, args, options = {}) => {
  const name = entryOf(url)
  return name
    ? globalThis.__lintelPack.fork(name, args, options)
    : fork(fileURLToPath(url), args, options)
}

/** `import(url)`. */
export const importEntry = async (url) => {
  const name = entryOf(url)
  return name ? globalThis.__lintelPack.runEntry(name) : import(url)
}
