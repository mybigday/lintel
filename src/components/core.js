import React, {
  createElement,
  forwardRef,
  useEffect,
  useImperativeHandle,
  useMemo,
  useRef,
} from 'react'

import { flattenStyle, resolveSource } from '../renderer/props.js'

const h = createElement

// Host components: the string type is the node type in Rust (§3.2).
export const View = forwardRef((props, ref) => h('View', { ...props, ref }))
View.displayName = 'View'

// Text that clips shrinks to its box, as on Electron (react-native-web): a CSS flex item with
// overflow hidden has flex-shrink 1 and no minimum size. Yoga's flexShrink is 0, so the text
// would keep its height and a centring parent would cut its first line, not its last.
const clipStyle = (style) => {
  const flat = flattenStyle(style)
  if (flat?.overflow !== 'hidden' || flat.flexShrink != null || flat.flex != null) return style
  return [{ flexShrink: 1 }, style]
}

export const Text = forwardRef((props, ref) => {
  const { onPress, onLongPress, disabled, ...rest } = props
  if (rest.style) rest.style = clipStyle(rest.style)
  if (!onPress && !onLongPress) return h('Text', { ...rest, ref })
  // Pressable text: claim the responder on touch.
  return h('Text', {
    ...rest,
    ref,
    onStartShouldSetResponder: () => !disabled,
    onResponderRelease: (e) => onPress?.(e),
  })
})
Text.displayName = 'Text'

const imageStatics = (C) => {
  C.getSize = (uri, success, failure) => {
    // Sizes come with onLoad; report unknown here.
    failure?.(new Error(`Image.getSize is not supported (${uri})`))
  }
  C.prefetch = () => Promise.resolve(true)
  C.queryCache = () => Promise.resolve({})
  C.resolveAssetSource = (source) =>
    typeof source === 'object' ? source : { uri: resolveSource(source) }
  return C
}

export const Image = imageStatics(
  forwardRef((props, ref) => {
    const style = flattenStyle(props.style) || {}
    const resizeMode = props.resizeMode || style.resizeMode || 'cover'
    return h('Image', { ...props, resizeMode, ref })
  }),
)
Image.displayName = 'Image'

export const ImageBackground = forwardRef(
  ({ children, style, imageStyle, source, resizeMode, ...rest }, ref) =>
    h(
      View,
      { style, ref, ...rest },
      h(Image, {
        source,
        resizeMode,
        style: [{ position: 'absolute', left: 0, top: 0, right: 0, bottom: 0 }, imageStyle],
      }),
      children,
    ),
)

// @d11/react-native-fast-image compatible export (§4): the same host Image.
export const FastImage = imageStatics(forwardRef((props, ref) => h(Image, { ...props, ref })))
FastImage.displayName = 'FastImage'
FastImage.resizeMode = { contain: 'contain', cover: 'cover', stretch: 'stretch', center: 'center' }
FastImage.priority = { low: 'low', normal: 'normal', high: 'high' }
FastImage.cacheControl = { immutable: 'immutable', web: 'web', cacheOnly: 'cacheOnly' }
FastImage.preload = () => {}
FastImage.clearMemoryCache = () => Promise.resolve()
FastImage.clearDiskCache = () => Promise.resolve()

/*
 * Video (§4): the video players' props. Ref methods go to command(). Without the GStreamer
 * feature the host draws a placeholder.
 */
export const Video = forwardRef((props, ref) => {
  const inner = useRef(null)
  useImperativeHandle(ref, () => ({
    play: () => inner.current?.command('play'),
    pause: () => inner.current?.command('pause'),
    stop: () => inner.current?.command('stop'),
    resume: () => inner.current?.command('resume'),
    seek: (position) => inner.current?.command('seek', [position]),
    setNativeProps: (p) => inner.current?.setNativeProps(p),
    get tag() {
      return inner.current?.tag
    },
  }))
  return h('Video', { ...props, ref: inner })
})
Video.displayName = 'Video'

/*
 * ScrollView (§4): the host `ScrollView` node scrolls on the render thread (wheel, drag,
 * momentum, animated scrollTo) and sends onScroll, onScrollBeginDrag, onScrollEndDrag,
 * onMomentumScrollBegin and onMomentumScrollEnd. Styles as React Native's ScrollView.
 */
const scrollStyles = {
  vertical: { flexGrow: 1, flexShrink: 1, flexDirection: 'column', overflow: 'scroll' },
  horizontal: { flexGrow: 1, flexShrink: 1, flexDirection: 'row', overflow: 'scroll' },
  contentHorizontal: { flexDirection: 'row' },
}

export const ScrollView = forwardRef(
  (
    {
      children,
      contentContainerStyle,
      horizontal = false,
      scrollEnabled = true,
      contentOffset,
      onContentSizeChange,
      style,
      ...rest
    },
    ref,
  ) => {
    const inner = useRef(null)
    const command = (x, y, animated) =>
      inner.current?.command('scrollTo', [x || 0, y || 0, animated === false ? 0 : 1])
    useImperativeHandle(ref, () => ({
      // scrollTo({ x, y, animated }) or the old scrollTo(y, x, animated)
      scrollTo: (a, b, c) =>
        typeof a === 'object' && a !== null ? command(a.x, a.y, a.animated) : command(b, a, c),
      // The render thread clamps to the end of the content.
      scrollToEnd: ({ animated } = {}) =>
        horizontal ? command(1e9, 0, animated) : command(0, 1e9, animated),
      flashScrollIndicators: () => {},
      getScrollableNode: () => inner.current?.tag,
      getInnerViewNode: () => inner.current?.tag,
      getNativeScrollRef: () => inner.current,
      measure: (cb) => inner.current?.measure?.(cb),
      setNativeProps: (p) => inner.current?.setNativeProps(p),
    }))
    // contentOffset: where the list starts.
    useEffect(() => {
      if (contentOffset) command(contentOffset.x, contentOffset.y, false)
      // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [])
    const onContentLayout = useMemo(
      () =>
        onContentSizeChange
          ? (e) => onContentSizeChange(e.nativeEvent.layout.width, e.nativeEvent.layout.height)
          : undefined,
      [onContentSizeChange],
    )
    return h(
      'ScrollView',
      {
        ...rest,
        ref: inner,
        horizontal,
        scrollEnabled,
        style: [horizontal ? scrollStyles.horizontal : scrollStyles.vertical, style],
      },
      h(
        View,
        {
          style: [horizontal && scrollStyles.contentHorizontal, contentContainerStyle],
          onLayout: onContentLayout,
          collapsable: false,
        },
        children,
      ),
    )
  },
)
ScrollView.displayName = 'ScrollView'

export const FlatList = forwardRef(
  (
    {
      data,
      renderItem,
      keyExtractor,
      ListHeaderComponent,
      ListFooterComponent,
      ListEmptyComponent,
      ...rest
    },
    ref,
  ) => {
    const scroll = useRef(null)
    // The FlatList scroll methods. scrollToIndex needs getItemLayout: items are not measured.
    useImperativeHandle(ref, () => ({
      scrollToOffset: ({ offset = 0, animated } = {}) =>
        scroll.current?.scrollTo(
          rest.horizontal ? { x: offset, animated } : { y: offset, animated },
        ),
      scrollToIndex: ({ index, animated } = {}) => {
        const offset = rest.getItemLayout?.(data, index)?.offset
        if (offset == null) return
        scroll.current?.scrollTo(
          rest.horizontal ? { x: offset, animated } : { y: offset, animated },
        )
      },
      scrollToEnd: (options) => scroll.current?.scrollToEnd(options),
      scrollTo: (...args) => scroll.current?.scrollTo(...args),
      flashScrollIndicators: () => {},
      getScrollResponder: () => scroll.current,
      getScrollableNode: () => scroll.current?.getScrollableNode(),
      getNativeScrollRef: () => scroll.current?.getNativeScrollRef(),
    }))
    const element = (C) => (C ? (React.isValidElement(C) ? C : h(C)) : null)
    const items = (data || []).map((item, index) =>
      h(
        React.Fragment,
        { key: keyExtractor ? keyExtractor(item, index) : (item?.key ?? index) },
        renderItem({ item, index, separators: {} }),
      ),
    )
    return h(
      ScrollView,
      { ...rest, ref: scroll },
      element(ListHeaderComponent),
      items.length ? items : element(ListEmptyComponent),
      element(ListFooterComponent),
    )
  },
)

// VirtualizedList: FlatList over `getItem(data, i)` for `getItemCount(data)` items.
export const VirtualizedList = forwardRef(({ data, getItem, getItemCount, ...rest }, ref) => {
  const count = getItemCount ? getItemCount(data) : (data?.length ?? 0)
  const items = Array.from({ length: count }, (_, i) => (getItem ? getItem(data, i) : data[i]))
  return h(FlatList, { ...rest, data: items, ref })
})
VirtualizedList.displayName = 'VirtualizedList'

export const SafeAreaView = View
export const KeyboardAvoidingView = View
export const TVFocusGuideView = View

export const ActivityIndicator = ({ size = 'small', color = '#999', style }) => {
  const d = size === 'large' ? 36 : typeof size === 'number' ? size : 20
  return h(View, {
    style: [
      {
        width: d,
        height: d,
        borderRadius: d / 2,
        borderWidth: 3,
        borderColor: color,
        opacity: 0.6,
      },
      style,
    ],
  })
}

export const Switch = ({ value, style, trackColor, thumbColor }) =>
  h(
    View,
    {
      style: [
        {
          width: 40,
          height: 22,
          borderRadius: 11,
          backgroundColor: value ? (trackColor?.true ?? '#4cd964') : (trackColor?.false ?? '#ccc'),
        },
        style,
      ],
    },
    h(View, {
      style: {
        width: 18,
        height: 18,
        margin: 2,
        borderRadius: 9,
        backgroundColor: thumbColor ?? '#fff',
        alignSelf: value ? 'flex-end' : 'flex-start',
      },
    }),
  )

export { TextInput } from './text-input.js'

export { Modal } from './modal.js'

// Native components that host modules give (the RTCVideoView of react-native-webrtc).
const nativeComponents = new Map()

/** Give `requireNativeComponent(name)` a component. Call it before the library loads. */
export const registerNativeComponent = (name, component) => {
  nativeComponents.set(name, component)
}

// A native component the host does not implement: an empty View, so the tree still lays out.
export const requireNativeComponent = (name) => {
  if (nativeComponents.has(name)) return nativeComponents.get(name)
  const C = forwardRef((props, ref) =>
    h('View', { ...props, ref, nativeID: props.nativeID ?? name }),
  )
  C.displayName = name
  return C
}
