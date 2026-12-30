// The test side of end-to-end tests: start a Lintel app, wait until it connects
// (src/testing/control.js), and send it commands. Works with any test runner.
//
//   const app = new LintelApp({ command: process.execPath, args: ['dist/main.mjs',
//     '--backend=offscreen'] })
//   await app.waitRender()
//   await app.press({ testID: 'login' })
//   await app.waitFor({ text: 'Welcome' })
//   await app.close()
import { spawn } from 'node:child_process'
import net from 'node:net'
import { resolve } from 'node:path'

export const delay = (ms) => new Promise((r) => setTimeout(r, ms))

export class LintelApp {
  /**
   * `command`, `args`, `cwd`, `env`: how to start the app (`env` adds to process.env).
   * `restartWithin`: an exit this soon after the start starts it again (a cold start can fail
   * once, e.g. a GPU or display that is not up yet); a later exit is an error.
   */
  constructor({ command, args = [], cwd, env = {}, stdio = 'inherit', restartWithin = 1e4 }) {
    Object.assign(this, { command, args, cwd, env, stdio, restartWithin })
    this.startedAt = Date.now()
    this.child = null
    this.socket = null
    this.spawnError = null
    this.closed = false
    this.reloading = false
    this.isReady = false
    this.nextId = 0
    this.reply = {}
    process.on('exit', () => this.child?.kill())
    this.server = net.createServer((socket) => this.attach(socket))
    this.server.listen(0, '127.0.0.1', () => this.spawn())
  }

  attach(socket) {
    this.socket?.destroy()
    this.socket = socket
    let buffer = ''
    socket.setEncoding('utf8')
    // A reset when the app ends is the same as a close
    socket.on('error', () => {})
    socket.on('data', (chunk) => {
      buffer += chunk
      let at
      while ((at = buffer.indexOf('\n')) >= 0) {
        const { id, type, data } = JSON.parse(buffer.slice(0, at))
        buffer = buffer.slice(at + 1)
        if (type === 'ready') {
          this.isReady = true
          this.reloading = false
        } else if (this.reply[id]) {
          const [done, fail] = this.reply[id]
          delete this.reply[id]
          if (type === 'done') done(data)
          else fail(new Error(data))
        }
      }
    })
    socket.on('close', () => {
      if (this.socket !== socket) return
      this.socket = null
      this.isReady = false
      // Commands sent to a closed app get no reply
      for (const [, fail] of Object.values(this.reply)) fail(new Error('the app disconnected'))
      this.reply = {}
    })
  }

  spawn() {
    const { port } = this.server.address()
    this.child = spawn(this.command, this.args, {
      stdio: this.stdio,
      cwd: this.cwd,
      env: { ...process.env, ...this.env, LINTEL_TEST_CONTROL: String(port) },
    })
    this.child.on('error', (err) => {
      this.spawnError = err
    })
    this.child.on('exit', (code) => {
      // A reload starts a new process (relaunch), which connects again
      if (this.closed || this.reloading) return
      if (Date.now() - this.startedAt > this.restartWithin) {
        this.spawnError = new Error(`Unexpected app exit, code: ${code ?? 0}`)
      } else {
        setTimeout(() => this.spawn(), 100)
      }
    })
  }

  async waitReady() {
    while (!this.isReady && !this.spawnError) await delay(100) // eslint-disable-line no-await-in-loop
    if (this.spawnError) throw this.spawnError
  }

  /** Run a command in the app (see src/testing/control.js, or the app's own). */
  exec(type, ...args) {
    if (!this.isReady) throw new Error('App is not ready')
    const id = this.nextId++ // eslint-disable-line no-plusplus
    this.socket.write(`${JSON.stringify({ id, type, args })}\n`)
    return new Promise((done, fail) => {
      this.reply[id] = [done, fail]
    })
  }

  /** The app is up and has rendered its first commit. */
  async waitRender() {
    await this.waitReady()
    return this.exec('wait-render')
  }

  /** `locator`: `{ testID }`, or `{ text }` (a Text with exactly this text). */
  query(locator, op) {
    return this.exec('query', { locator, op })
  }

  isVisible(locator) {
    return this.query(locator, 'visible')
  }

  count(locator) {
    return this.query(locator, 'count')
  }

  textContent(locator) {
    return this.query(locator, 'text')
  }

  rect(locator) {
    return this.query(locator, 'rect')
  }

  /** A tap at the center of the first visible match. */
  press(locator) {
    return this.query(locator, 'press')
  }

  async waitFor(locator, { visible = true, timeout = 1e4, interval = 100 } = {}) {
    const deadline = timeout ? Date.now() + timeout : Infinity
    for (;;) {
      if ((await this.isVisible(locator)) === visible) return // eslint-disable-line no-await-in-loop
      if (Date.now() > deadline) {
        throw new Error(`Timeout waiting for ${JSON.stringify(locator)} (visible: ${visible})`)
      }
      await delay(interval) // eslint-disable-line no-await-in-loop
    }
  }

  /** A PNG of the window (a path relative to the current folder). */
  screenshot(path) {
    return this.exec('screenshot', { path: resolve(process.cwd(), path) })
  }

  evaluate(script) {
    return this.exec('eval', script)
  }

  async reload() {
    this.reloading = true
    await this.exec('reload')
    this.isReady = false
    await this.waitReady()
  }

  async close() {
    if (this.closed) return
    this.closed = true
    // After a reload the running app is not our child: its control socket closing is the end
    const { socket } = this
    const closed = new Promise((done) => {
      if (!socket || socket.destroyed) done()
      else socket.on('close', done)
    })
    await this.exec('quit').catch(() => {})
    await Promise.race([closed, delay(5000)])
    this.socket?.destroy()
    this.server.close()
    this.child = null
  }
}
