// react-native-web's unstable_createElement(tag, props), which react-native-svg's web build
// (WebShape) uses for each SVG element. SVG tags become `SvgElement` host elements (svg/);
// other tags (div, span) become Views.
import { createElement as h } from 'react'

import { View } from '../components/core.js'

const SVG_TAGS = new Set(
  (
    'svg g defs symbol use path rect circle ellipse line polygon polyline image text tspan ' +
    'textPath linearGradient radialGradient stop clipPath mask pattern marker filter ' +
    'foreignObject'
  ).split(' '),
)

export const unstable_createElement = (tag, props) => {
  if (typeof tag === 'string' && (SVG_TAGS.has(tag) || /^fe[A-Z]/.test(tag))) {
    return h('SvgElement', { ...props, svgTag: tag })
  }
  return h(View, props)
}
