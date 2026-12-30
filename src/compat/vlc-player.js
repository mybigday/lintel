// @lunarr/vlc-player on the native host: the host Video (GStreamer) with VLC's props and ref.
// - volume is 0 to 100 (VLC's scale), the host takes 0 to 1.
// - mediaOptions ':network-caching' (ms) becomes the source's latency (rtspsrc).
// - autoAspectRatio keeps the video's own aspect; else videoAspectRatio ('16:9') sets it.
// - Ref: play(paused), seek(seconds), position(0 to 1), resume(autoplay) (opens the media
//   again after an end or an error), autoAspectRatio(bool), changeVideoAspectRatio(ratio),
//   clear(). No pause() or stop(), as VLC's ref (apps tell it from react-native-video by that).
// - Events: onLoad, onProgress, onEnd, onError, onBuffer as react-native-video gives them;
//   onVideoStateChange gets { type: 'Playing' } at the first frame. snapshot() is not done.
import { createElement as h, forwardRef, useImperativeHandle, useRef, useState } from 'react'
import { Video } from 'react-native'

const parseRatio = (ratio) => {
  if (typeof ratio === 'number') return ratio > 0 ? ratio : undefined
  if (typeof ratio !== 'string') return undefined
  const [w, h] = ratio.split(':').map(Number)
  return w > 0 && h > 0 ? w / h : undefined
}

const cachingOf = (mediaOptions) => {
  const raw = mediaOptions?.[':network-caching'] ?? mediaOptions?.[':live-caching']
  const ms = Number(raw)
  return raw != null && Number.isFinite(ms) && ms >= 0 ? ms : undefined
}

export const VLCPlayer = forwardRef((props, ref) => {
  const {
    volume,
    mediaOptions,
    autoAspectRatio,
    videoAspectRatio,
    autoplay = true,
    paused,
    resizeMode = 'contain',
    onLoad,
    onReadyForDisplay,
    onVideoStateChange,
    ...rest
  } = props
  const inner = useRef(null)
  const duration = useRef(0)
  // Set from the ref (autoAspectRatio(), changeVideoAspectRatio()), until the props change it
  const [aspect, setAspect] = useState(null)

  useImperativeHandle(ref, () => ({
    play: (pause) => inner.current?.[pause ? 'pause' : 'play'](),
    seek: (seconds) => inner.current?.seek(Number(seconds) || 0),
    position: (fraction) => inner.current?.seek((Number(fraction) || 0) * duration.current),
    resume: (autoplayAgain = true) => {
      inner.current?.resume()
      if (!autoplayAgain) inner.current?.pause()
    },
    autoAspectRatio: (isAuto) => setAspect(isAuto ? { auto: true } : null),
    changeVideoAspectRatio: (ratio) => setAspect({ ratio }),
    clear: () => inner.current?.stop(),
    snapshot: () => console.warn('[lintel] VLCPlayer.snapshot is not supported'),
    setNativeProps: (p) => inner.current?.setNativeProps(p),
  }))

  const auto = aspect ? aspect.auto : autoAspectRatio
  const ratio = auto ? undefined : parseRatio(aspect?.ratio ?? videoAspectRatio)
  return h(Video, {
    ...rest,
    ref: inner,
    resizeMode,
    paused: paused ?? !autoplay,
    volume: volume == null ? undefined : Math.min(Math.max(Number(volume) / 100, 0), 1),
    networkCaching: cachingOf(mediaOptions),
    videoAspectRatio: ratio,
    onLoad: (e) => {
      duration.current = e?.duration ?? 0
      onLoad?.(e)
    },
    onReadyForDisplay: (e) => {
      onReadyForDisplay?.(e)
      onVideoStateChange?.({ type: 'Playing' })
    },
  })
})
VLCPlayer.displayName = 'VLCPlayer'

export const VlCPlayerView = VLCPlayer
export default VLCPlayer
