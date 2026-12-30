// Small Lottie animations made in code, each for one feature that is easy to draw wrong:
// motion (stale pixels where a shape was), track mattes, masks, strokes and opacity.
// 400x300, 30 fps, 2 s.
const W = 400
const H = 300
const OP = 60

const still = (k) => ({ a: 0, k })
const ease = { i: { x: [0.5], y: [0.5] }, o: { x: [0.5], y: [0.5] } }
// Keyframe values are arrays, also for one number, as the bodymovin exporter writes them
// (lottie-web reads only that form; Skottie also takes a plain number).
const keys = (...frames) => ({
  a: 1,
  k: frames.map(([t, v], n) => {
    const s = Array.isArray(v) ? v : [v]
    return n < frames.length - 1 ? { t, s, ...ease } : { t, s }
  }),
})

const transform = ({ p = still([0, 0, 0]), r = still(0), o = still(100), s } = {}) => ({
  o,
  r,
  p,
  a: still([0, 0, 0]),
  s: s ?? still([100, 100, 100]),
})
const groupTransform = {
  ty: 'tr',
  p: still([0, 0]),
  a: still([0, 0]),
  s: still([100, 100]),
  r: still(0),
  o: still(100),
}
const fill = (rgba) => ({ ty: 'fl', c: still(rgba), o: still(100), r: 1 })
const stroke = (rgba, w) => ({ ty: 'st', c: still(rgba), o: still(100), w: still(w), lc: 2, lj: 2 })
const rect = (w, h, r = 0) => ({ ty: 'rc', d: 1, s: still([w, h]), p: still([0, 0]), r: still(r) })
const ellipse = (w, h) => ({ ty: 'el', d: 1, s: still([w, h]), p: still([0, 0]) })
const group = (...it) => ({ ty: 'gr', it: [...it, groupTransform] })
const groupAt = (p, ...it) => ({ ty: 'gr', it: [...it, { ...groupTransform, p: still(p) }] })

let index = 0
const layer = (nm, shapes, ks, extra = {}) => ({
  ddd: 0,
  ind: ++index,
  ty: 4,
  nm,
  sr: 1,
  ip: 0,
  op: OP,
  st: 0,
  bm: 0,
  ks: transform(ks),
  shapes,
  ...extra,
})

const animation = (nm, layers) => ({
  v: '5.7.0',
  nm,
  ddd: 0,
  fr: 30,
  ip: 0,
  op: OP,
  w: W,
  h: H,
  assets: [],
  layers,
})

const RED = [1, 0.25, 0.2, 1]
const BLUE = [0.2, 0.5, 1, 1]
const YELLOW = [1, 0.85, 0.1, 1]
const WHITE = [1, 1, 1, 1]

/** A box that moves across: any frame that is not cleared leaves a trail. */
export const moveSample = () =>
  animation('move', [
    layer('box', [group(rect(70, 70, 10), fill(RED))], {
      p: keys([0, [50, 150, 0]], [OP - 1, [350, 150, 0]]),
      r: keys([0, 0], [OP - 1, 180]),
    }),
  ])

/** Stripes that move behind a circular alpha matte (tt 1). */
export const matteSample = () => {
  const stripes = Array.from({ length: 8 }, (_, i) =>
    groupAt([i * 40 - 140, 0], rect(20, 300), fill(i % 2 ? BLUE : YELLOW)),
  )
  return animation('matte', [
    layer('matte', [group(ellipse(220, 220), fill(WHITE))], { p: still([200, 150, 0]) }, { td: 1 }),
    layer('stripes', stripes, { p: keys([0, [40, 150, 0]], [OP - 1, [200, 150, 0]]) }, { tt: 1 }),
  ])
}

/** A moving circle inside a rectangular layer mask. */
export const maskSample = () =>
  animation('mask', [
    layer(
      'masked',
      [group(ellipse(120, 120), fill(BLUE))],
      { p: keys([0, [40, 150, 0]], [OP - 1, [360, 150, 0]]) },
      {
        hasMask: true,
        masksProperties: [
          {
            inv: false,
            mode: 'a',
            nm: 'window',
            o: still(100),
            x: still(0),
            pt: still({
              i: [
                [0, 0],
                [0, 0],
                [0, 0],
                [0, 0],
              ],
              o: [
                [0, 0],
                [0, 0],
                [0, 0],
                [0, 0],
              ],
              // The mask path is in layer space; the layer moves, so the window moves with it.
              v: [
                [-60, -100],
                [60, -100],
                [60, 30],
                [-60, 30],
              ],
              c: true,
            }),
          },
        ],
      },
    ),
  ])

/** A stroked ring that grows and fades, over a filled square that fades in. */
export const strokeOpacitySample = () =>
  animation('stroke-opacity', [
    layer('ring', [group(ellipse(40, 40), stroke(WHITE, 8))], {
      p: still([200, 150, 0]),
      s: keys([0, [100, 100, 100]], [OP - 1, [600, 600, 100]]),
      o: keys([0, 100], [OP - 1, 0]),
    }),
    layer('square', [group(rect(120, 120, 16), fill(RED))], {
      p: still([200, 150, 0]),
      o: keys([0, 0], [OP - 1, 100]),
    }),
  ])

export const lottieSamples = {
  move: moveSample,
  matte: matteSample,
  mask: maskSample,
  'stroke-opacity': strokeOpacitySample,
}
