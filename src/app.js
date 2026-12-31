// Launcher (§2): the platform loop takes the process main thread, and the app runs in a
// Worker. macOS requires the window event loop on the main thread; the host uses the same
// structure on Linux and Windows, so all three run one thread model.
//
//   main thread   winit platform loop (runPlatform), nothing else
//   app thread    Node Worker: React, the app, modules, timers (its first import must be
//                 'react-native-lintel/app-thread')
//   render thread Rust: apply, layout, paint, animations, video import, present
//
// An embedder that owns the main thread natively (libnode) would replace only this file.

import { SHARE_ENV } from 'node:worker_threads'

import { recordAppThreadCrash } from './crash-reporter.js'
import native from './native.js'
import { startEntryWorker } from './pack/entries.js'
import { relaunch } from './pack/updater.js'

// Crash restarts in a row, each within this time of the start, before the host gives up.
const CRASH_RESTARTS = 5
const CRASH_WINDOW_MS = 60_000

/** After the app thread crashed: start the app again, unless it keeps crashing at start. */
const restartAfterCrash = (argv) => {
  const count =
    process.uptime() * 1000 < CRASH_WINDOW_MS ? Number(process.env.LINTEL_CRASH_RESTARTS) || 0 : 0
  if (count >= CRASH_RESTARTS) {
    console.error(`[lintel] the app thread crashed ${count + 1} times in a row: not restarting`)
    return
  }
  console.error('[lintel] the app thread crashed: restarting')
  process.env.LINTEL_CRASH_RESTARTS = String(count + 1)
  relaunch(argv)
}

/**
 * Start the app module `entry` (a URL or path) on the app thread and run the platform loop.
 * Call once, from the main module, with nothing else left to do on the main thread: it
 * returns only to exit the process with the app thread's exit code. `restartOnCrash`: when the
 * app thread ends without reporting its exit (a crash, such as running out of memory), start
 * the app again.
 */
export function startApp(entry, { argv = process.argv.slice(2), restartOnCrash = false } = {}) {
  // Started before the loop: the app thread waits in createRoot until the loop is up.
  // eslint-disable-next-line no-new
  // `relaunch`: how to start this process again without a pack (pack/updater.js).
  const workerData = { relaunch: [...process.execArgv, process.argv[1]] }
  startEntryWorker(entry, { argv, env: SHARE_ENV, workerData })
  const code = native.runPlatform()
  if (native.appThreadCrashed()) {
    recordAppThreadCrash()
    if (restartOnCrash) restartAfterCrash(argv)
  }
  process.exit(code)
}

export { crashReporter } from './crash-reporter.js'
