// End-to-end check of the example with the test driver (node --test example/e2e.mjs).
// Builds the example first; runs it offscreen.
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { existsSync, mkdtempSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { after, before, test } from 'node:test'
import { fileURLToPath } from 'node:url'

import { LintelApp } from '../testing/driver.js'

const here = dirname(fileURLToPath(import.meta.url))
let app

before(async () => {
  execFileSync(process.execPath, [join(here, 'build.mjs')], { stdio: 'inherit' })
  app = new LintelApp({
    command: process.execPath,
    args: [join(here, 'dist/main.mjs'), '--backend=offscreen'],
    env: { LINTEL_ADDON: process.env.LINTEL_ADDON || join(here, '../native/lintel.node') },
  })
  await app.waitRender()
})

after(() => app?.close())

test('finds text and test IDs', async () => {
  await app.waitFor({ text: 'Input' })
  assert.equal(await app.count({ testID: 'counter' }), 1)
  assert.equal(await app.textContent({ testID: 'counter' }), 'Pressed 0 times')
  const rect = await app.rect({ testID: 'counter' })
  assert.ok(rect.width > 0 && rect.height > 0)
})

test('a press goes through the touch path', async () => {
  await app.press({ testID: 'counter' })
  await app.waitFor({ text: 'Pressed 1 times' })
})

test('eval runs in the app', async () => {
  assert.equal(await app.evaluate('typeof globalThis.__DEV__'), 'boolean')
})

test('a missing element is not visible', async () => {
  assert.equal(await app.isVisible({ testID: 'nothing' }), false)
  await assert.rejects(app.press({ testID: 'nothing' }), /no visible element/)
})

test('screenshot', async () => {
  const file = join(mkdtempSync(join(tmpdir(), 'lintel-e2e-')), 'example.png')
  await app.screenshot(file)
  assert.ok(existsSync(file))
})
