// Stub for a native library the native host does not implement yet (§1): components draw a
// placeholder box (a plain View) so layout stays the same, functions do nothing. Each first use
// of an export logs once, so a boot shows which stubs it reaches.
const React = require('react')
const { View } = require('react-native')

const Placeholder = React.forwardRef((props, ref) =>
  React.createElement(
    View,
    { ref, style: props.style, pointerEvents: props.pointerEvents },
    props.children,
  ),
)

const noop = () => undefined
const quiet = new Set(['__esModule', 'default', 'then', 'toJSON', '$$typeof', 'prototype'])

module.exports = (library, { log = true } = {}) => {
  const cache = {}
  const used = new Set()
  return new Proxy(
    {},
    {
      get(_target, key) {
        if (key === '__esModule') return true
        if (key === 'default') return Placeholder
        if (typeof key !== 'string' || quiet.has(key)) return undefined
        if (log && !used.has(key)) {
          used.add(key)
          console.warn(`[stub] ${library}.${key}`)
        }
        if (!(key in cache)) cache[key] = /^[A-Z]/.test(key) ? Placeholder : noop
        return cache[key]
      },
    },
  )
}
