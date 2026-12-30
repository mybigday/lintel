// rive-react-native on the native host: the `Rive` host node, played by the Rive C++ runtime on
// the render thread (native/src/rive.rs). The render thread reads the file, so this module only
// sends the settings and maps the ref methods to commands. Builds without the `rive` feature
// draw nothing.
import { createElement as h, forwardRef, useImperativeHandle, useMemo, useRef } from 'react'

import { openURL } from '../apis/linking.js'

const Rive = forwardRef((props, ref) => {
  const {
    url,
    fit = 'contain',
    alignment = 'center',
    autoplay = true,
    artboardName,
    animationName,
    stateMachineName,
    onRiveEventReceived,
    ...rest
  } = props
  const inner = useRef(null)

  const riveSource = useMemo(
    () =>
      JSON.stringify({
        url,
        fit,
        alignment,
        autoplay,
        artboardName,
        animationName,
        stateMachineName,
      }),
    [url, fit, alignment, autoplay, artboardName, animationName, stateMachineName],
  )

  const command = (name, args, strings) => inner.current?.command(name, args, strings)
  const text = (v) => (v === undefined || v === null ? '' : String(v))

  // The ref methods of rive-react-native.
  useImperativeHandle(ref, () => ({
    play: (name, loop, direction, isStateMachine) =>
      command('play', [isStateMachine ? 1 : 0], [text(name), text(loop), text(direction)]),
    pause: (name) => command('pause', null, [text(name)]),
    stop: (name) => command('stop', null, [text(name)]),
    reset: () => command('reset'),
    fireState: (stateMachineName, inputName) =>
      command('fireState', null, [text(stateMachineName), text(inputName)]),
    setInputState: (stateMachineName, inputName, value) =>
      command(
        'setInputState',
        typeof value === 'boolean' ? [0, value ? 1 : 0] : [1, Number(value)],
        [text(stateMachineName), text(inputName)],
      ),
    setTextRunValue: (textRunName, value) =>
      command('setTextRunValue', null, [text(textRunName), text(value)]),
  }))

  // An open-URL event opens its URL, as the web runtime does (`automaticallyHandleEvents`); the
  // app gets the event too. The file's author decides what it opens.
  const onEvent = (event) => {
    if (event?.type === 1 && event.url) {
      openURL(event.url).catch((error) => console.warn('[lintel] Rive open URL:', error))
    }
    onRiveEventReceived?.(event)
  }

  return url ? h('Rive', { ...rest, ref: inner, riveSource, onRiveEventReceived: onEvent }) : null
})
Rive.displayName = 'Rive'

export default Rive
export { Rive }
