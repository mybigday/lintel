import normalizeColor from '@react-native/normalize-colors'

import { OP, NODE, PROP, PROP_TYPE, TAG, TK } from '../schema.js'

const SHIFT = 2 ** 28

/*
 * One transaction in the struct-of-arrays encoding of §3.2:
 * ops (opcodes and integer arguments), nums (numbers), strings (a string table).
 */
export class TxBuilder {
  constructor() {
    this.reset()
  }

  reset() {
    this.ops = []
    this.nums = []
    this.strings = []
  }

  get empty() {
    return this.ops.length === 0
  }

  take() {
    const tx = [new Uint32Array(this.ops), new Float64Array(this.nums), this.strings]
    this.reset()
    return tx
  }

  num(v) {
    this.nums.push(v)
    return this.nums.length - 1
  }

  str(s) {
    this.strings.push(s)
    return this.strings.length - 1
  }

  create(tag, type) {
    this.ops.push(OP.CREATE, tag, NODE[type])
  }

  setText(tag, text) {
    this.ops.push(OP.SET_TEXT, tag, this.str(String(text)))
  }

  appendChild(parent, child) {
    this.ops.push(OP.APPEND_CHILD, parent, child)
  }

  insertBefore(parent, child, before) {
    this.ops.push(OP.INSERT_BEFORE, parent, child, before)
  }

  removeChild(parent, child) {
    this.ops.push(OP.REMOVE_CHILD, parent, child)
  }

  delete(tag) {
    this.ops.push(OP.DELETE, tag)
  }

  setRootChild(root, child) {
    this.ops.push(OP.SET_ROOT_CHILD, root, child)
  }

  // changes: [[name, value], ...] with names from the schema. undefined/null resets a prop.
  setProps(tag, changes) {
    if (!changes.length) return
    this.ops.push(OP.SET_PROPS, tag, changes.length)
    for (const [name, value] of changes) {
      this.ops.push(PROP[name], this.value(name, value))
    }
  }

  value(name, v) {
    if (v === undefined || v === null) return 0
    const type = PROP_TYPE[name]
    if (type === 'color') {
      const c = normalizeColor(v)
      return c === null ? 0 : TAG.color * SHIFT + this.num(c >>> 0)
    }
    if (type === 'transform') return TAG.transform * SHIFT + this.transform(v)
    if (typeof v === 'boolean') return TAG.bool * SHIFT + (v ? 1 : 0)
    if (typeof v === 'number') return TAG.number * SHIFT + this.num(v)
    if (typeof v === 'string') {
      if (v === 'auto' && type === 'dimension') return TAG.auto * SHIFT
      if (type === 'dimension' && v.endsWith('%'))
        return TAG.percent * SHIFT + this.num(parseFloat(v))
      if (type === 'number' || type === 'dimension') {
        const n = parseFloat(v)
        return Number.isNaN(n) ? 0 : TAG.number * SHIFT + this.num(n)
      }
      return TAG.string * SHIFT + this.str(v)
    }
    return 0
  }

  // nums: count, then (kind, value) pairs.
  transform(list) {
    const pairs = parseTransform(list)
    const start = this.num(pairs.length / 2)
    for (const n of pairs) this.nums.push(n)
    return start
  }
}

const angle = (v) => {
  if (typeof v === 'number') return v
  const n = parseFloat(v)
  return String(v).endsWith('rad') ? (n * 180) / Math.PI : n
}

// RN transform array → flat [kind, value, ...] (angles in degrees).
export const parseTransform = (list) => {
  const out = []
  if (!Array.isArray(list)) return out
  for (const item of list) {
    if (!item) continue
    for (const key of Object.keys(item)) {
      const kind = TK[key]
      if (!kind) continue
      const raw = item[key]
      const value = key.startsWith('rotate') ? angle(raw) : parseFloat(raw)
      if (!Number.isNaN(value)) out.push(kind, value)
    }
  }
  return out
}
