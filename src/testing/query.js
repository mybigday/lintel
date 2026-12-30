// Element lookups for end-to-end tests, in place of DOM queries: find committed host nodes by
// `testID` or by text, tell whether one shows, read its text, and press it with a real pointer
// tap (so the touch path runs as for a user).
import { Dimensions } from '../index.js'
import native from '../native.js'
import { instances, TextInstance } from '../renderer/host.js'
import { flattenStyle } from '../renderer/props.js'

const ancestors = function* (inst) {
  for (let node = inst; node; node = node.parent) yield node
}

/** The text of `inst` and its descendants, in order. */
export const textContent = (inst) =>
  inst instanceof TextInstance ? inst.text : (inst.children ?? []).map(textContent).join('')

/**
 * Committed nodes that match `locator`: `{ testID }`, or `{ text }` (a Text whose own text is
 * exactly this, as XPath `//div[text()='…']`).
 */
export const findAll = (locator) => {
  const found = []
  for (const inst of instances.values()) {
    if (inst instanceof TextInstance) continue
    if (locator.testID !== undefined) {
      if (inst.props?.testID === locator.testID) found.push(inst)
    } else if (locator.text !== undefined && inst.type === 'Text') {
      const own = [inst.props?.children]
        .flat()
        .filter((c) => typeof c === 'string' || typeof c === 'number')
      if (own.join('') === locator.text) found.push(inst)
    }
  }
  return found
}

/** Where `inst` is in the window, or null when it has no layout. */
export const rectOf = (inst) => {
  const m = native.measure(inst.tag)
  return m && { x: m.pageX, y: m.pageY, width: m.width, height: m.height }
}

/**
 * As the DOM's checkVisibility: laid out with a size, at least partly in the window, and no
 * node on its path hidden (display none, opacity 0).
 */
export const isVisible = (inst) => {
  const rect = rectOf(inst)
  if (!rect || rect.width <= 0 || rect.height <= 0) return false
  const { width, height } = Dimensions.get()
  if (rect.x + rect.width <= 0 || rect.y + rect.height <= 0) return false
  if (rect.x >= width || rect.y >= height) return false
  for (const node of ancestors(inst)) {
    const style = flattenStyle(node.props?.style)
    if (style?.display === 'none' || style?.opacity === 0) return false
  }
  return true
}

/** A tap at the center of `inst` (pointer down, then up). */
export const press = async (inst) => {
  const rect = rectOf(inst)
  if (!rect) throw new Error('the element has no layout')
  const x = rect.x + rect.width / 2
  const y = rect.y + rect.height / 2
  native.injectPointer(1, x, y)
  await new Promise((resolve) => setTimeout(resolve, 50))
  native.injectPointer(3, x, y)
}
