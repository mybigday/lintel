// The example app: React Native components on Lintel. Options (as --name=value):
//   --backend=offscreen   no window (a raster surface), for tests and CI
//   --snapshot=<file.png> write a PNG after --wait=<ms> (default 1500) and exit
import '../../src/app-thread.js'
import '../../src/compat/env.js'

import LottieView from 'lottie-react-native'
import { createElement as h, useEffect, useRef, useState } from 'react'
import {
  Animated,
  Easing,
  Pressable,
  ScrollView,
  StyleSheet,
  Text,
  TextInput,
  View,
  render,
  setWindowMetrics,
  unmount,
} from 'react-native'
import Svg, { Circle, Path, Rect } from 'react-native-svg'

import native from '../../src/native.js'
import { onHostEvent } from '../../src/renderer/events.js'
import { startTestControl } from '../../src/testing/control.js'

import { moveSample } from './lottie-samples.js'

const args = Object.fromEntries(
  process.argv.slice(2).map((a) => {
    const [key, ...value] = a.replace(/^--/, '').split('=')
    return [key, value.length ? value.join('=') : true]
  }),
)
const lottieSample = moveSample()
const width = 960
const height = 600

const Card = ({ title, children }) =>
  h(View, { style: styles.card }, h(Text, { style: styles.cardTitle }, title), children)

const Spinner = () => {
  const turn = useRef(new Animated.Value(0)).current
  useEffect(() => {
    const loop = Animated.loop(
      Animated.timing(turn, { toValue: 1, duration: 2000, easing: Easing.linear }),
    )
    loop.start()
    return () => loop.stop()
  }, [turn])
  const rotate = turn.interpolate({ inputRange: [0, 1], outputRange: ['0deg', '360deg'] })
  return h(Animated.View, { style: [styles.spinner, { transform: [{ rotate }] }] })
}

const Counter = () => {
  const [count, setCount] = useState(0)
  return h(
    Pressable,
    { testID: 'counter', style: styles.button, onPress: () => setCount((c) => c + 1) },
    h(Text, { style: styles.buttonText }, `Pressed ${count} times`),
  )
}

const App = () =>
  h(
    View,
    { style: styles.root },
    h(Text, { style: styles.title }, 'Lintel: React Native on the desktop, drawn with Skia'),
    h(
      View,
      { style: styles.row },
      h(
        Card,
        { title: 'Text' },
        h(
          Text,
          { style: styles.body },
          'Latin, 中文, 日本語, emoji 🎉, and ',
          h(Text, { style: styles.bold }, 'nested bold'),
          ' text.',
        ),
      ),
      h(
        Card,
        { title: 'Styles' },
        h(
          View,
          { style: styles.swatches },
          h(View, { style: [styles.swatch, { backgroundColor: '#e0457b', borderRadius: 24 }] }),
          h(View, { style: [styles.swatch, styles.shadow, { backgroundColor: '#3a86ff' }] }),
          h(View, {
            style: [styles.swatch, { borderWidth: 4, borderColor: '#ffbe0b', borderRadius: 8 }],
          }),
        ),
      ),
      h(Card, { title: 'Animated' }, h(Spinner)),
    ),
    h(
      View,
      { style: styles.row },
      h(
        Card,
        { title: 'SVG (react-native-svg)' },
        h(
          Svg,
          { width: 160, height: 100, viewBox: '0 0 160 100' },
          h(Rect, { x: 4, y: 4, width: 60, height: 60, rx: 8, fill: '#8338ec' }),
          h(Circle, { cx: 110, cy: 40, r: 30, fill: '#fb5607' }),
          h(Path, { d: 'M4 90 Q80 60 156 90', stroke: '#06d6a0', strokeWidth: 4, fill: 'none' }),
        ),
      ),
      h(
        Card,
        { title: 'Lottie (Skottie)' },
        h(LottieView, { source: lottieSample, autoPlay: true, loop: true, style: styles.lottie }),
      ),
      h(
        Card,
        { title: 'Input' },
        h(TextInput, { style: styles.input, placeholder: 'Type here', defaultValue: 'Hello' }),
        h(Counter),
      ),
    ),
    h(
      ScrollView,
      { style: styles.list, horizontal: true },
      Array.from({ length: 12 }, (_, i) =>
        h(
          View,
          { key: i, style: [styles.item, { backgroundColor: `hsl(${i * 30}, 70%, 55%)` }] },
          h(Text, { style: styles.itemText }, `${i + 1}`),
        ),
      ),
    ),
  )

const styles = StyleSheet.create({
  root: { flex: 1, backgroundColor: '#1d2128', padding: 20, gap: 16 },
  title: { color: '#ffffff', fontSize: 22, fontWeight: '600' },
  row: { flexDirection: 'row', gap: 16 },
  card: {
    flex: 1,
    height: 170,
    backgroundColor: '#2b313b',
    borderRadius: 12,
    padding: 14,
    gap: 10,
  },
  cardTitle: { color: '#9aa4b2', fontSize: 13, fontWeight: '600' },
  body: { color: '#e8ecf1', fontSize: 16, lineHeight: 24 },
  bold: { fontWeight: '700', color: '#ffbe0b' },
  swatches: { flexDirection: 'row', gap: 14, alignItems: 'center' },
  swatch: { width: 56, height: 56 },
  shadow: {
    shadowColor: '#000',
    shadowOpacity: 0.6,
    shadowRadius: 10,
    shadowOffset: { width: 0, height: 4 },
  },
  spinner: {
    width: 60,
    height: 60,
    borderRadius: 10,
    backgroundColor: '#06d6a0',
    alignSelf: 'center',
  },
  lottie: { width: 120, height: 100, alignSelf: 'center' },
  input: {
    color: '#ffffff',
    backgroundColor: '#1d2128',
    borderRadius: 6,
    padding: 8,
    fontSize: 15,
  },
  button: { backgroundColor: '#3a86ff', borderRadius: 6, padding: 8, alignItems: 'center' },
  buttonText: { color: '#ffffff', fontSize: 14 },
  list: { flexGrow: 0 },
  item: {
    width: 90,
    height: 90,
    borderRadius: 10,
    marginRight: 12,
    alignItems: 'center',
    justifyContent: 'center',
  },
  itemText: { color: '#ffffff', fontSize: 24, fontWeight: '700' },
})

setWindowMetrics({ width, height, scale: 1 })
render(h(App), { backend: args.backend || 'winit', width, height, title: 'Lintel example' })
const exit = () => {
  unmount()
  process.exit(0)
}
onHostEvent('close', exit)
// Driven by a test (e2e.mjs) when LINTEL_TEST_CONTROL is set
startTestControl({ exit })

if (args.snapshot) {
  setTimeout(
    () => {
      native.snapshot(args.snapshot)
      console.log('stats', JSON.stringify(native.stats()))
      unmount()
      process.exit(0)
    },
    Number(args.wait || 1500),
  )
}
