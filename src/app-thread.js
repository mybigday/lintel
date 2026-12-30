// Setup for the app thread (see app.js). Import it first in the app entry module.
//
// The main thread is held by the platform loop and never runs its Node event loop. So
// everything a Worker normally routes through its parent must go another way:
// - stdout and stderr: written to fd 1 and 2 directly (the default pipes through the parent);
// - uncaught errors: they go to React Native's ErrorUtils global handler (the default one prints
//   them and exits), not to the parent's 'error' event, which never runs;
// - exit: process.exit() in a Worker ends only the Worker, so the exit code goes to the
//   platform loop, which ends and exits the process.
//
// It also sets the globals that React Native's InitializeCore sets, so libraries see React
// Native and not Node: `window` and `self` are the global object, `navigator.product` is
// 'ReactNative' (no userAgent), and requestAnimationFrame runs on the render thread's frames.
// zrender (echarts), for one, reads Node's userAgent 'Node.js/…' as server-side rendering and
// turns off animations, tooltips and the axis pointer.

import { writeSync } from 'node:fs'
import { isMainThread } from 'node:worker_threads'

import { installFrameGlobals } from './apis/frame.js'
import { installFileFetch } from './apis/fetch-file.js'
import { installXMLHttpRequest } from './apis/xhr.js'
import { installImageGlobals } from './gl/images.js'
import native from './native.js'
import { installWebGlobals } from './web/index.js'

function writeAll(fd, chunk, encoding) {
  const buf = typeof chunk === 'string' ? Buffer.from(chunk, encoding || 'utf8') : chunk
  let off = 0
  while (off < buf.length) {
    try {
      off += writeSync(fd, buf, off, buf.length - off)
    } catch (e) {
      if (e.code !== 'EAGAIN') return // a closed pipe: drop the output, as Node does
    }
  }
}

// React Native's ErrorUtils. An app sets its own handler (e.g. to report errors in release builds),
// which decides what a fatal error does.
let globalHandler = (e, isFatal) => {
  writeAll(2, `${e?.stack ?? e}\n`)
  if (isFatal) process.exit(1)
}
globalThis.ErrorUtils ??= {
  setGlobalHandler: (handler) => {
    globalHandler = handler
  },
  getGlobalHandler: () => globalHandler,
  reportError: (e) => globalHandler(e, false),
  reportFatalError: (e) => globalHandler(e, true),
}

if (!isMainThread) {
  for (const [stream, fd] of [
    [process.stdout, 1],
    [process.stderr, 2],
  ]) {
    stream.write = (chunk, encoding, cb) => {
      writeAll(fd, chunk, typeof encoding === 'string' ? encoding : undefined)
      ;(typeof encoding === 'function' ? encoding : cb)?.()
      return true
    }
  }
  process.on('uncaughtException', (e) => globalHandler(e, true))
  // Without a listener, Node raises a rejection that nothing handles as an uncaught exception,
  // so it would be fatal. On React Native it is a warning only (and Electron's renderer only
  // logs it), so here too.
  process.on('unhandledRejection', (reason) =>
    console.warn('Possible unhandled promise rejection:', reason),
  )
  process.on('exit', (code) => native.appExit(code ?? 0))
  // A crash that skips the 'exit' event still releases the main thread.
  native.bindAppThread()
}

globalThis.window ??= globalThis
globalThis.self ??= globalThis
// userAgent stays Node's ('Node.js/24'): code that tells React Native from Node reads it
const { hardwareConcurrency, language, languages, userAgent } = globalThis.navigator ?? {}
Object.defineProperty(globalThis, 'navigator', {
  value: { product: 'ReactNative', hardwareConcurrency, language, languages, userAgent },
  configurable: true,
  enumerable: true,
  writable: true,
})
installFrameGlobals()
installFileFetch()
installXMLHttpRequest()
installImageGlobals()
installWebGlobals()
