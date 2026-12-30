import { createContext, createElement, Fragment } from 'react'
import Reconciler from 'react-reconciler'
import { DefaultEventPriority, NoEventPriority } from 'react-reconciler/constants.js'

import { AlertHost } from '../apis/alert.js'
import native from '../native.js'
import { dispatchEvents } from './events.js'
import {
  createInstance,
  createTextInstance,
  flushCommit,
  instances,
  linkChild,
  markSvgDirty,
  materialize,
  pending,
  ROOT_TAG,
  SvgRootInstance,
  unlinkChild,
  updateInstance,
} from './host.js'
import { insertSvgChild, removeSvgChild, SvgNode, SvgTextNode } from '../svg/nodes.js'

let currentPriority = NoEventPriority

const setSvgHidden = (inst, hidden) => {
  inst.hidden = hidden
  markSvgDirty(inst)
}

const hostConfig = {
  rendererPackageName: 'react-native-lintel',
  rendererVersion: '0.0.0',
  supportsMutation: true,
  supportsPersistence: false,
  supportsHydration: false,
  supportsMicrotasks: true,
  scheduleMicrotask: queueMicrotask,
  scheduleTimeout: setTimeout,
  cancelTimeout: clearTimeout,
  noTimeout: -1,
  isPrimaryRenderer: true,
  warnsIfNotActing: false,
  HostTransitionContext: createContext(null),
  NotPendingTransition: null,

  getRootHostContext: () => ({ inText: false, inSvg: false }),
  getChildHostContext: (parent, type) => {
    const inText = type === 'Text'
    const inSvg = parent.inSvg || type === 'SvgElement'
    return parent.inText === inText && parent.inSvg === inSvg ? parent : { inText, inSvg }
  },
  getPublicInstance: (inst) => inst,
  prepareForCommit: () => null,
  resetAfterCommit: () => flushCommit(),
  preparePortalMount: () => {},

  // SVG (svg/): the outer <svg> is a native node, the elements inside it are JS-only.
  createInstance: (type, props, _root, context) => {
    if (type !== 'SvgElement') return createInstance(type, props)
    return !context.inSvg && props.svgTag === 'svg'
      ? new SvgRootInstance(props)
      : new SvgNode(props)
  },
  createTextInstance: (text, _root, context) =>
    context.inSvg ? new SvgTextNode(text) : createTextInstance(text),
  appendInitialChild: (parent, child) => {
    if (child.virtual) insertSvgChild(parent, child, null)
    else if (!parent.virtual) {
      parent.initialChildren.push(child)
      linkChild(parent, child)
    }
  },
  finalizeInitialChildren: () => false,
  shouldSetTextContent: () => false,

  appendChild: (parent, child) => {
    if (child.virtual) {
      if (insertSvgChild(parent, child, null)) markSvgDirty(parent)
    } else if (!parent.virtual) {
      materialize(child)
      linkChild(parent, child)
      pending.appendChild(parent.tag, child.tag)
    }
  },
  appendChildToContainer: (_container, child) => {
    if (child.virtual) return
    materialize(child)
    linkChild(null, child)
    pending.appendChild(ROOT_TAG, child.tag)
  },
  insertBefore: (parent, child, before) => {
    if (child.virtual) {
      if (insertSvgChild(parent, child, before)) markSvgDirty(parent)
    } else if (!parent.virtual) {
      materialize(child)
      linkChild(parent, child, before)
      // `before` may be an SVG element only under an SVG parent, which is handled above.
      pending.insertBefore(parent.tag, child.tag, before.tag)
    }
  },
  insertInContainerBefore: (_container, child, before) => {
    if (child.virtual) return
    materialize(child)
    linkChild(null, child)
    pending.insertBefore(ROOT_TAG, child.tag, before.tag)
  },
  removeChild: (parent, child) => {
    if (child.virtual) {
      markSvgDirty(parent)
      removeSvgChild(parent, child)
    } else if (!parent.virtual) {
      unlinkChild(child)
      pending.removeChild(parent.tag, child.tag)
    }
  },
  removeChildFromContainer: (_container, child) => {
    if (child.virtual) return
    unlinkChild(child)
    pending.removeChild(ROOT_TAG, child.tag)
  },
  detachDeletedInstance: (inst) => {
    if (inst.virtual || !inst.materialized) return
    instances.delete(inst.tag)
    pending.delete(inst.tag)
  },
  clearContainer: () => pending.setRootChild(ROOT_TAG, 0),

  commitUpdate: (inst, _type, _oldProps, newProps) => {
    if (!inst.virtual) return updateInstance(inst, newProps)
    inst.props = newProps
    markSvgDirty(inst)
  },
  commitTextUpdate: (inst, _old, text) => {
    inst.text = text
    if (inst.virtual) markSvgDirty(inst)
    else if (inst.materialized) pending.setText(inst.tag, text)
  },
  commitMount: () => {},
  resetTextContent: () => {},
  hideInstance: (inst) => {
    if (inst.virtual) return setSvgHidden(inst, true)
    materialize(inst)
    pending.setProps(inst.tag, [['display', 'none']])
  },
  unhideInstance: (inst) => {
    if (inst.virtual) return setSvgHidden(inst, false)
    materialize(inst)
    pending.setProps(inst.tag, [['display', inst.nativeProps.display]])
  },
  hideTextInstance: (inst) => {
    if (inst.virtual) return setSvgHidden(inst, true)
    materialize(inst)
    pending.setText(inst.tag, '')
  },
  unhideTextInstance: (inst, text) => {
    if (inst.virtual) return setSvgHidden(inst, false)
    materialize(inst)
    pending.setText(inst.tag, text)
  },

  setCurrentUpdatePriority: (p) => {
    currentPriority = p
  },
  getCurrentUpdatePriority: () => currentPriority,
  resolveUpdatePriority: () => currentPriority || DefaultEventPriority,
  resolveEventType: () => null,
  resolveEventTimeStamp: () => -1.1,
  shouldAttemptEagerTransition: () => false,
  trackSchedulerEvent: () => {},
  requestPostPaintCallback: () => {},
  getInstanceFromNode: () => null,
  beforeActiveInstanceBlur: () => {},
  afterActiveInstanceBlur: () => {},
  prepareScopeUpdate: () => {},
  getInstanceFromScope: () => null,
  maySuspendCommit: () => false,
  maySuspendCommitOnUpdate: () => false,
  maySuspendCommitInSyncRender: () => false,
  preloadInstance: () => true,
  startSuspendingCommit: () => null,
  suspendInstance: () => {},
  waitForCommitToBeReady: () => null,
  resetFormInstance: () => {},
  bindToConsole: (methodName, args) => console[methodName].bind(console, ...args),
}

const reconciler = Reconciler(hostConfig)

let container = null

/*
 * Mount a React element into the native root. Creates the root (window) on first call.
 */
// While a root is mounted it keeps the app thread up, as a window keeps an RN or Electron app.
// The host's callbacks are weak (after unmount they must not hold the process), and a small app
// may have no timer or socket of its own.
let keepAlive = null

export const render = (element, options = {}) => {
  if (!container) {
    keepAlive = setInterval(() => {}, 2 ** 31 - 1)
    native.createRoot({
      width: options.width ?? 1280,
      height: options.height ?? 720,
      title: options.title,
      fullscreen: options.fullscreen,
      x: options.x,
      y: options.y,
      keepOnScreen: options.keepOnScreen,
      maximized: options.maximized,
      frame: options.frame,
      backend: options.backend ?? 'winit',
      scaleFactor: options.scaleFactor,
    })
    native.setEventHandler(dispatchEvents)
    const onError = (error) => console.error('[lintel]', error)
    container = reconciler.createContainer(
      { tag: ROOT_TAG },
      0, // LegacyRoot: synchronous updates, as RN's bridge renderer
      null,
      false,
      null,
      '',
      onError,
      onError,
      onError,
      () => {},
    )
  }
  // Alert's dialogs draw over the app (apis/alert.js).
  reconciler.updateContainer(
    createElement(Fragment, null, element, createElement(AlertHost)),
    container,
    null,
    null,
  )
}

export const unmount = () => {
  if (!container) return
  reconciler.updateContainerSync(null, container, null, null)
  reconciler.flushSyncWork()
  container = null
  native.destroyRoot()
  clearInterval(keepAlive)
  keepAlive = null
}

// Portals go to the root: the container operations above put their views last there, over the
// app (Modal, components/modal.js).
const portalRoot = { tag: ROOT_TAG }
export const createRootPortal = (children, key = null) =>
  reconciler.createPortal(children, portalRoot, null, key)

export const batchedUpdates = reconciler.batchedUpdates
export const flushSync = reconciler.flushSyncFromReconciler ?? ((fn) => fn?.())
