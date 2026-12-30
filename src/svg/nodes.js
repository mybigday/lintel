// The elements inside an `<svg>`: JS-only instances with no native node. The outer `<svg>` is a
// real `Svg` host node (renderer/host.js, SvgRootInstance); on each commit that changes its
// subtree, the subtree goes to it as SVG text (serialize.js).

let scheduleFlush = () => {}
export const setSvgFlushScheduler = (fn) => {
  scheduleFlush = fn
}

/** An SVG element (`<path>`, `<g>`, …). WebShape keeps it as its element ref. */
export class SvgNode {
  constructor(props) {
    this.virtual = true
    this.svgTag = props.svgTag
    this.props = props
    this.children = []
    this.parent = null
    this.hidden = false
    // Set through the DOM-like methods below (WebShape.setNativeProps, as reanimated drives it).
    this.attributes = null
    this.style = {}
  }

  setAttribute(name, value) {
    ;(this.attributes ??= {})[name] = String(value)
    scheduleFlush(this)
  }

  removeAttribute(name) {
    if (this.attributes) delete this.attributes[name]
    scheduleFlush(this)
  }
}

export class SvgTextNode {
  constructor(text) {
    this.virtual = true
    this.text = text
    this.parent = null
  }
}

/** The SVG children list of `parent` (an SvgNode or an Svg root), or null for other parents. */
export const svgChildrenOf = (parent) =>
  parent.virtual ? (parent.children ?? null) : (parent.svgChildren ?? null)

export const insertSvgChild = (parent, child, before) => {
  const list = svgChildrenOf(parent)
  if (!list) return false
  const old = list.indexOf(child)
  if (old !== -1) list.splice(old, 1)
  const at = before ? list.indexOf(before) : -1
  if (at === -1) list.push(child)
  else list.splice(at, 0, child)
  child.parent = parent
  return true
}

export const removeSvgChild = (parent, child) => {
  const list = svgChildrenOf(parent)
  const at = list ? list.indexOf(child) : -1
  if (at !== -1) list.splice(at, 1)
  child.parent = null
}

/** The Svg root above `node`, or null while the subtree is not attached to one. */
export const svgRootOf = (node) => {
  let n = node
  while (n?.virtual) n = n.parent
  return n?.svgChildren ? n : null
}
