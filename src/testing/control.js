// The app side of end-to-end tests: a line-based JSON channel to a test driver
// (testing/driver.js, or any process that speaks the protocol). The app connects to the driver,
// so it works the same after a relaunch:
//   app → driver   { type: 'ready' } | { type: 'done', id, data } | { type: 'error', id, data }
//   driver → app   { id, type, args }
// Opt-in twice: the app calls startTestControl (keep it out of release builds), and the driver
// gives its port in LINTEL_TEST_CONTROL. The channel can run any code in the app (`eval`).
import net from 'node:net'

import native from '../native.js'
import { relaunch } from '../pack/updater.js'
import { instances } from '../renderer/host.js'
import { findAll, isVisible, press, rectOf, textContent } from './query.js'

const delay = (ms) => new Promise((resolve) => setTimeout(resolve, ms))

const QUERIES = {
  visible: (found) => found.some(isVisible),
  count: (found) => found.length,
  text: (found) => (found[0] ? textContent(found[0]) : null),
  rect: (found) => (found[0] ? rectOf(found[0]) : null),
  press: async (found) => {
    const target = found.find(isVisible)
    if (!target) throw new Error('no visible element to press')
    await press(target)
    return true
  },
}

const builtinCommands = ({ exit }) => ({
  quit: () => {
    setTimeout(exit, 50)
  },
  // The first commit of the root
  'wait-render': async () => {
    while (!instances.size) await delay(100) // eslint-disable-line no-await-in-loop
  },
  screenshot: ({ path }) => {
    if (!path.endsWith('.png')) throw new Error('Unsupported file extension')
    native.snapshot(path)
  },
  // Indirect eval: in the app thread's global scope
  eval: (script) => (0, eval)(script), // eslint-disable-line no-eval
  // Start the app again (a new process); it connects again when it is up
  reload: () => {
    setTimeout(() => {
      relaunch(process.argv.slice(2))
      exit()
    }, 50)
  },
  // { locator: { testID } | { text }, op: visible | count | text | rect | press }
  query: ({ locator, op }) => {
    const run = QUERIES[op]
    if (!run) throw new Error(`no query "${op}"`)
    return run(findAll(locator))
  },
  // Raw pointer input in logical px (phase: 1 down, 2 move, 3 up)
  pointer: ({ phase, x, y }) => native.injectPointer(phase, x, y),
  stats: () => native.stats(),
})

/**
 * Connect to the test driver when LINTEL_TEST_CONTROL (or `port`) names its TCP port on
 * 127.0.0.1; else do nothing. `exit` ends the app (quit, reload). `commands` adds app commands
 * or replaces built-in ones: `{ name: (...args) => result }`.
 */
export const startTestControl = ({
  exit,
  commands = {},
  port = Number(process.env.LINTEL_TEST_CONTROL),
} = {}) => {
  if (!port) return
  if (!exit) throw new Error('startTestControl needs `exit`')
  const run = { ...builtinCommands({ exit }), ...commands }
  const socket = net.connect(port, '127.0.0.1')
  const send = (msg) => socket.write(`${JSON.stringify(msg)}\n`)
  socket.on('connect', () => send({ type: 'ready' }))
  socket.on('error', (e) => console.error('[lintel test-control]', e.message))
  let buffer = ''
  socket.on('data', (chunk) => {
    buffer += chunk
    let at
    while ((at = buffer.indexOf('\n')) >= 0) {
      const line = buffer.slice(0, at)
      buffer = buffer.slice(at + 1)
      const { id, type, args = [] } = JSON.parse(line)
      Promise.resolve()
        .then(() => {
          if (!run[type]) throw new Error(`no command "${type}"`)
          return run[type](...args)
        })
        .then(
          (data) => send({ type: 'done', id, data }),
          (e) => send({ type: 'error', id, data: e?.message ?? String(e) }),
        )
    }
  })
  // The control connection must not keep the app up
  socket.unref()
}
