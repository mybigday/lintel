import { createRequire } from 'node:module'

import { resolveAddon } from './addon-path.js'

// The napi addon (addon-path.js says where it is found).
export default createRequire(import.meta.url)(resolveAddon())
