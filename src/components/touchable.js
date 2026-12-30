import {
  createElement,
  forwardRef,
  useCallback,
  useImperativeHandle,
  useRef,
  useState,
} from 'react'

import native from '../native.js'
import { View } from './core.js'

const h = createElement
const LONG_PRESS_MS = 500

/*
 * The minimal press handling of §1 (not RN Pressability): onPressIn, onPressOut, onPress and
 * onLongPress on top of the responder events.
 */
export const usePress = (
  { onPress, onPressIn, onPressOut, onLongPress, disabled, delayLongPress },
  getTag,
) => {
  const [pressed, setPressed] = useState(false)
  const timer = useRef(null)
  const longPressed = useRef(false)

  const clear = () => {
    clearTimeout(timer.current)
    timer.current = null
  }

  const inside = (e) => {
    const m = native.measure(getTag())
    if (!m) return true
    const { pageX, pageY } = e.nativeEvent
    return (
      pageX >= m.pageX &&
      pageY >= m.pageY &&
      pageX <= m.pageX + m.width &&
      pageY <= m.pageY + m.height
    )
  }

  return {
    pressed,
    handlers: {
      onStartShouldSetResponder: () => !disabled,
      onResponderGrant: (e) => {
        longPressed.current = false
        setPressed(true)
        onPressIn?.(e)
        if (onLongPress) {
          timer.current = setTimeout(() => {
            longPressed.current = true
            onLongPress(e)
          }, delayLongPress ?? LONG_PRESS_MS)
        }
      },
      onResponderRelease: (e) => {
        clear()
        setPressed(false)
        onPressOut?.(e)
        if (!longPressed.current && inside(e)) onPress?.(e)
      },
      onResponderTerminate: (e) => {
        clear()
        setPressed(false)
        onPressOut?.(e)
      },
    },
  }
}

const makeTouchable = (name, pressedStyle) => {
  const C = forwardRef((props, ref) => {
    const inner = useRef(null)
    useImperativeHandle(ref, () => inner.current)
    const getTag = useCallback(() => inner.current?.tag, [])
    const { pressed, handlers } = usePress(props, getTag)
    const { style, children, ...rest } = props
    return h(
      View,
      { ...rest, ...handlers, ref: inner, style: [style, pressed && pressedStyle(props)] },
      children,
    )
  })
  C.displayName = name
  return C
}

export const TouchableOpacity = makeTouchable('TouchableOpacity', (p) => ({
  opacity: p.activeOpacity ?? 0.2,
}))
export const TouchableHighlight = makeTouchable('TouchableHighlight', (p) =>
  p.underlayColor ? { backgroundColor: p.underlayColor } : { opacity: 0.85 },
)
export const TouchableWithoutFeedback = makeTouchable('TouchableWithoutFeedback', () => null)
export const TouchableNativeFeedback = makeTouchable('TouchableNativeFeedback', () => ({
  opacity: 0.85,
}))
TouchableNativeFeedback.Ripple = () => ({})
TouchableNativeFeedback.SelectableBackground = () => ({})
TouchableNativeFeedback.canUseNativeForeground = () => false

export const Pressable = forwardRef((props, ref) => {
  const inner = useRef(null)
  useImperativeHandle(ref, () => inner.current)
  const getTag = useCallback(() => inner.current?.tag, [])
  const { pressed, handlers } = usePress(props, getTag)
  const { style, children, ...rest } = props
  return h(
    View,
    {
      ...rest,
      ...handlers,
      ref: inner,
      style: typeof style === 'function' ? style({ pressed }) : style,
    },
    typeof children === 'function' ? children({ pressed }) : children,
  )
})
Pressable.displayName = 'Pressable'
