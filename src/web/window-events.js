// `window` events, as a web page gets them: `keydown` and `keyup` (KeyboardEvent) for every key
// in the window, whatever has the focus, and `focus` / `blur` when the window gets or loses the
// keyboard focus. `window` is the global object (app-thread.js), so the global object gets
// addEventListener, removeEventListener and dispatchEvent.
import { onHostEvent } from '../renderer/events.js'

// Modifier bits of the keyboard event (native/src/text_input.rs).
const MOD = { shift: 1, ctrl: 2, alt: 4, meta: 8, capsLock: 32 }

// Keys whose keyCode follows the physical key (as Chromium's US-layout codes).
const BY_CODE = {
  Semicolon: 186,
  Equal: 187,
  Comma: 188,
  Minus: 189,
  Period: 190,
  Slash: 191,
  Backquote: 192,
  BracketLeft: 219,
  Backslash: 220,
  BracketRight: 221,
  Quote: 222,
  IntlBackslash: 226,
  NumpadMultiply: 106,
  NumpadAdd: 107,
  NumpadSubtract: 109,
  NumpadDecimal: 110,
  NumpadDivide: 111,
}
const BY_KEY = {
  Backspace: 8,
  Tab: 9,
  Enter: 13,
  Shift: 16,
  Control: 17,
  Alt: 18,
  Pause: 19,
  CapsLock: 20,
  Escape: 27,
  ' ': 32,
  PageUp: 33,
  PageDown: 34,
  End: 35,
  Home: 36,
  ArrowLeft: 37,
  ArrowUp: 38,
  ArrowRight: 39,
  ArrowDown: 40,
  PrintScreen: 44,
  Insert: 45,
  Delete: 46,
  Meta: 91,
  ContextMenu: 93,
  NumLock: 144,
  ScrollLock: 145,
  AudioVolumeMute: 173,
  AudioVolumeDown: 174,
  AudioVolumeUp: 175,
}

/** The legacy `KeyboardEvent.keyCode` of a web `key` and `code`. */
export const keyCodeOf = (key, code) => {
  // The digit row by its key (also with Shift); the keypad only as digits (Num Lock on), else
  // it is End, ArrowDown and so on.
  const digit = /^(Digit|Numpad)(\d)$/.exec(code)
  if (digit?.[1] === 'Digit') return 48 + Number(digit[2])
  if (digit && key === digit[2]) return 96 + Number(digit[2])
  if (/^F([1-9]|1\d|2[0-4])$/.test(key)) return 111 + Number(key.slice(1))
  if (BY_KEY[key]) return BY_KEY[key]
  // A letter of the layout (Chromium on Linux), else the US-layout letter key.
  if (/^[a-z]$/i.test(key)) return key.toUpperCase().charCodeAt(0)
  if (/^Key[A-Z]$/.test(code)) return code.charCodeAt(3)
  return BY_CODE[code] ?? 0
}

const LOCATION = { Left: 1, Right: 2 }

export class KeyboardEvent extends Event {
  constructor(type, init = {}) {
    super(type, init)
    this.key = init.key ?? ''
    this.code = init.code ?? ''
    this.location = init.location ?? 0
    this.repeat = !!init.repeat
    this.isComposing = !!init.isComposing
    this.shiftKey = !!init.shiftKey
    this.ctrlKey = !!init.ctrlKey
    this.altKey = !!init.altKey
    this.metaKey = !!init.metaKey
    this.keyCode = init.keyCode ?? keyCodeOf(this.key, this.code)
    this.which = this.keyCode
    this.charCode = 0
    this._capsLock = !!init.modifierCapsLock
  }

  getModifierState(name) {
    return (
      {
        Shift: this.shiftKey,
        Control: this.ctrlKey,
        Alt: this.altKey,
        Meta: this.metaKey,
        CapsLock: this._capsLock,
      }[name] ?? false
    )
  }
}

const MODIFIER_KEY = { Shift: 'shiftKey', Control: 'ctrlKey', Alt: 'altKey', Meta: 'metaKey' }

// A host keyboard event ({ down, repeat, key, code, mods }) as a KeyboardEvent.
const keyboardEvent = ({ down, repeat, key, code, mods }) => {
  const init = {
    key,
    code,
    repeat,
    location: code?.startsWith('Numpad') ? 3 : (LOCATION[/(Left|Right)$/.exec(code)?.[1]] ?? 0),
    shiftKey: !!(mods & MOD.shift),
    ctrlKey: !!(mods & MOD.ctrl),
    altKey: !!(mods & MOD.alt),
    metaKey: !!(mods & MOD.meta),
    modifierCapsLock: !!(mods & MOD.capsLock),
    cancelable: true,
  }
  // As a browser: a modifier key's own flag is set on its keydown and clear on its keyup (the
  // platform reports the state from before the key).
  const own = MODIFIER_KEY[key]
  if (own) init[own] = !!down
  return new KeyboardEvent(down ? 'keydown' : 'keyup', init)
}

const target = new EventTarget()
let installed = false

export const installWindowEvents = () => {
  if (installed) return
  installed = true
  globalThis.KeyboardEvent ??= KeyboardEvent
  globalThis.addEventListener = target.addEventListener.bind(target)
  globalThis.removeEventListener = target.removeEventListener.bind(target)
  globalThis.dispatchEvent = target.dispatchEvent.bind(target)
  onHostEvent('keyboard', (ev) => target.dispatchEvent(keyboardEvent(ev)))
  onHostEvent('focus', (focused) => target.dispatchEvent(new Event(focused ? 'focus' : 'blur')))
}
