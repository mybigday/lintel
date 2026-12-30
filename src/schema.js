import schema from '../schema/props.json' with { type: 'json' }

// Prop, opcode, node type and event ids shared with the Rust side (schema/props.json, §3.2).
const enumOf = (names) => Object.fromEntries(names.map((n, i) => [n, i + 1]))

export const OP = enumOf(schema.ops)
export const NODE = enumOf(schema.nodeTypes)
export const EV = enumOf(schema.events)
export const TK = enumOf(schema.transformKinds)
export const PROP = enumOf(schema.props.map((p) => p.name))
export const PROP_TYPE = Object.fromEntries(schema.props.map((p) => [p.name, p.type]))
export const TAG = schema.valueTags
