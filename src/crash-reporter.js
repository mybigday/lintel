// Native crash reports, as Electron's `crashReporter` with `uploadToServer: false`: the host
// writes a minidump of each native crash into a folder, and the app sends them where it wants
// (for example, on its next start). Call `start` on the main thread, before `startApp`.
//
// Each report is `<time>-<pid>.dmp` (the minidump) and `<time>-<pid>.json`:
// `{ type: 'native', time, extra }`. When the app thread ends without an exit and `startApp`
// starts it again (`restartOnCrash`), the host writes `<time>-<pid>.json` with
// `{ type: 'app-thread', time, extra }` and no minidump: the process did not crash.
//
// A monitor process writes the dumps (a crashed process cannot do it safely): the same
// executable, with no app. It ends when the app is gone.
//
// WebAssembly: V8 catches out-of-bounds accesses of WebAssembly code as memory faults, and the
// crash handler would take them for crashes. Start Node with `--disable-wasm-trap-handler` (V8
// then checks the bounds in the code): buildPack's `crashReports` option does it for the single
// executable.
import { spawn } from 'node:child_process'
import { mkdirSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { isMainThread } from 'node:worker_threads'

import { resolveAddon } from './addon-path.js'
import native from './native.js'

let started = null

const isSea = () => {
  try {
    return globalThis.process.getBuiltinModule('node:sea').isSea()
  } catch {
    return false
  }
}

// The command that runs the monitor: the loader of a pack (src/pack/boot.cjs, which checks
// LINTEL_CRASH_MONITOR first), else Node with the addon.
const monitorCommand = (socket, directory) => {
  const env = { LINTEL_CRASH_MONITOR: JSON.stringify({ socket, directory, pid: process.pid }) }
  if (isSea()) return [[], env]
  if (globalThis.__lintelPack) return [[process.argv[1]], env]
  const args = [socket, directory, process.pid].map((value) => JSON.stringify(value)).join(', ')
  return [['-e', `require(${JSON.stringify(resolveAddon())}).crashMonitorRun(${args})`], {}]
}

const sleep = (ms) => Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms)

export const crashReporter = {
  /**
   * Start writing crash reports into `directory`. `extra`: fields (JSON) that go with each
   * report. Once per process; later calls do nothing. Returns whether it started.
   */
  start({ directory, extra = {} }) {
    if (!isMainThread) throw new Error('crashReporter.start runs on the main thread')
    if (started) return false
    if (!process.execArgv.includes('--disable-wasm-trap-handler')) {
      console.warn(
        '[lintel] crash reports: Node runs without --disable-wasm-trap-handler, so a ' +
          'WebAssembly out-of-bounds access would be reported as a crash',
      )
    }
    mkdirSync(directory, { recursive: true })
    const socket = join(tmpdir(), `lintel-crash-${process.pid}.sock`)
    // One left by an earlier process with this id.
    rmSync(socket, { force: true })
    const [args, env] = monitorCommand(socket, directory)
    const monitor = spawn(process.execPath, args, {
      env: { ...process.env, ...env },
      stdio: ['ignore', 'ignore', 'inherit'],
    })
    monitor.unref()
    // The monitor makes the socket as it starts.
    let error
    for (let i = 0; i < 50; i++) {
      try {
        native.crashReporterAttach(socket, monitor.pid, JSON.stringify(extra))
        started = { directory, extra }
        return true
      } catch (e) {
        error = e
        sleep(100)
      }
    }
    monitor.kill()
    console.warn(`[lintel] crash reports are off: ${error?.message}`)
    return false
  },

  /** The folder of the reports, or null before `start`. */
  getCrashesDirectory: () => started?.directory ?? null,
}

/** startApp: the app thread ended without an exit. */
export const recordAppThreadCrash = () => {
  if (!started) return
  const info = { type: 'app-thread', time: Date.now(), extra: started.extra }
  writeFileSync(join(started.directory, `${info.time}-${process.pid}.json`), JSON.stringify(info))
}
