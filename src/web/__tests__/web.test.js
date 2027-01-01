// The web API contract of the host (src/web): what code written for browsers relies on. No
// devices: file handles on a temporary folder, key events from a host event batch, AudioData
// conversion.
import { describe, expect, test } from 'bun:test'
import { existsSync, mkdtempSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import { dispatchEvents } from '../../renderer/events.js'
import { EV } from '../../schema.js'
import { FileSystemDirectoryHandle, getPathForFile } from '../file-system.js'
import { AudioData } from '../media-stream-track-processor.js'
import { permissions } from '../permissions.js'
import { installWindowEvents } from '../window-events.js'

describe('File System Access handles', () => {
  const dir = mkdtempSync(join(tmpdir(), 'lintel-fs-'))
  const root = new FileSystemDirectoryHandle(dir)

  test('write, seek, truncate and read a file', async () => {
    const handle = await root.getFileHandle('a.txt', { create: true })
    const w = await handle.createWritable()
    await w.write('hello world')
    await w.seek(0)
    await w.write({ type: 'write', data: 'HELLO' })
    await w.truncate(8)
    await w.close()
    const file = await handle.getFile()
    expect(await file.text()).toBe('HELLO wo')
    expect(file.type).toStartWith('text/plain')
    expect(getPathForFile(file)).toBe(join(dir, 'a.txt'))
  })

  test('folders, errors and entries', async () => {
    await root.getDirectoryHandle('sub', { create: true })
    await expect(root.getFileHandle('sub')).rejects.toMatchObject({ name: 'TypeMismatchError' })
    await expect(root.getFileHandle('none.txt')).rejects.toMatchObject({ name: 'NotFoundError' })
    await expect(root.getFileHandle('../x')).rejects.toBeInstanceOf(TypeError)
    const names = []
    for await (const [name, handle] of root) names.push(`${name}:${handle.kind}`)
    expect(names.toSorted()).toEqual(['a.txt:file', 'sub:directory'])
    await root.removeEntry('sub')
    expect(existsSync(join(dir, 'sub'))).toBe(false)
  })
})

test('window keydown and keyup are KeyboardEvents', () => {
  installWindowEvents()
  const got = []
  globalThis.addEventListener('keydown', (e) =>
    got.push(['keydown', e.key, e.code, e.keyCode, e.shiftKey, e.repeat, e.location]),
  )
  globalThis.addEventListener('keyup', (e) => got.push(['keyup', e.key, e.shiftKey]))
  // [EV, flags (1 down, 2 repeat), mods, key string, code string]
  dispatchEvents([EV.KEYBOARD, 1, 0, 0, 1], [], ['a', 'KeyA'])
  dispatchEvents([EV.KEYBOARD, 3, 0, 0, 1], [], ['Shift', 'ShiftLeft'])
  dispatchEvents([EV.KEYBOARD, 0, 1, 0, 1], [], ['Shift', 'ShiftLeft'])
  expect(got).toEqual([
    ['keydown', 'a', 'KeyA', 65, false, false, 0],
    ['keydown', 'Shift', 'ShiftLeft', 16, true, true, 1],
    ['keyup', 'Shift', false],
  ])
})

test('navigator.permissions: camera and microphone only', async () => {
  for (const name of ['camera', 'microphone']) {
    const status = await permissions.query({ name })
    expect(['granted', 'denied', 'prompt']).toContain(status.state)
    // Only macOS can show a prompt; the test must not.
    if (process.platform === 'darwin') continue
    expect((await permissions.request({ name })).state).toBe('granted')
  }
  await expect(permissions.query({ name: 'geolocation' })).rejects.toBeInstanceOf(TypeError)
  await expect(permissions.request()).rejects.toBeInstanceOf(TypeError)
})

test('AudioData copies to the web formats', () => {
  // Two frames, two channels: L R L R.
  const data = new AudioData({
    format: 's16',
    sampleRate: 16000,
    numberOfFrames: 2,
    numberOfChannels: 2,
    timestamp: 0,
    data: new Int16Array([16384, -16384, 0, 32767]),
  })
  expect(data.duration).toBe(125)
  const right = new Float32Array(2)
  data.copyTo(right, { format: 'f32-planar', planeIndex: 1 })
  expect([...right]).toEqual([-0.5, 32767 / 32768])
  expect(data.allocationSize({ format: 'f32' })).toBe(16)
  const s16 = new Int16Array(4)
  data.copyTo(s16)
  expect([...s16]).toEqual([16384, -16384, 0, 32767])
  data.close()
  expect(() => data.copyTo(s16)).toThrow()
})
