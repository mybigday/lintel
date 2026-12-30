// react-native-view-shot on the host: the renderer paints the view's subtree alone into an
// offscreen surface with the next frame (`captureNode`), as the phones draw the view itself
// (what is over it is not in the picture).
import { randomUUID } from 'node:crypto'
import { unlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

import normalizeColor from '@react-native/normalize-colors'
import { Component, createElement } from 'react'
import { View } from 'react-native'

import native from '../native.js'

const tag = (ref) => {
  const r = ref?.current ?? ref
  return typeof r === 'number' ? r : (r?.tag ?? r?._nativeTag)
}

const written = new Set()

const deliver = (data, { format, result = 'tmpfile', fileName }) => {
  const ext = format === 'jpeg' ? 'jpg' : 'png'
  if (result === 'base64') return data.toString('base64')
  if (result === 'data-uri') return `data:image/${format};base64,${data.toString('base64')}`
  const path = join(tmpdir(), `${fileName || `ReactNative-snapshot-image${randomUUID()}`}.${ext}`)
  writeFileSync(path, data)
  written.add(path)
  return pathToFileURL(path).href
}

// view-shot options: format png | jpg | webm (no WebP encoder here: PNG), quality 0..1,
// width/height (dp), result tmpfile | base64 | data-uri, fileName; and the web/Electron
// build's backgroundColor.
const normalize = (options = {}) => {
  const format = options.format === 'jpg' || options.format === 'jpeg' ? 'jpeg' : 'png'
  const quality = Number.isFinite(options.quality) ? options.quality : 1
  const bg = options.backgroundColor ? normalizeColor(options.backgroundColor) : null
  return {
    format,
    native: {
      format,
      quality: Math.round(Math.min(Math.max(quality, 0), 1) * 100),
      width: options.width > 0 ? options.width : undefined,
      height: options.height > 0 ? options.height : undefined,
      backgroundColor: bg === null ? undefined : bg >>> 0,
    },
  }
}

export const captureRef = async (ref, options = {}) => {
  const node = tag(ref)
  if (node == null) throw new Error('captureRef: the ref has no native view')
  const { format, native: opts } = normalize(options)
  const data = await native.captureNode(node, opts)
  return deliver(data, { ...options, format })
}

export const captureScreen = async (options = {}) => {
  const { format, native: opts } = normalize(options)
  const data = await native.screenshot({ format, quality: opts.quality })
  return deliver(data, { ...options, format })
}

export const releaseCapture = (uri) => {
  const path = uri?.startsWith('file:') ? fileURLToPath(uri) : uri
  if (!written.delete(path)) return
  try {
    unlinkSync(path)
  } catch {
    // already gone
  }
}

export const ensureModuleIsLoaded = () => {}

export default class ViewShot extends Component {
  root = null

  capture = () => captureRef(this.root, this.props.options)

  componentDidMount() {
    if (this.props.captureMode === 'mount')
      this.capture().then(this.props.onCapture, this.props.onCaptureFailure)
  }

  componentDidUpdate() {
    if (this.props.captureMode === 'update')
      this.capture().then(this.props.onCapture, this.props.onCaptureFailure)
  }

  render() {
    const { children, style } = this.props
    return createElement(View, { ref: (r) => (this.root = r), collapsable: false, style }, children)
  }
}
ViewShot.captureRef = captureRef
ViewShot.captureScreen = captureScreen
ViewShot.releaseCapture = releaseCapture
