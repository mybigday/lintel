// RN Modal: its content goes over the whole window (a portal to the root), not in place. Escape
// asks the top modal to close (onRequestClose), as react-native-web does on Electron; Android's
// back button does the same there.
import { createElement as h, useEffect, useRef } from 'react'

import { onHostEvent } from '../renderer/events.js'
import { createRootPortal } from '../renderer/index.js'
import { View } from './core.js'

// The visible modals, the newest last.
const open = []
let unsubscribe = null

const onKey = (ev) => {
  if (!ev.down || ev.repeat || ev.key !== 'Escape') return
  open.at(-1)?.current?.()
}

const fill = { position: 'absolute', left: 0, top: 0, right: 0, bottom: 0 }

export const Modal = ({
  visible = true,
  transparent,
  children,
  onRequestClose,
  onShow,
  onDismiss,
  testID,
}) => {
  const requestClose = useRef(onRequestClose)
  requestClose.current = onRequestClose
  const shown = useRef(false)

  useEffect(() => {
    if (!visible) return undefined
    open.push(requestClose)
    unsubscribe ??= onHostEvent('keyboard', onKey)
    shown.current = true
    onShow?.()
    return () => {
      open.splice(open.indexOf(requestClose), 1)
      if (!open.length) {
        unsubscribe?.()
        unsubscribe = null
      }
    }
    // onShow: once per showing, as RN.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [visible])

  useEffect(() => {
    if (!visible && shown.current) {
      shown.current = false
      onDismiss?.()
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [visible])

  if (!visible) return null
  return createRootPortal(
    h(
      View,
      { testID, style: [fill, { backgroundColor: transparent ? undefined : '#fff' }] },
      children,
    ),
  )
}
