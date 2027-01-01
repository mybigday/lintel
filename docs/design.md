# Lintel: design

Lintel (`react-native-lintel`) runs React Native apps on the desktop without a browser engine. JS runs the React reconciler in Node. Each commit goes over napi to a Rust addon as one transaction of ops. The Rust render thread owns a retained scene tree. It does Yoga layout, animations, Skia paint (Ganesh on GL), compositor layers and presentation.

This document describes the design. Code comments refer to its section numbers (§N). When this document and the code disagree, the code is right and this document must change.

Platforms: Linux (GTK 3 platform loop, Wayland or X11), Windows and macOS (winit platform loop).

## 1. Packages and bundle

| Item           | Design                                                                                                                  |
| -------------- | ----------------------------------------------------------------------------------------------------------------------- |
| JS package     | `react-native-lintel` (`src/`). It exports a `react-native` compatible API                                              |
| Rust addon     | A napi-rs crate in `native/`. It builds `native/lintel.node`. `LINTEL_ADDON` overrides the path                         |
| Prop schema    | `schema/props.json`: one source for the JS encoder and the Rust decoder (§3.2)                                          |
| Bundler preset | `react-native-lintel/packaging` (`packaging/esbuild.mjs`): Node ESM bundles, aliases and plugins                        |
| Packaging      | `react-native-lintel/packaging/pack` (`packaging/pack.mjs`): packs, bytecode, executable, installers, update feed (§12) |
| Testing        | `react-native-lintel/testing` (app side) and `react-native-lintel/testing/driver` (test side) (§8)                      |
| `Platform.OS`  | `'desktop'` (§9, item 1)                                                                                                |

The bundler preset:

- `react-native` resolves to `src/index.js`. Deep imports (`react-native/Libraries/...`) resolve to a host file in `src/compat/rn/` when one exists, else to a logging stub.
- `reactNativeAliases` sends React Native libraries to their host versions: for example `lottie-react-native`, `rive-react-native`, `react-native-webview`, `expo-gl`, `react-native-webrtc`, `@d11/react-native-fast-image`, `@fugood/react-native-video-player` and `@lunarr/vlc-player` (the host Video), `react-native-linear-gradient`, `react-native-view-shot`: the libraries that draw or need the addon. An app adds its own aliases (`{ ...reactNativeAliases, ... }`), for example for libraries that it implements in plain JS on Node or on the web APIs (§6.6).
- `stubPlugin(libraries)` turns native libraries that the host does not implement into placeholder components. Other libraries get no alias: they use the module registry (§6).
- `svgWebPlugin` makes `react-native-svg` use its web build (§11.2).
- `hostModulesPlugin` turns `react-native-vector-icons`' native module into a stub.
- File extensions: `['.desktop.js', '.js', ...]`. The preset never resolves `.web.js`, because those files use the DOM.

The host does not reuse react-native-web. It implements `StyleSheet` (`create`, `flatten`, `compose`; no CSS), `Animated`, `PanResponder` and the other APIs itself. Press handling is a minimal version of React Native's Pressability: `onPressIn`, `onPressOut`, `onPress` and `onLongPress` (`src/components/touchable.js`).

### 1.1 JS environment shim

React Native code expects the globals of React Native's InitializeCore, not of Node. Two files supply them on the app thread:

- `react-native-lintel/app-thread` (`src/app-thread.js`), the first import of the app entry:
  - `window` and `self` are the global object.
  - `navigator.product` is `'ReactNative'`. `navigator.userAgent` stays Node's, so code can still tell Node from a phone.
  - `requestAnimationFrame` and `cancelAnimationFrame` run on the render thread's frames (§3.1 `onFrame`, `src/apis/frame.js`).
  - `ErrorUtils` (React Native's global error handler), `fetch` of `file:` URLs, `XMLHttpRequest`, `createImageBitmap` and `ImageBitmap`.
  - The web APIs of §6.6 (`src/web/`).
  - The app-thread plumbing of §2 (output, errors, exit).
- `src/compat/env.js`, imported next: `__DEV__`.

| Global                                                                       | How the host supplies it                                                                                |
| ---------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------- |
| `window`, `self`                                                             | The global object                                                                                       |
| `requestAnimationFrame`                                                      | The render thread's frame callback, in step with vsync                                                  |
| `document`                                                                   | Not supplied. Code that needs it gets a `.desktop.js` file or a stub                                    |
| `localStorage`                                                               | Not supplied. An app that needs it sets its own                                                         |
| `Audio`, `FontFace`, `navigator.clipboard`, `navigator.serial`, file pickers | The web APIs of §6.6                                                                                    |
| `AudioContext`                                                               | Not supplied. Audio plays with `Audio`; microphone samples come from `MediaStreamTrackProcessor` (§6.6) |

Helpers that belong to one app (its own globals, polyfills of its framework) live in that app, not in Lintel.

## 2. Process and thread model

One Node process. There is no browser, GPU or renderer process.

| Thread                               | Owner     | Work                                                                                                                                                                                                                                                                             |
| ------------------------------------ | --------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Platform (process main thread)       | Rust      | The window event loop on every OS (macOS requires the main thread for it): GTK 3 on Linux, winit on Windows and macOS. It also owns the OS web views (§11.8). `startApp()` (`src/app.js`) runs it through `runPlatform()`, which blocks until the app thread ends. It runs no JS |
| App (a Node `worker_threads` Worker) | Node      | React, the app, native modules on `main` placement, timers. A commit only packs ops; it does not wait for rendering. The entry imports `react-native-lintel/app-thread` first                                                                                                    |
| Render                               | Rust      | Owns the scene tree. Applies transactions, runs Yoga layout, ticks animations, paints and presents. Paced by the FIFO swap (vsync)                                                                                                                                               |
| Image decode                         | Rust      | Decodes at the display size on worker threads. The render thread uploads the texture                                                                                                                                                                                             |
| Video                                | GStreamer | Decode and conversion threads. On Linux, frames go to the render thread as dmabuf                                                                                                                                                                                                |
| Module workers                       | Node      | `worker_threads` or child processes for heavy native modules (§6.3)                                                                                                                                                                                                              |

The main thread never runs its Node event loop. So the app thread cannot use what a Worker normally routes through its parent. `app-thread.js` handles this:

- stdout and stderr are written to fd 1 and 2 directly.
- Uncaught errors go to `ErrorUtils`. A rejection that nothing handles is a warning, as on React Native.
- `process.exit()` in a Worker ends only the Worker. The exit code goes to `appExit()`, which ends the platform loop; the process then exits with that code. An env cleanup hook (`bindAppThread()`) ends the loop if the app thread dies without its `exit` event.
- `startApp(entry, { restartOnCrash })` can start the app again when the app thread ends without an exit (for example, out of memory): at most 5 times in a row, each within a minute of the start.
- Crash reports (`crashReporter` of `react-native-lintel/app`, as Electron's with `uploadToServer: false`): `crashReporter.start({ directory, extra })` on the main thread, before `startApp`. A monitor process (the same executable with `LINTEL_CRASH_MONITOR`, which the loader checks first; else Node with the addon) writes a minidump of each native crash of the app process (`crash-handler` in the app, `minidumper` in the monitor; on Linux the app lets only the monitor ptrace it) as `<time>-<pid>.dmp`, with `<time>-<pid>.json` (`{ type: 'native', time, extra }`). An app thread that ends without an exit writes only the JSON (`type: 'app-thread'`). The app sends the reports where it wants and deletes them. The monitor ends with the app.
  - WebAssembly: V8 catches the out-of-bounds accesses of WebAssembly code as memory faults, and the crash handler would see them first. With crash reports, Node runs with `--disable-wasm-trap-handler` (V8 checks the bounds in the code): buildPack's `crashReports` puts it into the single executable's `execArgv`; `start` warns without it.

Not available on the app thread: `process.chdir()`, signal handlers and other main-thread-only Node APIs. `child_process.fork`, nested Workers and N-API addons work. Without a display, `runPlatform()` only waits for the exit, and only the offscreen backend works.

A native launcher that embeds libnode (Rust owns the main thread, Node runs on another thread) would remove these limits. It would replace only `src/app.js` and the boot entry (§9, item 2).

**Scheduling rules**

- The render thread runs before other work. On Linux it gets nice -5 (`LINTEL_RENDER_NICE`) and `uclamp.min` 512 of 1024 (`LINTEL_RENDER_UCLAMP_MIN`, 0 = off). The clamp keeps the CPU clock up for a thread that waits for vblank at each frame and looks idle to `schedutil`. It has no effect while the thread sleeps. Windows uses `SetThreadPriority`, macOS a QoS class.
- `process` modules can get a nice value (§6.3).
- When no node is dirty, no animation runs and no new video frame is ready, the render thread sleeps. The GPU does no work.
- Animations and video frame selection use the **predicted present time** (the last vblank plus the frame interval), not the wall clock at frame start.

## 3. JS ↔ Rust interface

### 3.1 API

```ts
// The napi addon (src/native.js loads it)
interface NativeHost {
  // Platform thread (§2)
  runPlatform(): number            // main thread only; returns the app's exit code
  appExit(code: number): void
  bindAppThread(): void
  appThreadCrashed(): boolean

  // One root per process. Waits up to 5 s for the platform loop. Returns 1.
  createRoot(options: {
    width: number; height: number; title?: string; fullscreen?: boolean
    x?: number; y?: number; keepOnScreen?: boolean; maximized?: boolean
    frame?: boolean                // system title bar and borders (default true)
    backend: 'winit' | 'offscreen' // 'winit' is a window on every OS
    scaleFactor?: number
  }): number
  destroyRoot(): void

  // One React commit. It puts the transaction in a channel and returns. It does not block.
  // Returns the transaction sequence number.
  commit(root: number, ops: Uint32Array, nums: Float64Array, strings: string[]): number
  // A direct update outside React (setNativeProps, JS-driven Animated). Same encoding.
  setProps(ops: Uint32Array, nums: Float64Array, strings: string[]): number

  // Component commands (Video play, ScrollView scrollTo, Rive fireState, ...)
  command(tag: number, name: string, args?: Float64Array, strings?: string[]): void
  // Synchronous read of the last layout snapshot (measure, measureInWindow)
  measure(tag: number): { x, y, width, height, pageX, pageY } | null

  // The render thread packs events once per frame and calls this (§3.3).
  setEventHandler(handler: (events: [Uint32Array, Float64Array, string[]]) => void): void
  // requestAnimationFrame: requestFrame() asks for one onFrame call at the next frame, before
  // the transactions are applied, with the predicted present time in ms.
  onFrame(callback: ((presentTimeMs: number) => void) | null): void
  requestFrame(): void

  animationStart(id: number, tag: number, specs: Float64Array): void   // §5
  animationStop(id: number): void
  animationApplyEnd(id: number): void

  registerFont(family: string, path: string, replace?: boolean): void  // FontFace (§6.6)
  registerFontData(family: string, data: Buffer, replace?: boolean): void  // empty + replace: remove

  stats(reset?: boolean): FrameStats                  // §8
  snapshot(path: string): void                        // next frame as PNG
  screenshot(options): Buffer                         // next frame as JPEG or PNG
  captureNode(tag, options): Buffer                   // one subtree, alone (view-shot)

  // Window
  setFullscreen(on?: boolean): boolean
  windowState(): { x?, y?, width, height, maximized, fullscreen }
  startWindowDrag(): void
  focusWindow(): void
  showOpenDialog(options): Promise<...>  // title, directory, multiple, defaultPath, filters

  // Input injection for tests (§8)
  injectPointer(phase, x, y, id?, mods?): void
  injectMouseButton(...): void
  injectWheel(x, y, dx, dy, lines?): void
  injectKey(key: string, text?: string, mods?: number): void
  injectIme(kind: 'preedit' | 'commit', text: string, cursor?: number): void
}
```

`src/index.js` also exports the host APIs that are not in React Native: `NativeAnimation` (§5), `NativeCamera` (§11.6), `NativeImageDecoder`, `getPathForFile` and `webUtils` (§6.6), `render` and `unmount`.

`render(element, options)` (`src/renderer/index.js`) makes the root at the first call. The options are those of `createRoot`.

### 3.2 Op encoding

A transaction has three arrays: `ops` (opcodes and integer arguments), `nums` (numbers) and `strings` (a string table). This struct-of-arrays form needs no JSON and no binary schema.

| Opcode           | Arguments                       | Description                                                                                                                                       |
| ---------------- | ------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------- |
| `CREATE`         | tag, type                       | A node type from the schema: `View`, `Text`, `RawText`, `Image`, `Video`, `Lottie`, `Svg`, `ScrollView`, `TextInput`, `Rive`, `WebView`, `GlView` |
| `SET_PROPS`      | tag, count, (propId, valueRef)… | Only changed props. JS flattens the style first                                                                                                   |
| `SET_TEXT`       | tag, strIdx                     | Only for `RawText`                                                                                                                                |
| `APPEND_CHILD`   | parent, child                   |                                                                                                                                                   |
| `INSERT_BEFORE`  | parent, child, before           |                                                                                                                                                   |
| `REMOVE_CHILD`   | parent, child                   |                                                                                                                                                   |
| `DELETE`         | tag                             | Free resources after the subtree is detached                                                                                                      |
| `SET_ROOT_CHILD` | root, child                     | Replace every child of the root with `child` (0: none). Only `clearContainer` uses it                                                             |

- The root is node 1 (`ROOT_TAG`), a View with the window's size. It holds any number of children. Portals (Modal) go to the root, so their views are last and paint over the app.
- JS sends `CREATE` (with the props and initial children of the new node) in the commit that first attaches the instance, not in the render phase. React can throw a render away (Suspense, an error retry); such instances never get a native node.
- Opcodes, node types, event types, transform kinds and `propId` are 1-based indexes into the lists of `schema/props.json`. `src/schema.js` reads it; `native/build.rs` generates the Rust side from it. Props are append-only.
- `valueRef` = value tag × 2^28 + payload. Tags: 0 null (reset to the default), 1 number, 2 string, 3 color, 4 percent, 5 transform, 6 bool, 7 auto. For number, color, percent and transform the payload is an index into `nums`; for string, an index into `strings`; for bool, 0 or 1. A color is an RGBA u32 in `nums`.
- A transform in `nums` is `count, (kind, value)…`. Kinds: `translateX`, `translateY`, `scale`, `scaleX`, `scaleY`, `rotate`, `rotateZ`, `rotateX`, `rotateY`. Angles are in degrees.

**Atomicity**: all ops of one transaction apply in the same frame. At the start of each frame, the render thread applies all complete transactions in sequence order. It never applies half of a transaction.

### 3.3 Events

One batch per frame: `ops` (event type and integer fields), `nums` and `strings`, in the same style as §3.2. `src/renderer/events.js` decodes it.

| Event           | ops / nums                                                                 | When                                                                                                                                                                                                                                                                  |
| --------------- | -------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `LAYOUT`        | tag / x, y, w, h                                                           | After layout. Only for nodes with `onLayout`, and only when the values change                                                                                                                                                                                         |
| `TEXT_LAYOUT`   | tag, count, line texts / per line x, y, width, height, ascender, descender | `onTextLayout`                                                                                                                                                                                                                                                        |
| `POINTER`       | phase, pointerId, len, hitPath… / x, y, timestamp                          | Phases: 1 down, 2 move, 3 up, 4 cancel, 5 hover move, 6 leave. hitPath starts at the deepest node. Hover moves come only while the pointer is over a view with `onPointerMove`, `onPointerEnter` or `onPointerLeave` (prop `onHover`), and once more as it leaves one |
| `WHEEL`         | len, hitPath… / x, y, dx, dy (px), timestamp                               | A wheel that no ScrollView on the path takes, when a view on the path has `onWheel`                                                                                                                                                                                   |
| `IMAGE`         | tag, kind (1 load, else error), message / width, height                    |                                                                                                                                                                                                                                                                       |
| `VIDEO`         | tag, kind, message / a, b, c                                               | Kinds: load, progress, end, error, buffer, readyForDisplay                                                                                                                                                                                                            |
| `ANIM_FINISHED` | animId, finished                                                           | §5                                                                                                                                                                                                                                                                    |
| `LOTTIE`        | tag, kind, message / a                                                     | 1 finish (`a`: cancelled), 2 loop, 3 failure                                                                                                                                                                                                                          |
| `SCROLL`        | tag, kind / x, y, content w, h, viewport w, h                              | scroll, beginDrag, endDrag, momentumBegin, momentumEnd. At most one `scroll` per frame and node                                                                                                                                                                       |
| `TEXT_INPUT`    | tag, kind, s1, s2 / a, b                                                   | focus, blur, key, change, select, submit (§4)                                                                                                                                                                                                                         |
| `RIVE`          | tag, kind, s1, s2 / a                                                      | §11.7                                                                                                                                                                                                                                                                 |
| `WEB`           | tag, kind, str / a                                                         | 1 load start, 2 load, 3 message, 4 error (`a`: code) (§11.8)                                                                                                                                                                                                          |
| `RTC`           | strIdx                                                                     | A WebRTC event as JSON (§11.10). Not tied to a node                                                                                                                                                                                                                   |
| `KEYBOARD`      | flags (1 down, 2 repeat), mods, key, code                                  | Every key in the window, also when a TextInput has focus (web `key` and `code` names)                                                                                                                                                                                 |
| `CONTEXT_MENU`  | — / x, y                                                                   | The secondary mouse button was released and no web view took it                                                                                                                                                                                                       |
| `FOCUS`         | focused                                                                    | The window got or lost the keyboard focus (`AppState` `focus` / `blur`)                                                                                                                                                                                               |
| `CLOSE`         | —                                                                          | The user closed the window                                                                                                                                                                                                                                            |
| `FRAME`         |                                                                            | Reserved for debug frame data. Not sent                                                                                                                                                                                                                               |

`onHostEvent(name, fn)` subscribes to the events that are not tied to a node: `close`, `rtc`, `keyboard`, `contextmenu`, `focus`, and `unclaimedpress` (a press that no view took as responder; a window without a frame uses it to start a window drag).

**Rust does the hit test.** It uses layout, transform, `pointerEvents` and the rounded clip. JS runs the React Native responder flow (`onStartShouldSetResponder`, then grant, release, terminate). The touchables turn it into `onPressIn`, `onPressOut`, `onPress` and `onLongPress`. `PanResponder` gives React Native's gesture state (`x0`, `y0`, `dx`, `dy`, `vx`, `vy`, `moveX`, `moveY`). `locationX/Y` are relative to the deepest view, `pageX/Y` to the window. `onPointerMove`, `onPointerEnter`, `onPointerLeave` and `onWheel` (`deltaX`, `deltaY` in px) go to the deepest view on the path that has the prop.

## 4. Components and props

**View**

- Layout (Yoga): `position`, `top/right/bottom/left/start/end`, `width/height` (with %, `auto`), `min/max*`, `flex*`, `align*`, `justifyContent`, `flexWrap`, `margin*`, `padding*`, `border*Width`, `aspectRatio`, `display`, `gap`, `rowGap`, `columnGap`, `direction`.
- Paint: `backgroundColor`, `borderRadius` (and each corner), `borderColor` (and each side), `opacity`, `overflow: hidden` (with the rounded clip), `transform`, `zIndex`, and the shadow props (`shadowColor`, `shadowOpacity`, `shadowRadius`, `shadowOffset`). Borders and shadows are drawn as a browser draws them: per-side colours joined on the corner diagonals, an inner radius that is the outer radius minus the border width, a box shadow outside the border box with blur sigma = `shadowRadius` / 2.
- Behavior: `pointerEvents`, `nativeID`, `testID` (JS only, §8).
- Host extensions: `linearGradient` (`react-native-linear-gradient`: a Skia linear shader in the rounded box), `backdropFilter` (`@sbaiahmed1/react-native-blur`: a Skia backdrop blur cropped to the box, with a tint and an optional alpha gradient).

**Text**

- Nested spans merge into one SkParagraph.
- Props: `fontFamily/fontSize/fontWeight/fontStyle`, `color`, `lineHeight`, `letterSpacing`, `textAlign`, `textDecorationLine`, `numberOfLines`, `ellipsizeMode`, `onTextLayout`.
- A Text with `overflow: hidden` and no `flex` or `flexShrink` gets `flexShrink: 1`, as with react-native-web: a flex item that clips may shrink to its box.
- Inline views (a View in a Text): each is a Yoga root of its own, laid out with no size limit before the main layout. The paragraph holds a placeholder of that size, with its bottom on the baseline, as on iOS and Android. The view is drawn and hit-tested where the paragraph puts the placeholder.
- Fonts: the default families and the fallback order depend on the OS (§9, item 4). The host resolves each (family, style) once with `matchFamilyStyle` and keeps it in a `TypefaceFontProvider`; per-character fallback (CJK, Thai, emoji) goes to the system font manager. App fonts: `registerFont(family, path, { replace })` and `registerFontData`. A family that is registered after text used its name takes effect in the next layout.

**Image**

- `Image` and a FastImage-compatible export (`source.{uri,headers}`, `resizeMode`, `onLoad`, `onError`, `clearMemoryCache`, `clearDiskCache`) use one host component.
- `source.uri`: `http(s)://` (the OS TLS stack and trust store), `file://`, absolute paths, `data:` and `lintel-app:///` (§12.5).
- `resizeMode`: `cover`, `contain`, `stretch`, `center`, `repeat`. `tintColor`.
- Decode at the display size. Textures are kept in an LRU cache with the key `(uri, target size)`.
- `blurRadius`, and `imageFilter` (JSON: a 4x5 colour matrix, a blur sigma and its tile mode), drawn as Skia colour and blur filters cropped to the picture.

**Video** (`native/src/video.rs`, `video_gst.rs`)

- Props: `source`, `paused`, `muted`, `volume`, `loop`, `resizeMode`, `progressUpdateInterval`, and `onLoad`, `onProgress`, `onEnd`, `onError`, `onBuffer`, `onReadyForDisplay`. Ref methods go through `command()`: `play`, `pause`, `stop`, `seek(position)`, `resume`.
- Pipeline: GStreamer `playbin3` → `appsink`. The paths, in order of preference:
  - dmabuf RGBA (Linux with `vapostproc`): EGLImage → GL texture → a borrowed Skia image. No copy.
  - YUV dmabuf (Linux): the decoder's NV12 planes imported as two textures; Skia converts to RGB while it draws. No copy and no upload.
  - YUV: NV12 or I420 in system memory; the planes are uploaded; Skia converts (BT.601, BT.709, BT.2020, limited or full range from the caps).
  - Copy: RGBA in system memory from `videoconvert`. Always used offscreen, on Windows and on macOS. `LINTEL_VIDEO_PATH` (`copy`, `yuv`) forces a path.
- A zero-copy path that fails before its first frame falls back to the next one. Later videos skip it only when the cause is the machine, not the file.
- Frame selection: the newest frame with a PTS not later than the predicted present time.
- Players are built and stopped on threads of their own, so one that blocks does not hold up another video or the render thread. The host restarts a player that stalls before preroll, stops after a seek, or fails after it showed frames (at most once in 5 s; a sooner error goes to JS).
- A codec without an element fails with `onError` at once, with GStreamer's missing-plugin names in the message.

**Lottie** (`lottie-react-native`, `src/components/lottie.js`, `native/src/lottie.rs`)

- Skia's Skottie plays it on the render thread. A worker thread parses the JSON. Each player moves to the predicted present time of the frame, not a JS timer.
- `source` (object, path, `file://`, `http(s)`, or a dotLottie ZIP read with `fflate`), `autoPlay`, `loop`, `speed`, `resizeMode`, `colorFilters`, `textFilters`, `onAnimationFinish(isCancelled)`, `onAnimationLoop`, `onAnimationFailure(message)`; ref `play(start?, end?)`, `pause`, `resume`, `reset`.
- Still frames are not painted: at load, `lottie_changes.rs` finds the frame spans where a value moves or a layer appears. Outside them, the frame loop does not paint or present.
- Expressions are not supported, as in lottie-android and lottie-ios: Skottie plays the keyframes without the expression. Skottie's expression hook gets only the time, not the property's value or its layer, so common expressions cannot run through it.

**ScrollView** (`components/core.js`, `native/src/scroll.rs`)

- A host node `ScrollView` (props `horizontal`, `scrollEnabled`) and a content container View. FlatList and VirtualizedList render through it (no virtualization).
- The offset lives on the render thread. Paint draws the children moved by it, so hit test and `measure` see them where they are.
- A wheel moves the offset at once (a line is 48 px). A drag (touch or mouse) takes the gesture from JS when it moves more than 8 px along the scroll axis; the JS responder gets a cancel. After the release, momentum decelerates as UIScrollView (×0.998 per ms). There is no bounce.
- `scrollTo({x, y, animated})`, `scrollToEnd`, `contentOffset`; FlatList `scrollToOffset`, `scrollToEnd`, `scrollToIndex` with `getItemLayout`. As on React Native, a `scrollTo` runs after the layout of the commits before it. An animated `scrollTo` takes 300 ms (ease in-out).
- Events: `onScroll`, `onScrollBeginDrag`, `onScrollEndDrag`, `onMomentumScrollBegin`, `onMomentumScrollEnd`, `onContentSizeChange`.
- Not done: scroll indicators, `pagingEnabled`, `snapToInterval`, `bounces`, keyboard scrolling, nested scroll views on the same axis, `onResponderTerminationRequest`.

**TextInput** (`components/text-input.js`, `native/src/text_input.rs`)

- The render thread owns the text, the selection, the caret, focus and the IME composition, as the native text view does in React Native. A key edits the text there and shows in the next frame, whatever the app thread does. JS then gets `onKeyPress`, `onChange` (with an event count), `onChangeText` and `onSelectionChange`.
- A value from JS (`text`, with `mostRecentEventCount`) replaces the text only when JS has seen every edit, as React Native's event count does. So a late echo cannot undo keys typed after it. A parent that changes the typed value still wins: the component sends that value again with the current count.
- Props: `value`, `selection`, `placeholder`, `placeholderTextColor`, `maxLength`, `secureTextEntry`, `blurOnSubmit`, `editable`, `multiline`, `selectionColor`, `cursorColor`. Ref: `focus`, `blur`, `clear`, `isFocused`, `setSelection`, `setNativeProps({text})`.
- Editing: grapheme clusters (`unicode-segmentation`), words from the paragraph's ICU breaks, arrows with Shift, Home/End on the visual line, Up/Down that keep the column, select all, the system clipboard, undo and redo (100 steps; typing joins one step until a 1 s pause), double and triple click, Tab between inputs.
- IME: a `GtkIMContext` on Linux, winit's `Ime` on Windows and macOS. The window gets the caret rect for the candidate window. The preedit is drawn underlined and is not sent to JS until it commits.
- Not done: drag of selected text, a context menu, `textAlignVertical`, on-screen keyboard props, right-to-left caret moves.

**Modal and Alert**: `Modal` renders through a portal to the root, so it covers the window. Escape calls the top modal's `onRequestClose`. `Alert` draws a dialog in the scene (`src/apis/alert.js`), because a kiosk often has no window manager for an OS dialog.

**`setNativeProps`**: the ref of a host component has this method. It calls `setProps()`. JS-driven `Animated` uses this path and does not re-render through React.

**Clipboard** (`native/src/clipboard.rs`): text only, through arboard (X11, Wayland with the data-control protocol, macOS, Windows). One handle for the whole process, as X11 needs the owner alive.

## 5. Render-thread animations

`NativeAnimation` (`src/apis/animation.js`, `native/src/anim.rs`) runs animations on the render thread. It is a subset of the Web Animations API: one effect per spec, `fill: 'forwards'`, composite replace, an effect-level easing over linear keyframes.

```ts
interface NativeAnimation {
  start(tag: number, specs: AnimSpec[], options?: { onFinish?: (e: { finished }) => void }): number
  stop(id: number): void // WAAPI cancel: drop the fill values, back to the static props
  applyEnd(id: number): void // write the last keyframe into the static props of the node
}

interface AnimSpec {
  channel: 'transform' | 'opacity'
  keyframes: Array<{ offset?: number; transform?: RNTransform; opacity?: number }>
  easing: { type: 'cubicBezier'; p: [number, number, number, number] } | { type: 'linear' }
  duration: number // ms
  delay?: number // ms
  iterations?: number // Infinity loops
  fill?: 'forwards' | 'backwards' | 'both'
}
```

- The specs cross napi as one `Float64Array`. Per spec: channel, easing kind, the four bezier points, duration, delay, iterations (-1 for Infinity), keyframe count, fill-backwards; then the keyframes (offset and opacity, or offset, pair count and transform pairs).
- Values always hold after the end (fill forwards) until `stop()`. With `fill` `'backwards'` or `'both'`, the first keyframe shows during the delay.
- The animation starts at the predicted present time of its first frame.
- When a finite animation ends, the render thread sends `ANIM_FINISHED`, and `onFinish` runs.
- Rust computes cubic-bezier and linear easings. Other easings (elastic, bounce, springs) must be sampled into linear keyframes in JS.
- The render thread does not send animation values back to JS. Animations continue while JS is blocked.

Host instances also have `animate(keyframes, options)`, a subset of `Element.animate`, so web code that drives WAAPI runs here. It takes CSS transform strings and CSS easings, and returns `{ finished, cancel(), effect }`.

## 6. Native modules

### 6.1 Problem

A React Native library calls native code through a module or a native component. On the desktop there is no iOS or Android code to call. Without a common contract, each library needs its own alias, its own error format, its own event delivery and its own worker lifecycle. The library's JS then must change, or a fork must replace it.

### 6.2 Contract

The contract is the React Native module contract. It is not specific to Lintel.

- **Lookup**: `TurboModuleRegistry.get(name)`, `TurboModuleRegistry.getEnforcing(name)` and `NativeModules[name]` resolve from one registry (`src/modules/registry.js`).
- **Shape**: constants through `getConstants()` (also as properties of the module, as legacy `NativeModules` show them), methods that return a Promise (or a value for sync methods), errors with a `code` property, and events through `NativeEventEmitter` (the module has `addListener` and `removeListeners`).
- **Name and signatures** come from the library's own spec (its `NativeXxx` TurboModule spec, or its `NativeModules` use). The library's JS runs without change.
- **Native components**: `requireNativeComponent(name)` and `codegenNativeComponent(name)` resolve components that host modules register (`registerNativeComponent`). Other names give an empty View.

**Rule: implement the module, not an alias.** An alias is an exception, for libraries whose JS has hard iOS or Android code paths, or that need a host node (§4).

### 6.3 Authoring API

```js
import { defineNativeModule, codedError } from 'react-native-lintel/modules'

export default defineNativeModule({
  name: 'RNDeviceInfo',            // the name the library looks up
  placement: 'main',               // 'main' | 'worker' | 'process' | 'rust'
  constants: () => ({ ... }),
  events: ['batteryLevelDidChange'],
  methods: ({ emit, worker }) => ({
    getUniqueId: async () => ...,
  }),
  // worker: new URL('./device.worker.js', import.meta.url),  // for 'worker' and 'process'
  // nice: 10,                                               // for 'process'
})
```

`codedError(code, message)` makes an error with a `code` property, as React Native modules reject. `ctx.emit` throws for an event that is not declared in `events`.

| Placement | Runs in          | Use for                                                                       | Call path                                      |
| --------- | ---------------- | ----------------------------------------------------------------------------- | ---------------------------------------------- |
| `main`    | The app thread   | Light, short calls (storage, settings, device info)                           | Direct call                                    |
| `worker`  | `worker_threads` | CPU work that must not block JS (decode, parse, a database)                   | Module RPC over `MessagePort` (§6.4)           |
| `process` | A child process  | Addons that can crash, need isolation, or need their own priority (inference) | Module RPC over the process IPC channel (§6.4) |
| `rust`    | The napi addon   | Capabilities the host owns                                                    | napi                                           |

The registry owns the worker and process lifecycle: the first call starts the worker (lazy start), calls wait for its `ready` message (30 s limit), pending calls reject when it dies, and the next call starts a new one. A `process` module gets its `nice` value (a negative value needs privileges; without them it runs at the default priority). Each module gets one worker or process. Workers and processes end with the host.

An app registers its own modules. Module files that load a worker by URL (`new URL('./x.js', import.meta.url)`) must be in a **module root**, so that a packed build can make each worker a pack entry (§12.5). Lintel's own root is `host` (`src/modules`). An app adds its roots with the same `roots` option in three places: `moduleSourceUrlPlugin` and `moduleEntryPoints` (`packaging/esbuild.mjs`) and `buildPack`'s `modules` option (`packaging/pack.mjs`, with the `workers` list).

### 6.4 Module RPC

The registry talks to `worker` and `process` modules through a small RPC on structured clone (`src/modules/rpc.js`). The caller gets a proxy and calls methods. The worker file exports a class:

```js
// model.worker.js
export default class ModelWorker {
  constructor({ emit }) { ... }
  async load(params) { ... }
  async complete(contextId, params, onToken) { ... }  // onToken is a callback argument
}

// module side
const model = createWorker(new URL('./model.worker.js', import.meta.url), { placement: 'process' })
await model.complete(contextId, params, (token) => emit('onToken', token))
```

**Transport**

| Placement | Transport                                                                                        | Binary data                                                                                       |
| --------- | ------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------- |
| `worker`  | `MessagePort` (structured clone)                                                                 | `transfer(value, list)` moves `ArrayBuffer`s without a copy. `SharedArrayBuffer` for ring buffers |
| `process` | `child_process.fork(..., { serialization: 'advanced' })` (V8 structured clone over the IPC pipe) | Copied once. `Buffer`, typed arrays, `Map`, `Set`, `BigInt`, `Date` keep their type               |

Payloads too large to copy (long audio, images) go as a file path or a shared memory segment.

**Messages**: `call {id, method, args}`, `result {id, value}`, `error {id, error}`, `callback {id, cbId, args}`, `cancel {id}`, `event {name, payload}`, and `ready {error?}` once at start.

**Rules**

- Structured clone drops custom `Error` properties such as `code`. The RPC encodes errors as `{ name, message, stack, code }` and builds an `Error` again on the other side.
- A function argument becomes `{ $cb: cbId }`. The callee gets a stub that sends `callback` messages until the call settles. Long-lived subscriptions use events, not callbacks.
- An `AbortSignal` argument becomes `{ $signal: true }`. An abort sends `cancel`, and the callee gets an `AbortSignal` that the `cancel` aborts.
- Objects that live in the worker are referenced by an ID. There are no remote object stubs, no promise pipelining and no calls back through a stub.
- Both ends come from the same build, so the protocol has no version field.

### 6.5 Built-in modules

Lintel has one built-in module, `WebRTCModule` (`src/modules/builtin/webrtc.js`, §11.10), which `react-native-webrtc`'s alias registers. Other libraries are the app's: it defines their modules (§6.3) and aliases (§1), in plain JS on Node or on the web APIs below. Lintel keeps a library in its own code only when it draws or needs the addon.

### 6.6 Web APIs

Host features that are not drawing have the web's interface (`src/web/`, set as globals by `app-thread.js`), so code written for browsers or Electron renderers runs as it is, and an app writes its adapters for React Native libraries on them.

| API                                                                                                    | Host                                                        | Differences from the web                                                                                                                                                                                                                                                                  |
| ------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `navigator.clipboard` (`readText`, `writeText`)                                                        | arboard (§4)                                                | No permission prompt. No images (`ClipboardItem`)                                                                                                                                                                                                                                         |
| `navigator.permissions` (`query`, `request`), `PermissionStatus`                                       | `AVCaptureDevice` on macOS (`native/src/permissions.rs`)    | `camera` and `microphone` only, else a `TypeError`. `request` (the WICG draft) asks the user if the system did not ask before. Linux and Windows have no prompt: always `granted`. `state` is read when used; no `change` event. macOS ends an app whose `Info.plist` has no `NSCameraUsageDescription` / `NSMicrophoneUsageDescription`|
| `navigator.serial`, `SerialPort` (Web Serial)                                                          | the `serialport` crate                                      | No chooser: `getPorts()` gives every port, `requestPort({ filters })` the first match; with no filter it throws `NotFoundError`. `getInfo()` also has `path`, `manufacturer`, `product`, `serialNumber`. No `setSignals` / `getSignals`. `close()` also closes streams that the app holds |
| `Audio`, `MediaError` (HTMLAudioElement)                                                               | one GStreamer `playbin` per element (`native/src/sound.rs`) | Sources: paths, `file:`, `http(s):`, `data:`, app URLs. `src = ''` frees the player                                                                                                                                                                                                       |
| `FontFace`, `FontFaceSet`, `fonts` (a worker's `self.fonts`)                                           | `registerFont…` (§3.1)                                      | The font file gives the weight and style; the descriptors are not matched                                                                                                                                                                                                                 |
| `window` `keydown` / `keyup` (`KeyboardEvent`), `focus` / `blur`                                       | the `KEYBOARD` and `FOCUS` events (§3.3)                    | Every key in the window, whatever has the focus. `keyCode` is the browser's legacy code                                                                                                                                                                                                   |
| `showOpenFilePicker`, `showSaveFilePicker`, `showDirectoryPicker` and the handles (File System Access) | GTK `FileChooserNative`; rfd on Windows and macOS           | Permissions are always `'granted'`. `createWritable()` writes in place, with no swap file. `getPathForFile(file)` (also `webUtils`, as Electron's) gives a picked file's path                                                                                                             |
| `MediaStreamTrackProcessor`, `AudioData`                                                               | `rtc_track_read` (§11.10)                                   | Audio tracks of `react-native-webrtc`'s `getUserMedia` only. Samples are `s16`, at the track's `sampleRate` and `channelCount` constraints; `copyTo` converts to `f32` and the planar formats                                                                                             |

The committed test `src/web/__tests__/web.test.js` covers the parts that need no device.

## 7. Frame loop (render thread)

```
loop {
  wait(vsync | wakeup)                 // FIFO swap; offscreen: a timer (60 Hz)
  t_present = last_vblank + interval
  call onFrame(t_present)              // only when JS asked for a frame
  apply all complete transactions      // in sequence order, atomically
  tick animations(t_present)
  pick video frames(t_present)
  if layout dirty: Yoga layout → LAYOUT / TEXT_LAYOUT events
  paint dirty layers → composite → present
  flush events → ThreadSafeFunction
  if !dirty && !animating && !video_playing: sleep until wakeup
}
```

- A subtree with a transform or opacity animation gets its own compositor layer, cached as a texture. During the animation, the render thread composites again and does not repaint the content. A node with an animated node below it gets no layer.
- A change drops only the cached layers that hold it: a commit drops the layers of the nodes it changed and of their ancestors; a layout drops those of the nodes whose layout changed; a new Lottie, Rive, video, GL or web frame drops those above its node. A resize, a scale change, a scroll, a caret blink and a loaded image still drop every layer.
- The frame interval: the display's refresh rate, or, when the platform gives none (Wayland), the median of back-to-back FIFO swaps. A frame interval counts as missed only when the frame started less than 2 ms after the last present, so a frame that waited for work is not a miss.
- A driver without swap control (Windows GDI GL 1.1) is paced by the frame timer. Without GL 2, Skia draws in raster and `soft_present.rs` presents through the OS (softbuffer).
- Not done: damage regions (repaint only the dirty area and report it, for example with `wl_surface.damage_buffer`), and explicit sync with the compositor (`linux-drm-syncobj`).

## 8. Testing

**Offscreen backend.** `createRoot({ backend: 'offscreen' })` draws into a Skia raster surface, with no window and no GPU, paced by a 60 Hz timer. It runs on CI machines without a display. Video uses the copy path. GL views (§11.9) draw nothing, and web views show only pages that render in software. Apps usually take a `--backend=offscreen` argument and pass it to `render()`.

- `snapshot(path)` writes the next painted frame as a PNG (it blocks, at most 5 s).
- `stats(reset?)` returns `{ frames, missedVblanks, p50Ms, p99Ms, maxMs, intervalMs, lastApplyMs, lastLayoutMs, lastPaintMs, maxApplyMs, maxLayoutMs, maxPaintMs, maxVideoMs, lastPresentMs, layerHits, layerMisses, firstPresentMs, fontInitMs }`. Frame times are the intervals between swap returns. `LINTEL_TRACE_LONG=1` prints the phases of each missed frame.
- `injectPointer`, `injectMouseButton`, `injectWheel`, `injectKey` and `injectIme` send input as the platform thread does. They work in a window and offscreen.

**App thread stays up.** While a root is mounted, `render()` holds a timer, so the app thread does not end when the app has no timer or socket of its own, as a window keeps a React Native or Electron app alive. `unmount()` releases it. The host's own callbacks do not hold the process.

**Test control channel** (`react-native-lintel/testing`, `src/testing/control.js`). `startTestControl({ exit, commands, port })` connects the app thread to a test driver over TCP on 127.0.0.1. It is opt-in twice: the app must call it (keep the call out of release builds), and the driver must give its port in `LINTEL_TEST_CONTROL`. Without the port the call does nothing. The channel can run any code in the app (`eval`). The socket does not keep the app up.

The protocol is one JSON object per line. The app connects to the driver, so it works the same after a relaunch:

```
app → driver    { "type": "ready" }
                { "type": "done", "id": 3, "data": ... }
                { "type": "error", "id": 3, "data": "message" }
driver → app    { "id": 3, "type": "query", "args": [{ "locator": { "testID": "ok" }, "op": "press" }] }
```

| Command       | Args                | Result                                                                |
| ------------- | ------------------- | --------------------------------------------------------------------- |
| `quit`        |                     | Calls `exit`                                                          |
| `wait-render` |                     | Resolves after the first commit                                       |
| `screenshot`  | `{ path }` (`.png`) | Writes a snapshot                                                     |
| `eval`        | script              | The value, from the app thread's global scope                         |
| `reload`      |                     | Starts the app again as a new process (`relaunch`); it connects again |
| `query`       | `{ locator, op }`   | `op`: `visible`, `count`, `text`, `rect`, `press`                     |
| `pointer`     | `{ phase, x, y }`   | Raw pointer input in logical px                                       |
| `stats`       |                     | `stats()`                                                             |

The app adds commands, or replaces built-in ones, with `commands: { name: (...args) => result }`.

Locators (`src/testing/query.js`) find committed host nodes in place of DOM queries: `{ testID }`, or `{ text }` (a Text whose own text is exactly this). The reconciler keeps each host node's parent and ordered children on the JS side for this. `visible` follows the DOM's `checkVisibility`: laid out with a size, at least partly in the window, and no ancestor with `display: 'none'` or `opacity: 0`. `press` is a real pointer tap at the centre of the first visible match, so the touch path runs as for a user.

**Driver** (`react-native-lintel/testing/driver`, `testing/driver.js`). `LintelApp` starts the app, listens on a free port, and works with any test runner:

```js
const app = new LintelApp({
  command: process.execPath,
  args: ['dist/main.mjs', '--backend=offscreen'],
})
await app.waitRender()
await app.press({ testID: 'login' })
await app.waitFor({ text: 'Welcome' })
await app.close()
```

Methods: `waitReady`, `waitRender`, `exec(type, ...args)`, `query`, `isVisible`, `count`, `textContent`, `rect`, `press`, `waitFor(locator, { visible, timeout, interval })`, `screenshot(path)`, `evaluate(script)`, `reload`, `close`. An exit within `restartWithin` ms of the start (default 10 s) starts the app again, because a cold start can fail once (a display that is not up yet); a later exit is an error. Commands to an app that disconnected reject.

`example/e2e.mjs` is a complete use: it builds the example, starts it offscreen, finds text and test IDs, presses a button through the touch path, runs `eval`, and takes a screenshot (`node --test example/e2e.mjs`).

**Other tests.** `cargo test` runs the Rust unit tests (pack signatures, camera switches and others). The JS tests (`bun test`) include the web API test (§6.6).

## 9. Open decisions

1. **Value of `Platform.OS`**: `'desktop'` now. `Platform.select` takes `desktop`, then the OS name (`Platform.nativeOS`: `linux`, `win32`, `darwin`), then `native`, then `default`. Open: library JS that branches on `Platform.OS` (`'web'`, `'ios'`, `'android'`) can take the wrong branch; each case needs a `.desktop.js` file or a module (§6.2). An alternative is to report the OS name, at the cost of code that cannot tell the desktop host from a browser.
2. **Main thread**: the platform loop takes the process main thread on every OS, and the app runs in a Worker (§2). Open: keep the Worker, or embed libnode in a native launcher to remove the app-thread limits. Rejected: pumping the window loop from the Node event loop (a busy JS thread would stall window events, and OS modal loops would stall JS).
3. **Skia backend**: Ganesh on GL. GL is deprecated on macOS; a Metal backend (`CAMetalLayer`) is the long-term choice there. Vulkan is an option on Linux and Windows.
4. **Fonts**: the split between bundled and system fonts, and the CJK fallback order. Today the host uses system fonts with per-OS default families (`native/src/text.rs`: Linux Noto Sans, Noto Sans CJK TC, DejaVu Sans; Windows Segoe UI, Microsoft JhengHei UI, Arial; macOS Helvetica Neue, PingFang TC, Helvetica). The CJK entry prefers Traditional Chinese glyphs. Open: whether to bundle fonts so that layout is the same on every machine, and how to choose the CJK order (from the locale, or by the app).
5. **Op schema source**: decided. `schema/props.json` is the one source for both sides (§3.2).
6. **Event timing**: `onLayout` comes in a later frame, not in the same tick as the commit (as Fabric reports it). Open: whether to bind it to the commit.
7. **Split the render thread**: one render thread applies, lays out, paints and composites. If a large commit drops animation frames, move apply, layout and paint to another thread and keep animation and compositing on the compositor thread, as Chromium splits its main and compositor threads.
8. **Module RPC**: decided. Our own structured-clone RPC (§6.4), not capnweb. Revisit only when a module needs promise pipelining or object stubs, or the copy cost of `process` is too high.
9. **The pack key in a prebuilt addon**: the pack key slot (§12.5).

## 11. Feature notes

### 11.1 Platforms

The OS-specific code sits behind a few seams: `native/src/os.rs`, `platform.rs` and its `platform/` loops, `window.rs`, `video_dmabuf.rs`, `text.rs`, `webview/`, `webgl.rs`.

| Concern           | Linux                                                                                         | Windows                                                                                              | macOS                                                     |
| ----------------- | --------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------- | --------------------------------------------------------- |
| Window loop       | GTK 3 on the main thread; Wayland or X11, chosen by GTK at run time (`GDK_BACKEND` overrides) | winit on the main thread; the window's handles are taken there (winit gives them to no other thread) | winit on the main thread                                  |
| GL context        | EGL (desktop GL first, GLES where there is none; `LINTEL_GLES=1` asks for GLES first)         | WGL, then EGL; without GL 2, Skia raster presented through GDI                                       | CGL                                                       |
| Web views         | WPE WebKit in the scene, else WebKitGTK over it (§11.11)                                      | WebView2 child window (wry)                                                                          | WKWebView child view (wry)                                |
| WebGL             | EGL or GLX context in the render context's share group                                        | WGL context in the share group                                                                       | CGL context; CGL takes no GLSL ES, so ANGLE may be needed |
| Video zero-copy   | dmabuf → EGLImage                                                                             | Not written (D3D11); copy path                                                                       | Not written (IOSurface); copy path                        |
| Thread priority   | nice and `uclamp.min`                                                                         | `SetThreadPriority`                                                                                  | QoS class                                                 |
| Fonts             | fontconfig                                                                                    | DirectWrite                                                                                          | CoreText                                                  |
| HTTP images       | native-tls: OpenSSL                                                                           | SChannel                                                                                             | Security.framework                                        |
| `Linking.openURL` | `xdg-open`                                                                                    | `rundll32 url.dll,FileProtocolHandler`                                                               | `open`                                                    |

Requirements:

- Node 24 (packs need the exact Node of the build, §12.4). GStreamer 1.20 or newer.
- Linux: GTK 3, GStreamer (base, good, bad, libav; `gstreamer1.0-nice` for WebRTC), OpenSSL 3, `libgles2`. Ubuntu 22.04 is the oldest system that the WPE build (§11.11) targets. The addon links GTK 3, GStreamer and OpenSSL from the system.
- Windows and macOS: a release carries GStreamer's official runtime (§12.9). macOS 12 or newer (the prebuilt addon's deployment target, as Electron's); no minimum Windows version is set yet.

**Linux libraries picked at run time.** The addon links no web engine. The first web view loads one with dlopen: our WPE build in `lib/` next to the addon, else the system's `libWPEWebKit-2.0.so.1` with `libWPEBackend-fdo-1.0.so.1`, else `libwebkit2gtk-4.1.so.0`, else `libwebkit2gtk-4.0.so.37`. `LINTEL_WEBVIEW_ENGINE=wpe` or `webkitgtk` forces one. The log says which engine and why. Without any, each web view reports `onError` and the rest of the app runs. `webkitgtk-6.0` is the GTK 4 API and cannot load next to GTK 3.

**Windows local testing.** Check Windows changes in a local VM (for example QEMU/KVM with a Windows Server evaluation image) before a long CI run. Notes:

- An SSH session is not the desktop session. To run something on the desktop, use a scheduled task with `/it` (`schtasks /create ... /it /ru <user>`, then `schtasks /run`).
- Keep the repository path short, or `subst` a drive letter to it: Skia's GN writes relative paths, and ninja fails on MAX_PATH.
- Without a GPU driver, Windows has only GDI's GL 1.1, which tests the software path. For GL and WebGL, put Mesa's `opengl32.dll`, `libgallium_wgl.dll` and `dxil.dll` (mesa-dist-win) next to the addon (test only).
- An IME in a VM may not convert synthetic key presses; it needs a real keyboard.

**Build.** `node scripts/build-native.mjs [--prebuilt] [--novideo] [--norive] [--noweb] [--nortc]` (`--prebuilt`: docs/release.md). Skia comes prebuilt from [mybigday/skia-binaries](https://github.com/mybigday/skia-binaries) (`native/.cargo/config.toml`), with the features `gl`, `textlayout`, `skottie` and `svg`; without an archive for the key, skia-bindings builds Skia from source (clang, Python, ninja). ureq uses native-tls, not rustls with aws-lc, so Windows needs no NASM or CMake.

### 11.2 SVG: react-native-svg on Skia

- The bundle uses the web build of `react-native-svg` (`svgWebPlugin`). Its elements call `unstable_createElement(tag, props)` (`src/svg/create-element.js`). The outer `<svg>` is a native `Svg` node with the layout box and the touch events. The elements inside it are JS objects only (`src/svg/nodes.js`).
- At each commit, each changed SVG is written as SVG text (`src/svg/serialize.js`) and sent as the prop `svgXml`, only when the text changed. Skia's SVG module parses it; the node records a picture for its size and draws it each frame.
- The serializer works around gaps in Skia's SVG module: it normalizes colours (`transparent`, `#rrggbbaa`, `hsl()`), turns `stroke-width` 0 into `stroke="none"`, turns `<ellipse>` and `<line>` into `<path>` (for objectBoundingBox gradients), folds `transform-origin` into `transform`, and keeps CSS text in `style`.
- Images: Skia loads data URIs and local files. The app thread downloads `http(s)` images (`src/svg/remote-images.js`, the last 64 are kept) and writes them as data URIs. An `<image>` without a size gets the size from the image header, as SVG 2 browsers do.
- SVG text uses a `TypefaceFontProvider` with one face per (family, weight, slant), matched once. App fonts work in SVG text.
- Known gaps: `<marker>`, patterns with an objectBoundingBox size, `textPath` positions, `<style>` rules, touch per shape, `toDataURL`.

### 11.5 Live streams

- `@lunarr/vlc-player` is an adapter (`src/compat/vlc-player.js`) on the host Video. It keeps VLC's interface: volume 0 to 100, `mediaOptions` `:network-caching` / `:live-caching` to the source's `latency` (prop `networkCaching`), `autoAspectRatio` or `videoAspectRatio` (prop `videoAspectRatio`, drawn letterboxed), and the ref methods `play(paused)`, `seek`, `position`, `resume`, `clear`.
- A live source does not preroll, so `onLoad` comes with the first frame. `resume` after an end opens the media again: a live stream reconnects, a file plays from the start.
- GStreamer gives the sources: `rtspsrc`, `rtmp2src`, `srtsrc`, `souphttpsrc`, `hlsdemux2`, `dashdemux2`, UDP.

### 11.6 Camera

- `NativeCamera` (`src/apis/camera.js`, `native/src/camera.rs`). Preview: the host Video with the source `camera://<device id>`. A user-facing preview is mirrored.
- Devices: GStreamer's `DeviceMonitor` (`Video/Source`): v4l2 or PipeWire on Linux, Media Foundation on Windows, AVFoundation on macOS. The id is the display name. Desktop cameras have no facing, so the first device serves every type.
- Pipeline: `<source> ! decodebin ! videoconvert ! appsink`, always the copy path, so a photo and a scan read the newest frame on any thread.
- Photo: `takePhoto(tag, { quality, base64 })` encodes the newest frame as a JPEG with Skia into the temp folder and gives `{ width, height, path, uri, base64? }`.
- Barcodes: `scan(tag)` reads codes with `rxing` (a pure-Rust ZXing port) from a grey copy of the frame, at most 1280 px wide. A result is `{ time, type, data, rawData, bounds }` with zbar's type names (`QRCODE`, `EAN13`, ...).
- Fake camera, with Chromium's switches, so test setups made for Chromium work unchanged: `--use-fake-device-for-media-stream` (one camera `fake_device_0`: a moving ball with the time), `--use-file-for-fake-video-capture=<file>` (any file GStreamer decodes, or a still image, in a loop), `--use-fake-ui-for-media-stream` (accepted; it does not answer macOS's permission prompt, which the fake devices do not need).
- Not done: recording, face detection, zoom, torch, focus, mode selection. The device list is read once per mount.

### 11.7 Rive

- Rive's official C++ runtime (`rive-runtime`, MIT), compiled into the addon behind the cargo feature `rive`. `node scripts/fetch-rive.mjs` fetches it and its HarfBuzz, SheenBidi and Yoga forks at pinned commits into `native/third_party/` (not committed).
- Drawing: Rive's `Factory` and `Renderer` interfaces are a small C++ shim (`native/rive/shim.cpp`) that calls Rust (`native/src/rive.rs`), which draws with skia-safe. So no Skia C++ is compiled for Rive, and there is no Skia ABI to keep in step. Feather and the `clockwise` fill rule are not drawn exactly.
- Symbols: Rive renames its HarfBuzz and Yoga with forced-include headers. `build.rs` adds a rename for every `YG*` name that Rive's list misses, so it does not clash with the addon's Yoga.
- Host node `Rive` with one prop, `riveSource` (JSON: url, fit, alignment, autoplay, artboard, animation and state machine names). The render thread loads the file and advances each player to the predicted present time. A settled player asks for no frames.
- JS: `src/components/rive.js` is `rive-react-native` compatible. Ref methods go to `command()`: `play`, `pause`, `stop`, `reset`, `fireState`, `setInputState`, `setTextRunValue`. Events: `onPlay`, `onPause`, `onStop`, `onLoopEnd`, `onStateChanged`, `onRiveEventReceived`, `onError`.
- Pointer events go to the state machines in artboard coordinates; the JS responder still gets them. Hover moves go only to Rive.
- Open-URL events open the URL with the OS default handler (`Linking.openURL`). The app's content decides what a file opens; the host does not filter it.
- Not done: audio, data binding and view models, out-of-band assets.

### 11.8 Web views

- Cargo feature `webview`. Linux: WPE WebKit drawn in the scene, or WebKitGTK over it, chosen at run time (§11.1, §11.11). Windows and macOS: wry 0.58 (WebView2, WKWebView).
- Linux platform loop: GTK 3 (`native/src/platform/gtk_loop.rs`) in place of winit, because wry's child web view works only on X11. The render thread draws into a surface under the GTK widgets: the X child window of a `GtkDrawingArea`, or our own desynchronized `wl_subsurface`. The cargo feature `winit` builds the winit loop on Linux too, to test it there.
- Host node `WebView` with one prop, `webConfig` (JSON: uri or html, user agent, JavaScript on or off, the script before content loads, input on or off). OS views live on the platform thread; the render thread sends each one its page rect when it changes.
- JS: `src/components/webview.js` is `react-native-webview` compatible. The page posts with `window.ReactNativeWebView.postMessage`. `injectedJavaScript` runs after `onLoad`. A failed page load gives `onError` and no `onLoad`. Ref: `goBack`, `goForward`, `reload`, `stopLoading`, `postMessage`, `injectJavaScript`, `requestFocus`.
- `pointerEvents: 'none'` on a WebView lets the pointer reach the scene under it (Linux).
- An OS view (WebKitGTK, WebView2, WKWebView) is a widget over the scene: it is not clipped by ancestors, takes no transform or opacity, and nodes painted over it are under it. It hides while its node has no size or an opacity of 0.01 or less. WPE views (§11.11) do not have these limits.

### 11.9 WebGL2 / three.js

- `expo-gl` is an alias to `src/components/glview.js`. `GLView` makes a context at its first layout and calls `onContextCreate(gl)`. The context's `canvas` is a stand-in for a canvas element: the drawing buffer follows the layout times the pixel ratio until the app sets `width` or `height`. `alpha` makes a transparent buffer.
- WebGL 2 (`src/gl/webgl2.js` over `native/src/webgl.rs`): the JS class is the `WebGL2RenderingContext` API. Each call is one napi function; typed arrays go to Rust without a copy. Rust checks what GL would read or write through a typed array and that vertex and index pointers have a bound buffer, so a wrong call gives an error and not a memory fault.
- The GL context is on the app thread (glutin, glow), in the share group of the render thread's context, current without a surface. On desktop GL, shaders get `#version 330 core` in place of `#version 300 es`; GLSL ES 1.00 shaders are mapped as ANGLE maps them.
- The default framebuffer is ours (RGBA8, multisampled with `antialias`, depth and stencil). `endFrameEXP()` resolves it into one of three textures, fences, and gives the texture to the render thread, which draws it as a Skia image. Each frame costs one GPU copy.
- Images: `createImageBitmap`, `ImageBitmap` and `NativeImageDecoder` decode with Skia on a worker thread. `fetch` takes `file:` URLs, as React Native's fetch does.
- three.js's `WebGLRenderer` runs on this context unchanged. react-three-fiber needs a small Canvas in the app: R3F's `createRoot` rendering into a `GLView` (as `@react-three/fiber/native` does), with pointer input from the responder system and the View's `onPointerMove`, `onPointerLeave` and `onWheel`. three's `ImageLoader` needs the DOM, so such a Canvas loads textures with `fetch` and `NativeImageDecoder`.
- Known gaps: no context on the offscreen backend; WGL and CGL are less tested than EGL; no `takeSnapshotAsync`, camera textures or `toDataURL`; `createImageBitmap` does not crop.

### 11.10 WebRTC

- The host keeps `react-native-webrtc`'s own JS and gives it the native module it calls, `WebRTCModule` (`src/modules/builtin/webrtc.js`), on GStreamer `webrtcbin` (`native/src/rtc.rs`, feature `webrtc`).
- Aliases: `react-native-webrtc` → `src/compat/webrtc.js`, which registers `WebRTCModule` and `RTCVideoView`, then loads the library. Its permission requests, and so `getUserMedia`, use `navigator.permissions` (§6.6).
- `RTCVideoView` is a host Video node with the source `webrtc://<track>`.
- The JS module does what libwebrtc does and `webrtcbin` does not: `negotiationneeded` timing, `track` events before `setRemoteDescription` resolves, ICE candidates held until `setLocalDescription` resolves, remote data channels announced when they open, rollback of a local offer on a glare, and `replaceTrack` without renegotiation.
- Rust: a local track is a capture pipeline (the camera of §11.6, or a microphone at the asked `sampleRate` and `channelCount`, 8 to 48 kHz, 1 or 2 channels; the encoder resamples for the peer; a fake tone with `--use-fake-device-for-media-stream`). A peer is a pipeline with `webrtcbin` (`max-bundle`; STUN and TURN servers; `iceTransportPolicy` relay). Senders encode VP8 (payload type 96) and Opus (111). Received media goes to `decodebin`. Data channels carry text and binary messages. Async results come through the `RTC` event (§3.3). `LINTEL_AUDIO_SINK` replaces the audio sink (tests use `fakesink`).
- `rtc_track_read` sends an audio track's samples to `MediaStreamTrackProcessor` (§6.6) from the same capture, so the microphone opens once.
- Known gaps: `getStats` gives no reports; `restartIce` only asks for a new offer; `getDisplayMedia` is not supported; codec preferences, `setParameters`, simulcast and bandwidth limits are not applied (a remote H.264-only offer gets no video).
- Dependencies: `webrtcbin` (plugins-bad), the libnice plugin, `vp8enc`/`vp8dec`, `opusenc`, DTLS, SRTP and SCTP. `build-native.mjs --nortc` builds without WebRTC.

### 11.11 Web views on WPE WebKit (Linux)

On Linux, web views use WPE WebKit drawn by our compositor when it is there. Reasons: an OS view cannot be clipped, transformed or blended with the scene; the scene's frame schedule should drive the pages; WebKitGTK 4.1 is not on every system.

- Code: `webview.rs` holds what the engines share and chooses the engine; `webview/os.rs` is the OS view (WebKitGTK on Linux, wry elsewhere); `webview/wpe.rs` is WPE; `web_frames.rs` is the render thread's side.
- Frames: libwpe with the exportable backend of WPEBackend-fdo, on the render thread's EGL display. A GPU frame comes as an EGLImage, drawn as a borrowed Skia image with no copy. A software frame comes as shared memory, drawn as a raster image. The node clips to its border radius; ancestors' clips, transforms and opacity apply; nodes above it paint over it.
- Frame schedule: the view may draw its next frame when the render thread has submitted a frame that shows the current one, as a Wayland compositor sends frame callbacks. So the page's `requestAnimationFrame` runs at the scene's rate.
- Input: the render thread's hit test gives pointer, button (primary, secondary, middle), wheel and touch events to the view at the top of the path, when the view takes input. A press grabs the pointer until the release and moves the keyboard focus to the view. Keys go to the focused view as X keysyms. Each view gets a `WebKitInputMethodContext`, so the window's input method composes into page fields. The cursor follows WebKit's hit test and the page's CSS `cursor`.
- The views live on the GTK thread, outside the window, so the offscreen backend has them too (software frames only).
- Bridge: `window.ReactNativeWebView.postMessage` calls `window.webkit.messageHandlers.ipc`.
- Our WPE build (`wpe/`): `wpe/build.sh` builds WPE WebKit with libwpe and WPEBackend-fdo on Ubuntu 22.04 into one tarball. `build-native.mjs` with `LINTEL_WPE_DIR` copies its libraries to `native/lib/`; a pack ships the folder as part of the native layer. The tarball also carries the system libraries that older or newer systems lack or name differently (libsoup 3, ICU, libxml2, AVIF). `wpe/patches/relocatable.patch` makes WebKit find its helper processes next to its library. Each bundled library has RUNPATH `$ORIGIN`.
- Sandbox: WebKit's bubblewrap sandbox binds only the system's library folders, so the addon adds `lib/` to it (read-only). Where bubblewrap cannot run (no unprivileged user namespaces), WebKit would stop the whole process, so the addon checks it first and does not start WebKit: each view gives `onError` with the reason and stays empty, and the app goes on. The addon never turns the sandbox off. An app that accepts web content without it sets WebKit's own switch, `WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS=1`, in the environment or in `process.env` before its first web view.
- Not done: smaller builds (ICU data, link-time trimming); fractional scale (GTK 3 gives a whole scale); GPU frames in the offscreen backend.

## 12. Packaging, code protection and updates

### 12.1 Goals

- **G1, no JS source in the app.** The app ships V8 bytecode, not JS text.
- **G2, tamper detection.** The host does not run app code or files that differ from the release.
- **G3, one unit to update.** The updater replaces one signed pack (§12.6).

Not a goal: secrecy. Code that runs on the user's machine can be read with enough work: V8 bytecode has public decompilers, and a decryption key would be on the machine too. G1 only makes reading much more costly than minified JS. G2 is a real guarantee, as far as the OS code signing of the executable and the addon reaches (§12.5).

### 12.2 Layout of an installed app

```
<exeName>[.exe]       Node single executable (SEA): Node and the loader. Code-signed.
resources/app/        The app folder (macOS: <Name>.app/Contents/{MacOS,Resources/app}).
  lintel.node         The addon: holds the pack public key and checks the pack. Code-signed.
  app.pack            Signed: the bytecode of every JS entry, and the hashes of the files below.
  *.png, *.ttf, ...   Assets, at the names their lintel-app:/// URIs give.
  node_modules/       Only native addons and their loaders.
  lib/                Linux: our WPE build (§11.11).
  gstreamer-1.0/ ...  Windows: the GStreamer runtime (macOS: in Contents/Frameworks, §12.9).
```

### 12.3 Pack format (version 1)

```
"BRKPACK1" | u32 LE index length | index (JSON, UTF-8) | blobs | Ed25519 signature (64) | "BRKSIG01"
```

The signature is over the SHA-256 of every byte before it. So the addon checks the pack as a stream, and a process reads only the entries it runs. Each entry has its own SHA-256 in the index, checked again at each read, so an entry cannot be swapped after the check. The index:

```js
{
  version: 1,
  appVersion: '1.2.0',
  node: '24.13.0',          // process.versions.node of the build: the bytecode needs the same V8
  main: 'boot.mjs',         // the entry the loader runs on the main thread
  binaries: 'size',         // or 'os-signed' (§12.9)
  base: '<sha256>',         // the native layer's id (§12.10)
  entries: {                // JS entries, as V8 code cache of a CommonJS wrapper
    'boot.mjs': { offset, size, sourceLength, lines, sha256, sourceSha256 },
    'app.mjs': { … },
    'host/modules/rpc-runner.js': { … },
    '<root>/modules/<worker>.js': { … },
  },
  files: {                  // files outside the pack, by path from the app folder
    'logo-SNB6QSVL.png': { size, sha256 },
    'lintel.node': { size, sha256, native: true, base: true },
    'node_modules/<pkg>/…': { size, sha256, native?, base: true },
  },
}
```

### 12.4 Bytecode

- The build bundles each entry as CommonJS (esbuild, `packOptions`), compiles it with `vm.Script` and `--no-lazy` (every function is compiled, so V8 never needs the source later), and keeps `script.createCachedData()`. It must run on the Node of the release, because V8 rejects a cache from another version or other flags.
- The loader makes a `vm.Script` with a placeholder source of the same length (V8 checks the length, not the text) and the cached data. If V8 rejects the cache (`cachedDataRejected`), the host stops with an error. It sets `--no-flush-bytecode`, so V8 never drops compiled code that it would have to compile again from the placeholder.
- Stack traces: the placeholder has the source's line breaks (`lines`: the line lengths, LEB128 in base64), so the frames of the bytecode give the bundle's lines and columns, and a source map of the bundle applies. The bundle's own text does not ship. A pack without `lines` gives every frame on line 1.
- Effects: `Function.prototype.toString()` returns the placeholder text, so libraries that read function source break. String literals and names stay readable in the bytecode.
- No top-level `await` in an entry: the wrapper is CommonJS.

### 12.5 Loading and the chain of trust

- Packages load from the installed app folder only, as in a packaged Electron app: a package name that the app's code asks for and that Node finds outside the folder (a `node_modules` above it, such as `/tmp/node_modules` above a mounted AppImage, or `NODE_PATH`, or the home folder) is not found. The loader sets this in each thread (`module.registerHooks`). A path or URL loads as it is. So the app folder must hold every package the code loads at run time (`externals`): that is the app's part.
- The loader (`src/pack/boot.cjs`, in the executable) loads the addon. `packOpen(path)` checks the signature with the public key in the addon's pack key slot, checks every file in `files`, and keeps the pack open. A failure stops the start. `packRead(name)` gives an entry's bytes.
- Files are checked by size and SHA-256. Native code (a file with an ELF, Mach-O or PE header, marked `native: true`) is checked by size only: the OS code signing covers it on macOS and Windows, and hashing large native packages would cost each start. `LINTEL_PACK_FULL_CHECK=1` hashes it too; the updater always does. Files are hashed on several threads (at most 8) while another thread checks the signature. The native packages are copied with a filter (binaries, JS, JSON, and files with a native header), so their C/C++ sources and docs are not in the app.
- `import.meta.url` in a packed entry is the entry's place in the app folder, as it is in `dist/` without a pack. `startEntryWorker`, `forkEntry` and `importEntry` (`src/pack/entries.js`) take such a URL: in a packed app it is a pack entry, else a file. App files are `lintel-app:///<name>` URIs, which the addon and `src/pack/app-uri.js` resolve in the app folder.
- Every thread and process of the app starts through the loader with an entry name: the app thread (Worker), other Workers, and the module processes (`fork` of the executable with the entry name in `LINTEL_PACK_ENTRY`).
- Externals (`require` of native addons) resolve from the app folder's `node_modules`, whose files the pack lists.
- The chain: OS code signing (macOS, Windows; on Linux the package signature) covers the executable and the addon; the addon covers the pack; the pack covers the other files.
- Keys (`packaging/pack-key.mjs`, `native/build.rs`): the builder signs with `LINTEL_PACK_PRIVATE_KEY` (PKCS#8 PEM text or a path), else with a development key that it makes in `LINTEL_PACK_KEY_DIR`, else `.pack-keys/` in the working folder (never committed). Without a key the addon opens no pack. The loader warns when it trusts the development key.
- The pack key slot: 64 bytes in the addon, a marker (`LINTEL:PACK-KEY-SLOT:V1`), a state byte (0: no key, 1: development, 2: release), padding and the 32-byte public key. The addon reads it as memory (`read_volatile`), not as a constant. A prebuilt addon (`build-native.mjs --prebuilt`) has an empty slot. The builder copies the addon into the app folder and writes the public key of its signing key into the copy (`writeAddonKey`; on macOS it signs the copy ad hoc again), before the OS code signing, which then covers the key. The file size does not change. A build from source can fill the slot with `LINTEL_PACK_PUBLIC_KEY`. The builder does not load the addon: it checks the update feed's manifest signature with Node's Ed25519.

### 12.6 Updates

- An app update that keeps the Node version and the native layer is a new `app.pack` and the changed files, in a version folder of the user's data folder. The loader checks it at each start, and goes back to the earlier version when the new one does not confirm itself (§12.10).
- An update with a new Node or native layer (the bytecode needs the same V8; native code stays under the OS code signing) is a full install.

### 12.7 Build

`buildPack(options)` (`packaging/pack.mjs`) makes the app folder. The app gives its identity (`product`: `name`, `exeName`, `bundleId`, `icon`, `updates`, `feed`, and installer names), its bundles (`bundle(outdir)` with `packOptions`), its `main` entry, its `externals` and its `modules` (§6.3). `filter({ path, from, package, included })` decides which files go into the app: each bundle output (`from: 'bundle'`, a pack entry or an asset) and each file or folder of a copied package (`from: 'package'`); `included` is Lintel's choice (for a package: the files that run). Every file of the app folder is in the pack's index and checked at start, so a file that is not wanted must stay out of the folder, not out of the index. `hooks` are called at each stage, as electron-builder's, with the context `{ platform, arch, version, product, outDir, appDir }` and the fields of the stage: `afterBundle` (`buildDir`: the bundles, before bytecode), `afterAppFolder` (the app folder has all its files, before they are indexed, signed and packaged: as `afterPack`, for example to delete a native package's builds for other systems), `afterExecutable` (`exePath`, with `sea`, before signing and installers), `afterSign` (`bundleDir`, with `mac`: signed and notarized, before the zip and disk image), `afterArtifact` (`path`, `kind`: each AppImage, NSIS installer, zip and disk image, after `signInstaller`, before the feed hashes it) and `afterAll` (`result`, at the end). Options: `sea`, `osSigned`, `appImage`, `nsis`, `signInstaller`, `mac`, `previous`, `feed`, `installer`, `version`. A build without `sea` runs as `node <app>/boot.cjs [args]`, for development.

### 12.8 Loader settings

The loader reads `boot.json`: `appVersion`, `updates` (the update folder under the home folder) and `feed` (the update feed URL). In the executable it is a SEA asset, so it is covered by the executable's signature; without the executable it is a file next to `boot.cjs`.

### 12.9 Single executable and release signing

- `sea: true` makes the executable: a copy of the building Node with `boot.cjs` injected as its main script (Node SEA, `postject`), and the app folder at `resources/app` next to it (`Contents/Resources/app` in a macOS bundle). Worker threads load the loader from the SEA asset `boot.cjs`. Forks run the executable again with the entry name in `LINTEL_PACK_ENTRY`; the loader removes the module path that Node puts in `argv[2]`.
- Node's options in the executable: `NODE_OPTIONS` and command-line options such as `--require` and `--inspect` do not apply (`execArgvExtension: 'none'`). `nodeCliInspect`, as Electron's fuse of this name: whether the SIGUSR1 signal starts Node's inspector in the running app, which lets a process of the same user run any code in it. Default true, as in Electron and Node; `nodeCliInspect: false` builds the executable with `--disable-sigusr1`.
- In the executable, nothing from the environment chooses code: the app folder comes from the executable's place, the addon from the app folder (`LINTEL_ADDON` and `LINTEL_APP_DIR` are ignored), and `execArgvExtension: "none"` stops `NODE_OPTIONS` and command-line options (`--require`, `--import`, V8 flags). This is what Electron's `RunAsNode` and `EnableNodeOptionsEnvironmentVariable` fuses do.
- Native code and code signing: the pack is built before the release signs the app. macOS codesign writes its signature into every Mach-O file, so their sizes change. `osSigned` (the default for `sea` on macOS) writes `"binaries": "os-signed"` into the signed index, and the addon then checks only that native files exist; everything else is still checked by size and SHA-256. Non-Mach-O files keep their bytes.

  | Platform | Signing                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
  | -------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
  | macOS    | `mac: true` (`packaging/mac-release.mjs`): `@electron/osx-sign` with the hardened runtime and the entitlements. The default ones are what V8 needs and no more: `allow-jit` and `allow-unsigned-executable-memory`. Library validation stays on: the release signs every binary of the bundle with its own identity, so they load, and a library with another signature or none does not (an injected one, for example). `mac: { entitlements }` changes them, as electron-builder's `mac` settings: the path of a plist takes their place, an object goes over them (`false` takes one away), a function gives the entitlements of each signed file; `hardenedRuntime` and `optionsForFile` (the osx-sign options of one file) are there too. An app that loads a library from outside the bundle adds `disable-library-validation`; one that uses the camera or the microphone adds theirs. Then `@electron/notarize`, then a zip (the update installer) and a disk image. The identity comes from `CSC_LINK` and `CSC_KEY_PASSWORD`, notarization from `APPLE_ID`, `APPLE_APP_SPECIFIC_PASSWORD` and `APPLE_TEAM_ID`. Without them the bundle keeps an ad-hoc signature. Build with `osSigned` |
  | Windows  | `nsis: true`: electron-builder's NSIS target on the executable's folder (`prepackaged`: it does not change the executable). `signInstaller` signs the installer before the feed takes its hash. The files inside do not change, so `"binaries": "size"` is right; if a release signs the inner PE files too, build with `osSigned`. Building on Linux or macOS needs Wine                                                                                                                                                                          |
  | Linux    | `appImage: true`: an AppImage, not signed. The pack signature is the only check                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |

- GStreamer runtime (`packaging/gstreamer-runtime.mjs`): Windows and macOS users do not have GStreamer, so a release carries the official build: the plugins the host uses, only the libraries that the addon and those plugins import (read from PE import tables or Mach-O load commands), libsoup, and GIO's TLS module. Windows: the libraries next to the addon, plugins in `gstreamer-1.0/`, part of the native layer. macOS: libraries in `Contents/Frameworks`, plugins in `Contents/Resources/gstreamer-1.0` (codesign takes folders in `Frameworks` and `PlugIns` for bundles), with rpaths set. `os::gst_init` points GStreamer at the bundled plugins only, with its own registry file and no plugin scanner process, so a release never mixes in the machine's GStreamer.
- Bytecode is made by the Node in the executable, so each platform and architecture builds its own pack on its own machine (or under emulation for another architecture).
- What the chain covers: on macOS, the signed executable (loader, fixed addon path, no `NODE_OPTIONS`) → the addon (signed, in the bundle seal) → the pack key → every file. On Windows and Linux the executable inside the install folder is not signed, so whoever can write that folder can replace it; the pack still refuses a changed JS entry, asset or package file, and it is what the updater checks.

### 12.10 Updater

- Where updates go: `<home>/<updates>/<version>/` (the loader setting `updates`), not the install folder: an AppImage is read-only, and `Program Files` or a signed macOS bundle should not change. An update folder has `app.pack` and the app's own files only.
- The native layer stays in the install folder. The builder marks the addon, `lib/`, `node_modules/` and the Windows GStreamer runtime `base: true`. The addon finds those files in the install folder (`packOpen(path, full, baseDir)`), and the loader resolves packages there, also when an entry runs from an update. So all native code is the code that the OS signing covers, and an update cannot bring its own addon (which would bring its own key). The index `base` is a SHA-256 over the native layer's names, sizes and hashes; an update with another `base` or another Node is a full install.
- The feed (`feed: <folder>`), per platform: `<platform>-<arch>/latest.json` and `<platform>-<arch>/<version>/` with `app.pack`, the files and (with `installer`) the full installer. `latest.json` holds a manifest `{ version, node, base, pack: { size, sha256 }, installer?: { file, size, sha256 } }` as text and its Ed25519 signature with the pack key. The updater checks it with the installed addon (`verifyManifest`) before it reads it. The pack must have the manifest's hash and pass its own signature.
- Delta downloads: V8's code cache is not deterministic, so `previous` reuses the earlier bytecode of each entry whose source (`sourceSha256`) and Node did not change (esbuild's output is deterministic). `previous: 'feed'` takes the last release from the feed, checked as the updater checks it. The updater asks for `app.pack` by HTTP ranges (the header, the index, each entry the running pack does not have, the signature) and copies the other entries from the running pack. A server without ranges gets one full download.
- `src/pack/updater.js` (app thread): `checkForUpdate(feed)` gives `{ version, currentVersion, kind: 'pack' | 'full' }` for a newer version, or null. `downloadUpdate(feed, info)` downloads into `<version>.partial/`, checks the pack hash and signature (`packInspect`), copies the files whose hash the running version has, downloads the others, checks every file against the signed index (native code too), renames the folder and marks it pending. A file name that would leave the folder stops the download.
- The loader chooses at each start: the pending update (at most 2 starts), the current one, then the installed app. A candidate must have this Node, be newer than the installed app, and pass `packOpen` with the installed addon; else the next one starts, with a warning. Threads and forks take the folder that the main process chose (`LINTEL_APP_DIR`, checked again). `confirmStarted()` makes the pending update current, keeps the previous one and removes older folders. A pending update that does not confirm itself in 2 starts is dropped and marked failed, and that version is not offered again.
- Full installs: `downloadInstaller(feed, info)` downloads and checks the manifest's installer; `installFull(file)` hands it to the platform, and the app exits. Linux: the new AppImage takes the place of `$APPIMAGE` and starts with the same arguments. Windows: the NSIS installer runs with `/S --updated --force-run`, as electron-updater runs it. macOS: `ditto` unpacks the zip, the new bundle takes the place of the running one, and `open -n` starts it.
- `relaunch(args)` starts the app again (also without a pack: the same Node and main module).
- No downgrade guard between updates, by decision: someone who can write the user's data folder can also rewrite any record a guard keeps there. From the feed side a downgrade is refused: `checkForUpdate` takes only a signed manifest whose version is newer than the running one.
