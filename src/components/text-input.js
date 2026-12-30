import {
  createElement,
  forwardRef,
  useEffect,
  useImperativeHandle,
  useLayoutEffect,
  useReducer,
  useRef,
} from 'react'

import { flattenStyle } from '../renderer/props.js'

const h = createElement

/*
 * TextInput (§4), as React Native's: the render thread owns the text (native/src/text_input.rs).
 * A key edits it there and shows at once; this component passes the events to the props. A
 * controlled `value` goes back with `mostRecentEventCount`, the count of the last change this
 * component saw, so Rust takes it only when no newer key is waiting. When the parent keeps a
 * value other than the typed text, the layout effect sends that value again.
 */

// Event kinds of native/src/text_input.rs
const KIND = { FOCUS: 1, BLUR: 2, KEY: 3, CHANGE: 4, SELECT: 5, SUBMIT: 6 }

// Style keys that go to the text, not to the box.
const TEXT_KEYS = new Set([
  'color',
  'fontFamily',
  'fontSize',
  'fontStyle',
  'fontWeight',
  'letterSpacing',
  'lineHeight',
  'textAlign',
  'textDecorationLine',
])

let focusedHandle = null

const syntheticEvent = (nativeEvent, target) => ({
  nativeEvent: { ...nativeEvent, target },
  target,
  currentTarget: target,
  timeStamp: Date.now(),
  persist() {},
  preventDefault() {},
  stopPropagation() {},
  isDefaultPrevented: () => false,
  isPropagationStopped: () => false,
})

const splitStyle = (style) => {
  const box = {}
  const text = {}
  for (const key in style) {
    if (TEXT_KEYS.has(key)) text[key] = style[key]
    else box[key] = style[key]
  }
  return { box, text }
}

export const TextInput = forwardRef((props, ref) => {
  const {
    value,
    defaultValue,
    placeholder,
    placeholderTextColor = '#757575',
    editable = true,
    multiline = false,
    maxLength,
    secureTextEntry,
    blurOnSubmit,
    selection,
    selectionColor,
    cursorColor,
    autoFocus,
    style,
    nativeID,
    testID,
    onLayout,
    pointerEvents,
  } = props
  const inner = useRef(null)
  const handle = useRef(null)
  const [, render] = useReducer((n) => n + 1, 0)
  const propsRef = useRef(props)
  propsRef.current = props
  // The count of the last change from Rust, and the text Rust has.
  const eventCount = useRef(0)
  const nativeText = useRef(String(value ?? defaultValue ?? ''))
  const focused = useRef(false)
  // An uncontrolled input sends its first text only.
  const initialText = useRef(nativeText.current)
  const controlled = value !== undefined && value !== null

  const tag = () => inner.current?.tag

  const onTextInputEvent = ({ kind, s1, a, b }) => {
    const p = propsRef.current
    switch (kind) {
      case KIND.FOCUS:
        focused.current = true
        focusedHandle = handle.current
        p.onFocus?.(syntheticEvent({ text: nativeText.current }, tag()))
        break
      case KIND.BLUR:
        focused.current = false
        if (focusedHandle === handle.current) focusedHandle = null
        p.onBlur?.(syntheticEvent({ text: s1 }, tag()))
        p.onEndEditing?.(syntheticEvent({ text: s1 }, tag()))
        break
      case KIND.KEY:
        p.onKeyPress?.(syntheticEvent({ key: s1 }, tag()))
        break
      case KIND.CHANGE:
        nativeText.current = s1
        eventCount.current = a
        p.onChange?.(syntheticEvent({ text: s1, eventCount: a }, tag()))
        // One argument, as React Native: some callers take a second one of their own.
        p.onChangeText?.(s1)
        // Render again, so the layout effect sees a value that the parent did not take.
        if (p.value != null) render()
        break
      case KIND.SELECT:
        p.onSelectionChange?.(syntheticEvent({ selection: { start: a, end: b }, text: s1 }, tag()))
        break
      case KIND.SUBMIT:
        p.onSubmitEditing?.(syntheticEvent({ text: s1 }, tag()))
        break
      default:
        break
    }
  }

  // Set the text in Rust now (a parent's value, clear(), setNativeProps({ text })).
  const setText = (text) => {
    nativeText.current = text
    inner.current?.setNativeProps({ mostRecentEventCount: eventCount.current, text })
  }

  // A controlled input whose parent kept another value (it filtered or rejected the typed text):
  // Rust shows the parent's value, as in React Native.
  useLayoutEffect(() => {
    if (controlled && String(value) !== nativeText.current) setText(String(value))
  })

  useImperativeHandle(ref, () => {
    handle.current = {
      focus: () => inner.current?.command('focus'),
      blur: () => inner.current?.command('blur'),
      clear: () => setText(''),
      isFocused: () => focused.current,
      setSelection: (start, end = start) => inner.current?.command('setSelection', [start, end]),
      setNativeProps: ({ text, ...rest } = {}) => {
        if (text !== undefined) setText(String(text))
        inner.current?.setNativeProps(rest)
      },
      measure: (cb) => inner.current?.measure(cb),
      measureInWindow: (cb) => inner.current?.measureInWindow(cb),
      measureLayout: (...args) => inner.current?.measureLayout(...args),
      getNativeRef: () => inner.current,
      get tag() {
        return inner.current?.tag
      },
    }
    return handle.current
  })

  useEffect(() => {
    if (autoFocus) inner.current?.command('focus')
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  const { box, text } = splitStyle(flattenStyle(style) ?? {})
  return h(
    'TextInput',
    {
      ref: inner,
      nativeID,
      testID,
      onLayout,
      pointerEvents,
      style: [
        {
          // A single line does not wrap (a row in a box that scrolls: Yoga measures the text
          // without a width limit); it is centred, as a browser centres an <input>.
          flexDirection: multiline ? 'column' : 'row',
          alignItems: multiline ? 'stretch' : 'center',
          overflow: 'scroll',
        },
        box,
      ],
      mostRecentEventCount: eventCount.current,
      text: controlled ? String(value) : initialText.current,
      selectionStart: selection?.start,
      selectionEnd: selection ? (selection.end ?? selection.start) : undefined,
      placeholder,
      placeholderTextColor,
      editable,
      multiline,
      maxLength,
      secureTextEntry,
      blurOnSubmit,
      selectionColor,
      cursorColor: cursorColor ?? selectionColor,
      onTextInputEvent,
    },
    // Rust draws the text in this child, with its style.
    h('Text', {
      style: [{ fontSize: 14, flexShrink: 0 }, !multiline && { minWidth: '100%' }, text],
    }),
  )
})
TextInput.displayName = 'TextInput'

// React Native's TextInput.State
TextInput.State = {
  currentlyFocusedInput: () => focusedHandle,
  currentlyFocusedField: () => focusedHandle?.tag ?? null,
  focusTextInput: (r) => r?.focus?.(),
  blurTextInput: (r) => r?.blur?.(),
}
