// One running app per data folder, as Electron's `app.requestSingleInstanceLock()`: the first start
// holds a local socket named after the folder; a second start reaches it, asks it to show its
// window, and gets `false`. Linux: an abstract socket (the kernel frees it with the process, so a
// crash leaves nothing behind). macOS: a socket file (a stale one is removed when no one answers).
// Windows: a named pipe.
import { createHash } from 'node:crypto'
import { unlinkSync } from 'node:fs'
import { connect, createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import native from '../native.js'

let server = null

const socketPath = (key) => {
  const id = `lintel-${createHash('sha256').update(key).digest('hex').slice(0, 24)}`
  if (process.platform === 'win32') return `\\\\?\\pipe\\${id}`
  if (process.platform === 'linux') return `\0${id}`
  return join(tmpdir(), `${id}.sock`)
}

const listen = (path) =>
  new Promise((resolve, reject) => {
    const s = createServer((socket) => {
      // A second start: show this window. Its message is not needed.
      socket.end()
      try {
        native.focusWindow()
      } catch {
        // The offscreen backend has no window
      }
    })
    s.once('error', reject)
    s.listen(path, () => {
      s.off('error', reject)
      s.unref() // the lock does not keep the app alive
      resolve(s)
    })
  })

// Whether an app answers at `path`.
const answers = (path) =>
  new Promise((resolve) => {
    const socket = connect(path)
    socket.once('connect', () => {
      socket.end()
      resolve(true)
    })
    socket.once('error', () => resolve(false))
  })

/**
 * Take the lock for `key` (the data folder). `false`: another start of the app holds it, and was
 * asked to show its window; this start should exit.
 */
export async function requestSingleInstanceLock(key) {
  const path = socketPath(key)
  // The name can be taken with no one answering: an app that is closing (for 2 s at most).
  for (let attempt = 0; ; attempt++) {
    try {
      server = await listen(path)
      return true
    } catch (e) {
      if (e.code !== 'EADDRINUSE' || attempt === 10) throw e
    }
    if (await answers(path)) return false
    // A socket file left by a crash (macOS): no one answers, so take it over.
    if (process.platform === 'darwin') unlinkSync(path)
    else await new Promise((resolve) => setTimeout(resolve, 200))
  }
}

/** Give the lock up, before a relaunch starts the next process. */
export function releaseSingleInstanceLock() {
  server?.close()
  server = null
}
