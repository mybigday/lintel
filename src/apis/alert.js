// React Native's Alert on the host: a dialog drawn in the scene, over the app (the renderer adds
// AlertHost next to the app's root element). A kiosk often has no window manager to show an
// OS dialog, and the scene takes the touch screen's input. One alert shows at a time; the next
// ones wait.
import { createElement as h, useEffect, useState } from 'react'

import { Text, View } from '../components/core.js'
import { Pressable } from '../components/touchable.js'

const queue = []
const listeners = new Set()
const changed = () => listeners.forEach((fn) => fn(queue[0] ?? null))

const close = (alert, run) => {
  const i = queue.indexOf(alert)
  if (i < 0) return
  queue.splice(i, 1)
  changed()
  try {
    run?.()
  } catch (e) {
    globalThis.ErrorUtils?.reportError(e)
  }
}

export const Alert = {
  /** `Alert.alert(title, message?, buttons?, options?)`, as React Native. */
  alert(title, message, buttons, options) {
    const list = buttons?.length ? buttons : [{ text: 'OK' }]
    queue.push({ title: String(title ?? ''), message, buttons: list, options: options ?? {} })
    changed()
  },
  /** iOS only in React Native: shows the message, without the text field. */
  prompt(title, message, callbackOrButtons) {
    const buttons =
      typeof callbackOrButtons === 'function'
        ? [{ text: 'OK', onPress: () => callbackOrButtons('') }]
        : callbackOrButtons
    Alert.alert(title, message, buttons)
  },
}

const styles = {
  backdrop: {
    position: 'absolute',
    left: 0,
    top: 0,
    right: 0,
    bottom: 0,
    backgroundColor: 'rgba(0,0,0,0.5)',
    alignItems: 'center',
    justifyContent: 'center',
  },
  card: {
    minWidth: 280,
    maxWidth: 520,
    marginHorizontal: 24,
    padding: 24,
    borderRadius: 12,
    backgroundColor: '#fff',
  },
  title: { fontSize: 20, fontWeight: '600', color: '#111' },
  message: { marginTop: 12, fontSize: 16, color: '#333' },
  buttons: { marginTop: 24, flexDirection: 'row', justifyContent: 'flex-end', flexWrap: 'wrap' },
  button: { marginLeft: 8, paddingVertical: 10, paddingHorizontal: 16, borderRadius: 8 },
  buttonText: { fontSize: 16, fontWeight: '600', color: '#1565c0' },
  destructive: { color: '#c62828' },
}

/** The alert on top of the queue, or nothing. */
export const AlertHost = () => {
  const [alert, setAlert] = useState(queue[0] ?? null)
  useEffect(() => {
    listeners.add(setAlert)
    setAlert(queue[0] ?? null)
    return () => listeners.delete(setAlert)
  }, [])
  if (!alert) return null
  const { title, message, buttons, options } = alert
  return h(
    View,
    {
      style: styles.backdrop,
      // The backdrop takes the touches, so the app under it gets none. The card claims its own
      // touches, so only one outside it dismisses (when cancelable).
      onStartShouldSetResponder: () => true,
      onResponderRelease: () => {
        if (options.cancelable) close(alert, options.onDismiss)
      },
    },
    h(
      View,
      { style: styles.card, onStartShouldSetResponder: () => true },
      title ? h(Text, { style: styles.title }, title) : null,
      message ? h(Text, { style: styles.message }, String(message)) : null,
      h(
        View,
        { style: styles.buttons },
        buttons.map((button, i) =>
          h(
            Pressable,
            { key: i, style: styles.button, onPress: () => close(alert, button.onPress) },
            h(
              Text,
              {
                style:
                  button.style === 'destructive'
                    ? [styles.buttonText, styles.destructive]
                    : styles.buttonText,
              },
              String(button.text ?? 'OK'),
            ),
          ),
        ),
      ),
    ),
  )
}
