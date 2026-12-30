# Lintel

React Native for the desktop, without Chromium. Lintel runs React Native components on Windows,
macOS and Linux. It draws them with Skia and lays them out with Yoga, in a Rust addon for Node.

> Status: in development. The API can change. Prebuilt packages are not published yet: build
> the addon from source (see [Build](#build)).

## Why

- **The JS you have.** The `react-native` API and common community libraries work through
  aliases (see [Compatibility](#compatibility)). A library does not need a Windows or macOS
  port.
- **A native renderer, not a web view.** React commits go to a retained scene in Rust. A render
  thread does layout, paint, animation and composition. Animations made with `NativeAnimation`
  run there and do not wait for JS.
- **One thread model on every OS.** The platform loop owns the main thread. The app runs in a
  Node worker. The render thread is Rust.
- **Video without copies.** GStreamer decodes video. On Linux, frames go to Skia as dmabuf
  textures.
- **Ready to ship.** A packed app has bytecode, signed packs, a single executable and an updater
  (see [Packaging](#packaging)).

## How it works

```
main thread    platform loop (GTK on Linux, winit on Windows and macOS)
app thread     Node worker: React, your app, native modules, timers
render thread  Rust: apply ops, Yoga layout, animations, Skia paint, present
```

JS sends each React commit to Rust as one transaction of ops. Events (touch, layout, scroll,
keys) come back as batches. Read [docs/design.md](docs/design.md) for the details.

## Install

```sh
npm install react-native-lintel react
```

`react-native-svg` and `react-native-webrtc` are optional peers: install them only when your app
uses them (see [Compatibility](#compatibility)).

npm installs the prebuilt addon for your platform with it (`react-native-lintel-<platform>-<arch>`:
Linux x64 and arm64 with glibc, macOS x64 and arm64, Windows x64 and arm64). The Linux addon
comes with our WPE WebKit build for web views. At run time the addon needs:

- Linux: GTK 3 and GStreamer 1.20 or newer (with plugins-good, plugins-bad and libav for media).
- macOS: GStreamer's framework in `/Library/Frameworks`, or in the app bundle (the packaging
  copies it there).
- Windows: GStreamer's MSVC runtime on `PATH`, or in the app folder (the packaging copies it).

In CI, `mybigday/lintel/.github/actions/build-deps` with `build: false` installs these.

## Quick start

From a checkout of this repository:

```sh
bun i
node scripts/build-native.mjs          # build native/lintel.node (see Build)
sh example/run.sh                      # the example app, in a window
sh example/run.sh --backend=offscreen --snapshot=example.png   # no window: a PNG
```

An app has two entry files:

```js
// main.js: the main thread
import { startApp } from 'react-native-lintel/app'

startApp(new URL('./app.mjs', import.meta.url))
```

```js
// app.js: the app thread
import 'react-native-lintel/app-thread'
import 'react-native-lintel/src/compat/env.js'

import { createElement as h } from 'react'
import { Text, View, render } from 'react-native'

render(h(View, { style: { flex: 1, padding: 20 } }, h(Text, null, 'Hello')), {
  width: 800,
  height: 600,
  title: 'Hello',
})
```

Bundle both with the esbuild preset in `react-native-lintel/packaging`. It aliases `react-native`
and the supported libraries. See [example/build.mjs](example/build.mjs).

## Compatibility

Components and APIs of `react-native`: View, Text, Image, ScrollView, FlatList, TextInput,
Pressable, the Touchables, Modal, Animated, StyleSheet, Dimensions, PixelRatio, AppState,
Linking, Alert, Keyboard, PanResponder, and others. [docs/design.md §4](docs/design.md) lists
the props.

Libraries with a Lintel version (the esbuild preset aliases them):

| Library | Lintel version |
|---|---|
| react-native-svg | SVG drawn with Skia |
| lottie-react-native | Skottie |
| rive-react-native | the Rive C++ runtime |
| react-native-webview | WPE WebKit or WebKitGTK on Linux, WebView2 on Windows, WKWebView on macOS |
| expo-gl | WebGL2 in the addon (three.js works) |
| react-native-webrtc | GStreamer webrtcbin |
| react-native-video players | GStreamer (`@fugood/react-native-video-player`, `@lunarr/vlc-player`) |
| react-native-view-shot, react-native-blur, react-native-linear-gradient, FastImage | Skia |
| vector icons | font registration in the addon |

Other host features have the web's interface, as globals: `navigator.clipboard`,
`navigator.serial` (Web Serial), `Audio`, `FontFace` and `fonts`, `window` key events,
`showOpenFilePicker` / `showSaveFilePicker` / `showDirectoryPicker`, and
`MediaStreamTrackProcessor` for microphone samples. Code written for browsers or Electron uses
them as it is, and an app adds aliases for other libraries on top of them
([docs/design.md §6.6](docs/design.md)).

Your own native modules use one interface (`react-native-lintel/modules`): a module runs in the
app thread, in a worker, or in a child process, and JS calls it the same way. See
[docs/design.md §6](docs/design.md).

## Testing

- `--backend=offscreen` draws to memory, with no window. It works on CI without a GPU.
- `native.snapshot(path)` writes a PNG. `native.stats()` gives frame times.
- `react-native-lintel/testing` opens a test channel in the app (`startTestControl`), when a
  test driver gives its port. `react-native-lintel/testing/driver` starts the app and drives
  it:

```js
import { LintelApp } from 'react-native-lintel/testing/driver'

const app = new LintelApp({ command: process.execPath, args: ['dist/main.mjs', '--backend=offscreen'] })
await app.waitRender()
await app.press({ testID: 'counter' })
await app.waitFor({ text: 'Pressed 1 times' })
await app.screenshot('counter.png')
await app.close()
```

See [example/e2e.mjs](example/e2e.mjs) and [docs/design.md §8](docs/design.md).

## Packaging

`react-native-lintel/packaging/pack` builds a packed app: the JS as V8 bytecode in a signed
pack, the native packages, and the addon. It can make a single executable (Node SEA), a macOS
app bundle and disk image, and a Windows installer (NSIS). The updater checks a feed, verifies
the signature, and swaps the pack. The packaging writes the public key of the app's pack key into
its copy of the addon (the pack key slot), so a prebuilt addon serves every app. See
[docs/design.md §12](docs/design.md).

## Build

Requirements:

- Node.js 24 and Rust (stable).
- Video, camera and WebRTC: the GStreamer 1.20 (or newer) development packages, with
  plugins-bad for WebRTC. Leave them out with `--novideo` / `--nortc`.
- Linux: GTK 3 development packages. Web views load their engine at run time (WPE WebKit, else
  WebKitGTK), so the build does not need them.
- Skia comes prebuilt from [mybigday/skia-binaries](https://github.com/mybigday/skia-binaries).

```sh
node scripts/build-native.mjs [--prebuilt] [--novideo] [--norive] [--noweb] [--nortc]
```

`native/lintel.node`, when it is there, comes before the prebuilt package; `LINTEL_ADDON` comes
before both. `wpe/build.sh` builds the WPE WebKit that Linux apps ship next to the addon.
[docs/release.md](docs/release.md) says how a version gets to npm.

## License

MIT. See [LICENSE](LICENSE). Third-party components keep their own licenses (Skia, Yoga, Rive,
HarfBuzz, SheenBidi, GStreamer, WPE WebKit).

The Linux prebuilt package and packaged apps include LGPL libraries: our WPE WebKit build, and
GStreamer where the packaging copies it into the app. They are linked dynamically, so they can be
replaced. [wpe/](wpe/) has the WPE WebKit build: its script, the upstream releases it downloads, and our
patches.
