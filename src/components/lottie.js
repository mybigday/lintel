// lottie-react-native on the native host: the `Lottie` host node, played by Skottie on the render
// thread (native/src/lottie.rs). This module loads the animation (inline object, file, URL or
// dotLottie ZIP), applies the app's checks and filters (configureLottie), and sends the JSON
// text to native.
import { readFile } from 'node:fs/promises'
import {
  createElement as h,
  forwardRef,
  useEffect,
  useImperativeHandle,
  useMemo,
  useRef,
  useState,
} from 'react'

import { appFilePath } from '../pack/app-uri.js'

const ZIP_SIGNATURE = [0x50, 0x4b, 0x03, 0x04]
const isZip = (bytes) => ZIP_SIGNATURE.every((b, i) => bytes[i] === b)

const readBytes = async (uri) => {
  const path = appFilePath(uri)
  if (path) return readFile(path)
  if (uri.startsWith('/')) return readFile(uri)
  const response = await fetch(uri)
  if (!response.ok) throw new Error(`HTTP ${response.status}`)
  return new Uint8Array(await response.arrayBuffer())
}

const IMAGE_TYPES = [
  [[0x89, 0x50, 0x4e, 0x47], 'image/png'],
  [[0xff, 0xd8, 0xff], 'image/jpeg'],
  [[0x47, 0x49, 0x46], 'image/gif'],
  [[0x52, 0x49, 0x46, 0x46], 'image/webp'],
]
const imageType = (bytes, name) =>
  IMAGE_TYPES.find(([sig]) => sig.every((b, i) => bytes[i] === b))?.[1] ??
  (name.endsWith('.svg') ? 'image/svg+xml' : 'application/octet-stream')

// The first animation of a dotLottie archive (v1 `animations/`, `images/`; v2 `a/`, `i/`), with
// its image assets inlined, as dotlottie-js `getAnimations({ inlineAssets: true })` in the web
// alias. Not dotlottie-js/node: it loads `sharp`, a native package the app pack does not carry.
const fromDotLottie = async (bytes) => {
  const { unzipSync, strFromU8 } = await import('fflate')
  const files = unzipSync(bytes)
  const names = Object.keys(files)
  const manifest = files['manifest.json'] && JSON.parse(strFromU8(files['manifest.json']))
  const first = manifest?.animations?.[0]?.id
  const animationPath =
    (first && names.find((n) => n === `animations/${first}.json` || n === `a/${first}.json`)) ||
    names.find((n) => /^(animations|a)\/[^/]+\.json$/.test(n))
  if (!animationPath) throw new Error('No animation in the dotLottie file')
  const json = JSON.parse(strFromU8(files[animationPath]))
  for (const asset of json.assets ?? []) {
    // An image asset: `p` is its file name in the archive.
    if (!asset.p || asset.e === 1 || asset.layers) continue
    const name = names.find((n) => n === `images/${asset.p}` || n === `i/${asset.p}`)
    if (!name) continue
    const data = files[name]
    asset.p = `data:${imageType(data, name)};base64,${Buffer.from(data).toString('base64')}`
    asset.u = ''
    asset.e = 1
  }
  return json
}

// Copies of one animation share their read and decode while it is in flight.
const pending = new Map()

const loadUri = (uri) => {
  let promise = pending.get(uri)
  if (!promise) {
    promise = readBytes(uri)
      .then((bytes) =>
        isZip(bytes) ? fromDotLottie(bytes) : JSON.parse(new TextDecoder().decode(bytes)),
      )
      .finally(() => pending.delete(uri))
    pending.set(uri, promise)
  }
  return promise
}

// The app's hooks (configureLottie). Defaults: no check, and the filter props are not applied.
let validate = async (json) => json
let applyFilters = (json, { colorFilters, textFilters }) => {
  if (colorFilters?.length || textFilters?.length) {
    console.warn('[lottie] colorFilters and textFilters need configureLottie({ applyFilters })')
  }
  return json
}

/**
 * Set how animations are checked and filtered, once at start:
 * - `validate(json)`: resolves with the animation, or rejects (the view reports the failure).
 * - `applyFilters(json, { colorFilters, textFilters })`: returns the animation to play.
 */
export const configureLottie = (hooks) => {
  if (hooks.validate) validate = hooks.validate
  if (hooks.applyFilters) applyFilters = hooks.applyFilters
}

const validated = (json) => validate(json)

/** The animation object for a lottie-react-native `source` ({ uri } or the JSON itself). */
const loadSource = (source) =>
  source?.uri ? loadUri(source.uri).then(validated) : validated(source)

// Filters from data links are often recreated equal; compare them by value.
const filterKey = (colorFilters, textFilters) =>
  colorFilters?.length || textFilters?.length ? JSON.stringify([colorFilters, textFilters]) : ''

const LottieView = forwardRef((props, ref) => {
  const {
    source,
    autoPlay = false,
    loop = true,
    speed = 1,
    resizeMode = 'contain',
    colorFilters,
    textFilters,
    onAnimationFinish,
    onAnimationFailure,
    onAnimationLoop,
    ...rest
  } = props
  const inner = useRef(null)
  const [json, setJson] = useState(null)

  // The latest failure handler, without reloading when only the handler changes.
  const failure = useRef(onAnimationFailure)
  failure.current = onAnimationFailure

  useEffect(() => {
    if (!source || typeof source !== 'object') return
    let stale = false
    setJson(null)
    loadSource(source).then(
      (data) => !stale && setJson(data),
      (error) => {
        if (stale) return
        const message = error?.message ?? String(error)
        // Most users (the splash screen too) pass no failure handler: keep the cause in the log.
        if (failure.current) failure.current(message)
        else console.warn('[lottie]', message)
      },
    )
    return () => {
      stale = true
    }
  }, [source])

  const filters = filterKey(colorFilters, textFilters)
  const animationJson = useMemo(
    () => json && JSON.stringify(applyFilters(json, { colorFilters, textFilters })),
    // Filters by value (filterKey), not by identity.
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [json, filters],
  )

  // The ref methods of lottie-react-native.
  useImperativeHandle(ref, () => ({
    play: (startFrame, endFrame) =>
      inner.current?.command('play', [startFrame ?? NaN, endFrame ?? NaN]),
    pause: () => inner.current?.command('pause'),
    resume: () => inner.current?.command('resume'),
    reset: () => inner.current?.command('reset'),
  }))

  return h('Lottie', {
    ...rest,
    ref: inner,
    animationJson,
    autoPlay,
    loop,
    speed,
    resizeMode,
    onAnimationFinish,
    onAnimationFailure,
    onAnimationLoop,
  })
})
LottieView.displayName = 'LottieView'

export default LottieView
export { LottieView }
