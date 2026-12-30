// SVG subtree → SVG text for the `Svg` host node, which Skia's SVG module draws (§11.2).
//
// The elements come from react-native-svg's web build (WebShape), which gives each element its
// SVG attributes in React DOM form: camelCase names, numbers, a `style` object. This file does
// what React DOM does with them, and nothing more: name mapping, CSS text, escaping.
import normalizeColor from '@react-native/normalize-colors'

import { flattenStyle } from '../renderer/props.js'

// SVG attributes whose React name is already the attribute name (React DOM's SVG list).
const KEEP_CAMEL = new Set([
  'attributeName',
  'baseFrequency',
  'calcMode',
  'clipPathUnits',
  'diffuseConstant',
  'edgeMode',
  'filterUnits',
  'gradientTransform',
  'gradientUnits',
  'kernelMatrix',
  'kernelUnitLength',
  'keyPoints',
  'keySplines',
  'keyTimes',
  'lengthAdjust',
  'limitingConeAngle',
  'markerHeight',
  'markerUnits',
  'markerWidth',
  'maskContentUnits',
  'maskUnits',
  'numOctaves',
  'pathLength',
  'patternContentUnits',
  'patternTransform',
  'patternUnits',
  'pointsAtX',
  'pointsAtY',
  'pointsAtZ',
  'preserveAlpha',
  'preserveAspectRatio',
  'primitiveUnits',
  'refX',
  'refY',
  'repeatCount',
  'repeatDur',
  'specularConstant',
  'specularExponent',
  'spreadMethod',
  'startOffset',
  'stdDeviation',
  'stitchTiles',
  'surfaceScale',
  'tableValues',
  'targetX',
  'targetY',
  'textLength',
  'viewBox',
  'xChannelSelector',
  'yChannelSelector',
])

// CSS properties that take a plain number (React DOM's list, SVG part); others get `px`.
const UNITLESS = new Set([
  'fillOpacity',
  'flex',
  'flexGrow',
  'flexShrink',
  'floodOpacity',
  'fontWeight',
  'lineHeight',
  'opacity',
  'order',
  'stopOpacity',
  'strokeDasharray',
  'strokeDashoffset',
  'strokeMiterlimit',
  'strokeOpacity',
  'strokeWidth',
  'zIndex',
])

// Props that are not SVG attributes: React's, and react-native-svg's wrapper props that reach the
// outer <svg> (SvgXml, SvgCss and SvgUri pass the whole source as `xml`).
const SKIP = new Set([
  'children',
  'ref',
  'key',
  'style',
  'svgTag',
  'forwardedRef',
  'collapsable',
  'xml',
  'uri',
  'override',
])

// An attribute name the XML parser takes.
const XML_NAME = /^[A-Za-z_][\w.:-]*$/

const kebab = (name) => name.replace(/[A-Z]/g, (c) => `-${c.toLowerCase()}`)

export const attributeName = (name) => {
  if (name === 'className') return 'class'
  // Skia's SVG module reads only the SVG 1.1 name.
  if (name === 'href' || name === 'xlinkHref') return 'xlink:href'
  if (name.startsWith('xlink')) return `xlink:${name.slice(5).toLowerCase()}`
  if (name === 'xmlSpace') return 'xml:space'
  if (name === 'xmlnsXlink') return 'xmlns:xlink'
  if (KEEP_CAMEL.has(name) || name.includes('-') || name.includes(':')) return name
  return kebab(name)
}

// react-native-svg's processed colour ({ payload: int32 ARGB }), from setNativeProps.
const int32Color = (c) =>
  `rgba(${(c >> 16) & 255},${(c >> 8) & 255},${c & 255},${(((c >> 24) & 255) / 255).toFixed(2)})`

// Colour attributes and properties (kebab-case). Skia's SVG parser takes `#rgb`, `#rrggbb`,
// `rgb()`, `rgba()` and keywords, but draws `transparent`, `#rrggbbaa`, `hsl()` and `hsla()`
// as black; RN and browsers take them all.
const COLOR_NAMES = new Set([
  'fill',
  'stroke',
  'stop-color',
  'flood-color',
  'lighting-color',
  'color',
])

export const svgColor = (value) => {
  const c = normalizeColor(value)
  if (c == null) return value // none, currentColor, url(#id), inherit
  const [r, g, b, a] = [c >>> 24, (c >>> 16) & 255, (c >>> 8) & 255, c & 255]
  if (a === 255) return `#${((1 << 24) | (r << 16) | (g << 8) | b).toString(16).slice(1)}`
  return `rgba(${r},${g},${b},${+(a / 255).toFixed(3)})`
}

const escape = (s) =>
  String(s)
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')

/** A prop value as attribute text, or undefined to leave the attribute out. */
export const attributeValue = (v) => {
  if (v == null || v === false || typeof v === 'function') return undefined
  if (Array.isArray(v)) return v.join(' ')
  if (typeof v === 'object')
    return typeof v.payload === 'number' ? int32Color(v.payload) : undefined
  return String(v)
}

// A style may hold CSS text (react-native-svg's web build passes `style` strings through, and
// echarts writes its text styles so): keep the text, flatten the objects.
const splitStyle = (style, text, objects) => {
  if (typeof style === 'string') text.push(style.trim().replace(/;$/, ''))
  else if (Array.isArray(style)) for (const s of style) splitStyle(s, text, objects)
  else if (style) objects.push(style)
}

export const cssText = (style) => {
  const parts = []
  const objects = []
  splitStyle(style, parts, objects)
  const flat = flattenStyle(objects)
  if (!flat) return parts.filter(Boolean).join(';')
  for (const key in flat) {
    const v = flat[key]
    if (v == null || typeof v === 'object' || typeof v === 'function') continue
    const name = kebab(key)
    let value = typeof v === 'number' && !UNITLESS.has(key) ? `${v}px` : String(v)
    if (COLOR_NAMES.has(name)) value = svgColor(value)
    parts.push(`${name}:${value}`)
    if (name === 'stroke-width' && parseFloat(value) === 0) parts.push('stroke:none')
  }
  return parts.filter(Boolean).join(';')
}

// `transform-origin` is SVG 2, which Skia does not read: fold a numeric origin into the
// transform, as the browser applies it.
const foldOrigin = (attrs) => {
  const origin = attrs['transform-origin']
  if (origin == null) return
  delete attrs['transform-origin']
  const [ox, oy = ox] = String(origin)
    .trim()
    .split(/[\s,]+/)
    .map(Number)
  if (!attrs.transform || !Number.isFinite(ox) || !Number.isFinite(oy)) return
  attrs.transform = `translate(${ox} ${oy}) ${attrs.transform} translate(${-ox} ${-oy})`
}

// Skia's SVG module gets the bounding box of <ellipse> and <line> wrong, so an
// objectBoundingBox gradient or pattern on them draws black. Write them as the same <path>
// when their geometry is plain numbers (not lengths with units or percentages).
const GEOMETRY = {
  ellipse: ['cx', 'cy', 'rx', 'ry'],
  line: ['x1', 'y1', 'x2', 'y2'],
}

const asPath = (tag, attrs) => {
  const names = GEOMETRY[tag]
  if (!names) return tag
  const v = names.map((n) => (attrs[n] == null ? 0 : Number(attrs[n])))
  if (!v.every(Number.isFinite)) return tag
  const [a, b, c, d] = v
  if (tag === 'ellipse') {
    if (c <= 0 || d <= 0) return tag
    attrs.d = `M${a - c} ${b}A${c} ${d} 0 1 0 ${a + c} ${b}A${c} ${d} 0 1 0 ${a - c} ${b}Z`
  } else {
    attrs.d = `M${a} ${b}L${c} ${d}`
  }
  for (const n of names) delete attrs[n]
  return 'path'
}

// The attributes of an element; `extra` replaces the props'.
const attributesOf = (props, extra, domStyle) => {
  const attrs = {}
  for (const key in props) {
    if (SKIP.has(key)) continue
    const value = attributeValue(props[key])
    if (value === undefined) continue
    const name = attributeName(key)
    if (!XML_NAME.test(name)) continue
    attrs[name] = COLOR_NAMES.has(name) ? svgColor(value) : value
  }
  Object.assign(attrs, extra)
  foldOrigin(attrs)
  // A stroke width of 0 means no stroke; Skia draws a hairline.
  if (parseFloat(attrs['stroke-width']) === 0) attrs.stroke = 'none'
  const style = cssText(domStyle ? [props.style, domStyle] : props.style)
  if (style) attrs.style = attrs.style ? `${attrs.style};${style}` : style
  return attrs
}

const writeAttributes = (attrs, out) => {
  for (const name in attrs) out.push(' ', name, '="', escape(attrs[name]), '"')
}

const IMAGE_TAGS = new Set(['image', 'feImage'])

// `mapImage(attrs)` may change the attributes of each `<image>` and `<feImage>`.
const writeNode = (node, out, mapImage) => {
  if (node.text !== undefined) {
    if (!node.hidden) out.push(escape(node.text))
    return
  }
  const attrs = attributesOf(node.props, node.attributes, node.style)
  if (node.hidden) attrs.display = 'none'
  if (mapImage && IMAGE_TAGS.has(node.svgTag)) mapImage(attrs)
  const tag = asPath(node.svgTag, attrs)
  out.push('<', tag)
  writeAttributes(attrs, out)
  if (!node.children.length) {
    out.push('/>')
    return
  }
  out.push('>')
  for (const child of node.children) writeNode(child, out, mapImage)
  out.push('</', tag, '>')
}

// Root attributes that are layout (the node's Yoga box), not SVG.
const ROOT_LAYOUT = new Set(['width', 'height', 'x', 'y'])

const NAMESPACES = {
  xmlns: 'http://www.w3.org/2000/svg',
  'xmlns:xlink': 'http://www.w3.org/1999/xlink',
}

/**
 * The SVG document of a root: `props` of the outer `<svg>` and its element children. The root
 * fills the node's box (`width`/`height` 100 %); the box comes from layout. `mapImage`: see
 * writeNode.
 */
export const serializeSvg = (props, children, mapImage) => {
  const out = ['<svg']
  const rootProps = {}
  for (const key in props) if (!ROOT_LAYOUT.has(key)) rootProps[key] = props[key]
  delete rootProps.style
  // currentColor: the root's `color`, from the prop or the style as on the web.
  const color = props.color ?? flattenStyle(props.style)?.color
  if (color != null) rootProps.color = color
  writeAttributes(attributesOf(rootProps, { ...NAMESPACES, width: '100%', height: '100%' }), out)
  out.push('>')
  for (const child of children) writeNode(child, out, mapImage)
  out.push('</svg>')
  return out.join('')
}
