import normalizeColor from '@react-native/normalize-colors'
import { createElement, useMemo } from 'react'
import { View } from 'react-native'

// react-native-linear-gradient: a View with a `linearGradient` prop that the renderer paints over
// the background (a Skia linear shader in the View's box, clipped to its border radius).

const point = (p, fallback) =>
  p && Number.isFinite(p.x) && Number.isFinite(p.y) ? [p.x, p.y] : fallback

// `useAngle`: degrees as CSS (0 up, 90 right) around `angleCenter`, over the unit box, so the
// line reaches the corners at 45 degrees.
const angleLine = (angle, center) => {
  const rad = (angle * Math.PI) / 180
  const [dx, dy] = [Math.sin(rad), -Math.cos(rad)]
  const half = (Math.abs(dx) + Math.abs(dy)) / 2
  const [cx, cy] = point(center, [0.5, 0.5])
  return {
    start: [cx - dx * half, cy - dy * half],
    end: [cx + dx * half, cy + dy * half],
  }
}

const LinearGradient = ({
  colors,
  start,
  end,
  locations,
  useAngle,
  angle = 45,
  angleCenter,
  children,
  ...rest
}) => {
  const linearGradient = useMemo(() => {
    const packed = (colors ?? []).map((c) => normalizeColor(c)).filter((c) => c !== null)
    if (!packed.length) return undefined
    const line = useAngle
      ? angleLine(angle, angleCenter)
      : { start: point(start, [0.5, 0]), end: point(end, [0.5, 1]) }
    return JSON.stringify({
      colors: packed.map((c) => c >>> 0),
      ...line,
      locations: Array.isArray(locations) ? locations : undefined,
    })
  }, [colors, start, end, locations, useAngle, angle, angleCenter])
  return createElement(View, { ...rest, linearGradient }, children)
}

export default LinearGradient
export { LinearGradient }
