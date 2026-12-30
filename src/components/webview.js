// react-native-webview on the native host: the `WebView` host node. The view itself is an OS
// web view (WebKitGTK, WebView2, WKWebView) that the platform thread keeps at the node's layout
// box, over the scene (native/src/webview.rs). The page API follows react-native-webview:
// `window.ReactNativeWebView.postMessage` and a
// `message` event on `window` for `postMessage`. Builds without the `webview` feature show an
// empty box.
import {
  createElement as h,
  forwardRef,
  useCallback,
  useImperativeHandle,
  useMemo,
  useRef,
} from 'react'

const WebView = forwardRef((props, ref) => {
  const {
    source,
    userAgent,
    javaScriptEnabled = true,
    domStorageEnabled: _domStorageEnabled,
    injectedJavaScript,
    injectedJavaScriptBeforeContentLoaded,
    onLoad,
    onLoadStart,
    onMessage,
    onError,
    containerStyle,
    style,
    pointerEvents,
    ...rest
  } = props
  const inner = useRef(null)
  const loaded = useRef(false)
  // Messages and scripts from the app wait for the page to finish loading, as in Electron.
  const pending = useRef([])

  const uri = source?.uri
  const html = source?.html
  const webConfig = useMemo(
    () =>
      JSON.stringify({
        uri,
        html,
        userAgent,
        javaScriptEnabled,
        injectedJavaScriptBeforeContentLoaded,
        // The view is over the scene, so nodes over it cannot catch its input: 'none' makes
        // the view itself pass the pointer to the scene under it.
        input: pointerEvents !== 'none' && pointerEvents !== 'box-none',
      }),
    [uri, html, userAgent, javaScriptEnabled, injectedJavaScriptBeforeContentLoaded, pointerEvents],
  )

  const command = useCallback((name, strings) => inner.current?.command(name, null, strings), [])
  const send = useCallback(
    (name, value) => {
      if (loaded.current) command(name, [value])
      else pending.current.push([name, value])
    },
    [command],
  )

  useImperativeHandle(
    ref,
    () => ({
      goForward: () => command('goForward'),
      goBack: () => command('goBack'),
      reload: () => command('reload'),
      stopLoading: () => command('stopLoading'),
      // The data goes as JSON: the page gets the value, as with Electron's structured clone.
      postMessage: (data) => send('postMessage', JSON.stringify(data ?? null)),
      injectJavaScript: (code) => send('injectJavaScript', String(code)),
      requestFocus: () => command('requestFocus'),
      clearHistory: () => command('clearHistory'),
    }),
    [command, send],
  )

  const handleLoadStart = (event) => {
    loaded.current = false
    onLoadStart?.(event)
  }
  const handleLoad = (event) => {
    loaded.current = true
    onLoad?.(event)
    if (injectedJavaScript) command('injectJavaScript', [injectedJavaScript])
    for (const [name, value] of pending.current.splice(0)) command(name, [value])
  }

  return h('WebView', {
    ...rest,
    ref: inner,
    style: [{ flex: 1, overflow: 'hidden' }, containerStyle, style],
    webConfig,
    onWebLoadStart: handleLoadStart,
    onWebLoad: handleLoad,
    onWebMessage: onMessage,
    onWebError: onError,
  })
})
WebView.displayName = 'WebView'

export default WebView
export { WebView }
