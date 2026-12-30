// Entry of a 'worker' thread or 'process' child (see rpc.js). It loads the worker module,
// creates its default export and serves its methods to the parent.

import { isMainThread, parentPort, workerData } from 'node:worker_threads'

import { importEntry } from '../pack/entries.js'
import { encodeError, serveWorker } from './rpc.js'

const port = isMainThread
  ? {
      send: (message) => process.send(message),
      onMessage: (listener) => process.on('message', listener),
    }
  : {
      send: (message, transferList) => parentPort.postMessage(message, transferList),
      onMessage: (listener) => parentPort.on('message', listener),
    }

const moduleUrl = isMainThread ? process.argv[2] : workerData.moduleUrl

if (isMainThread) {
  // The parent is gone: nobody can call this worker any more.
  process.on('disconnect', () => process.exit(0))
}

// No top-level await: the packed build is CommonJS (§12.4).
const start = async () => {
  const { default: WorkerClass } = await importEntry(moduleUrl)
  const emit = (name, payload) => port.send({ type: 'event', name, payload })
  serveWorker(port, new WorkerClass({ emit }))

  // As before (worker/utils/exportCommands.js): report errors outside a call and keep running.
  const reportError = (error) => port.send({ type: 'error', error: encodeError(error) })
  process.on('uncaughtException', reportError)
  process.on('unhandledRejection', reportError)

  port.send({ type: 'ready' })
}

start().catch((error) => {
  // The parent rejects the start and stops this worker.
  port.send({ type: 'ready', error: encodeError(error) })
})
