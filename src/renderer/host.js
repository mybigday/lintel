import native from '../native.js'
import { TxBuilder } from './encoder.js'
import { diffNativeProps, flattenStyle, toNativeProps } from './props.js'
import { animateHost } from '../apis/animation.js'
import { serializeSvg } from '../svg/serialize.js'
import { setSvgFlushScheduler, svgRootOf } from '../svg/nodes.js'
import { isRemote, remoteImage } from '../svg/remote-images.js'

// Committed instances by tag, for event dispatch.
export const instances = new Map()

let nextTag = 2 // 1 is the root
export const ROOT_TAG = 1

// The transaction of the React commit in progress, sent by resetAfterCommit. Only commit-phase
// work writes here: React may throw a render away (Suspense, an error retry), so instances
// made in the render phase get a native node only when a commit attaches them (materialize).
export const pending = new TxBuilder()

/*
 * The public instance of a host component (what a ref gets), as in RN.
 */
export class HostInstance {
  constructor(type, props) {
    this.tag = nextTag++
    this._nativeTag = this.tag
    this.type = type
    this.props = props
    this.nativeProps = toNativeProps(type, props)
    this.materialized = false
    // Children given in the render phase (appendInitialChild), sent with this node.
    this.initialChildren = []
    // The host tree on the JS side (null parent under the root), in order: for lookups by
    // tests (testing/query.js: text, visibility)
    this.parent = null
    this.children = []
  }

  // As in RN, these values stay until React changes the same prop: commits diff React props
  // against the previous React props only.
  setNativeProps(nativeProps) {
    const changes = Object.entries(toNativeProps(this.type, nativeProps))
    if (!changes.length) return
    const tx = new TxBuilder()
    tx.setProps(this.tag, changes)
    native.setProps(...tx.take())
  }

  measure(callback) {
    const m = native.measure(this.tag)
    if (m) callback(m.x, m.y, m.width, m.height, m.pageX, m.pageY)
  }

  measureInWindow(callback) {
    const m = native.measure(this.tag)
    if (m) callback(m.pageX, m.pageY, m.width, m.height)
  }

  measureLayout(relativeTo, onSuccess, onFail) {
    const target = typeof relativeTo === 'number' ? relativeTo : relativeTo?.tag
    const a = native.measure(this.tag)
    const b = native.measure(target)
    if (!a || !b) return onFail?.()
    onSuccess(a.pageX - b.pageX, a.pageY - b.pageY, a.width, a.height)
  }

  focus() {}
  blur() {}

  // Element.animate subset, so web code that drives WAAPI runs on the render thread (§5).
  animate(keyframes, options) {
    return animateHost(this.tag, keyframes, options)
  }

  // Ref methods of native nodes (Video, Lottie, Rive; §4) go through command().
  command(name, args, strings) {
    native.command(this.tag, name, args ? Float64Array.from(args) : null, strings ?? null)
  }
}

export class TextInstance {
  constructor(text) {
    this.tag = nextTag++
    this.text = text
    this.materialized = false
    this.parent = null
  }
}

export const createInstance = (type, props) => new HostInstance(type, props)

// An outer `<svg>`'s `width`/`height` attributes size its box when the style does not, as in
// the browser.
const svgDimension = (v) => {
  if (typeof v === 'number') return v
  if (typeof v !== 'string') return undefined
  const n = Number(v)
  if (Number.isFinite(n)) return n
  return /^-?[0-9.]+%$/.test(v) ? v : undefined
}
const svgLayoutProps = (props) => {
  const style = flattenStyle(props.style) ?? {}
  const box = {}
  if (style.width == null) box.width = svgDimension(props.width)
  if (style.height == null) box.height = svgDimension(props.height)
  return { ...props, style: [box, props.style] }
}

/** The outer `<svg>`: a native `Svg` node that draws its element subtree (`svgChildren`). */
export class SvgRootInstance extends HostInstance {
  constructor(props) {
    super('Svg', props)
    this.nativeProps = toNativeProps('Svg', svgLayoutProps(props))
    this.svgChildren = []
  }
}

// Svg roots whose subtree changed in this commit (or since, through setAttribute).
const dirtySvgRoots = new Set()

export const markSvgDirty = (node) => {
  const root = svgRootOf(node)
  if (root) dirtySvgRoots.add(root)
}

// A change from outside a commit (WebShape.setNativeProps, a downloaded image): send it with a
// transaction of its own. No render-phase work writes to `pending`, so the microtask may send it.
let svgFlushQueued = false
const scheduleSvgFlush = (node) => {
  markSvgDirty(node)
  if (svgFlushQueued) return
  svgFlushQueued = true
  queueMicrotask(() => {
    svgFlushQueued = false
    flushCommit()
  })
}
setSvgFlushScheduler(scheduleSvgFlush)

// The document of a root. A remote image is left out until it is downloaded; then the root
// is written again with the image as a data URI, and its size when the element has none.
const svgDocument = (root) =>
  serializeSvg(root.props, root.svgChildren, (attrs) => {
    const href = attrs['xlink:href']
    if (href == null || !isRemote(href)) return
    const image = remoteImage(href, () => scheduleSvgFlush(root))
    if (!image) {
      delete attrs['xlink:href']
      return
    }
    attrs['xlink:href'] = image.uri
    attrs.width ??= image.width
    attrs.height ??= image.height
  })

const flushSvg = () => {
  for (const root of dirtySvgRoots) {
    if (!root.materialized || !instances.has(root.tag)) continue
    const xml = svgDocument(root)
    if (xml === root.nativeProps.svgXml) continue
    root.nativeProps.svgXml = xml
    pending.setProps(root.tag, [['svgXml', xml]])
  }
  dirtySvgRoots.clear()
}

export const createTextInstance = (text) => new TextInstance(text)

/** Keep `parent.children` in order: put `child` before `before` (at the end without it). */
export const linkChild = (parent, child, before = null) => {
  unlinkChild(child)
  child.parent = parent
  if (!parent) return
  const at = before ? parent.children.indexOf(before) : -1
  if (at < 0) parent.children.push(child)
  else parent.children.splice(at, 0, child)
}

export const unlinkChild = (child) => {
  const list = child.parent?.children
  const at = list ? list.indexOf(child) : -1
  if (at >= 0) list.splice(at, 1)
  child.parent = null
}

/**
 * Create the native node of `inst` and of its initial children, in the commit that first
 * attaches it. Any commit-phase work on an instance means it is committed, so callers may
 * materialize on demand.
 */
export const materialize = (inst) => {
  if (inst.materialized) return
  inst.materialized = true
  if (inst instanceof TextInstance) {
    pending.create(inst.tag, 'RawText')
    pending.setText(inst.tag, inst.text)
    return
  }
  instances.set(inst.tag, inst)
  if (inst.svgChildren) inst.nativeProps.svgXml = svgDocument(inst)
  pending.create(inst.tag, inst.type)
  pending.setProps(inst.tag, Object.entries(inst.nativeProps))
  for (const child of inst.initialChildren) {
    materialize(child)
    pending.appendChild(inst.tag, child.tag)
  }
  inst.initialChildren = null
}

export const updateInstance = (inst, newProps) => {
  inst.props = newProps
  let next
  if (inst.svgChildren) {
    next = toNativeProps('Svg', svgLayoutProps(newProps))
    next.svgXml = inst.nativeProps.svgXml
    markSvgDirty(inst)
  } else {
    next = toNativeProps(inst.type, newProps)
  }
  const changes = diffNativeProps(inst.nativeProps, next)
  inst.nativeProps = next
  if (inst.materialized) pending.setProps(inst.tag, changes)
}

export const flushCommit = () => {
  flushSvg()
  if (pending.empty) return
  native.commit(ROOT_TAG, ...pending.take())
}
