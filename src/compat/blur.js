// @sbaiahmed1/react-native-blur → a View with a `backdropFilter` prop: the renderer blurs what is
// painted under the View's rounded box (a Skia backdrop filter), masks it for a progressive
// blur, and tints it. Close to the iOS look; the tints and the blur strength are approximations.
import normalizeColor from '@react-native/normalize-colors'
import { createElement, forwardRef, useMemo } from 'react'
import { View } from 'react-native'

const packed = (color, alpha = 1) => {
  const c = normalizeColor(color)
  if (c === null) return undefined
  return ((c & 0xffffff00) | Math.round((c & 0xff) * alpha)) >>> 0
}

// UIBlurEffect styles, as a colour over the blur.
const TINTS = {
  xlight: 'rgba(255,255,255,0.6)',
  light: 'rgba(255,255,255,0.3)',
  extraDark: 'rgba(16,16,16,0.7)',
  dark: 'rgba(16,16,16,0.5)',
  regular: 'rgba(255,255,255,0.15)',
  prominent: 'rgba(255,255,255,0.45)',
}

// blurAmount 0..100 (the library's range) → a sigma of 0..30.
const sigma = (amount) => (Math.min(Math.max(Number(amount) || 0, 0), 100) * 30) / 100

const withBackdrop = (name, toFilter) => {
  const C = forwardRef((props, ref) => {
    const backdropFilter = useMemo(() => JSON.stringify(toFilter(props)), [props])
    return createElement(View, { ...props, ref, backdropFilter })
  })
  C.displayName = name
  return C
}

export const BlurView = withBackdrop('BlurView', ({ blurType = 'xlight', blurAmount = 10 }) => ({
  blur: sigma(blurAmount),
  tint: packed(TINTS[blurType] ?? TINTS.xlight),
}))

// Alpha of the blur along the View: opaque up to `startOffset`, clear at the far end.
const MASKS = {
  blurredTopClearBottom: (o) => ({ start: [0.5, 0], end: [0.5, 1], at: [o, 1], a: [1, 0] }),
  blurredBottomClearTop: (o) => ({ start: [0.5, 1], end: [0.5, 0], at: [o, 1], a: [1, 0] }),
  blurredCenterClearTopAndBottom: (o) => ({
    start: [0.5, 0],
    end: [0.5, 1],
    at: [0, 0.5 - (0.5 * (1 - o)) / 2, 0.5 + (0.5 * (1 - o)) / 2, 1],
    a: [0, 1, 1, 0],
  }),
}

export const ProgressiveBlurView = withBackdrop(
  'ProgressiveBlurView',
  ({
    blurType = 'regular',
    blurAmount = 20,
    direction = 'blurredTopClearBottom',
    startOffset = 0,
  }) => {
    const offset = Math.min(Math.max(Number(startOffset) || 0, 0), 0.99)
    const m = (MASKS[direction] ?? MASKS.blurredTopClearBottom)(offset)
    return {
      blur: sigma(blurAmount),
      tint: packed(TINTS[blurType] ?? TINTS.regular),
      mask: {
        colors: m.a.map((a) => packed('black', a)),
        start: m.start,
        end: m.end,
        locations: m.at,
      },
    }
  },
)

export const LiquidGlassView = withBackdrop(
  'LiquidGlassView',
  ({ glassType = 'regular', glassTintColor = 'white', glassOpacity = 0.5 }) => ({
    blur: glassType === 'clear' ? 4 : 12,
    tint: packed(glassTintColor, Math.min(Math.max(Number(glassOpacity) || 0, 0), 1) * 0.4),
  }),
)

export const VibrancyView = BlurView
export const LiquidGlassContainer = View
export default BlurView
