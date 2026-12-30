// RTCVideoView of react-native-webrtc (RTCView): a host Video node that shows the first video
// track of the stream `streamURL` (`webrtc://<track>`, native/src/rtc.rs). The stream's tracks
// can come later (a remote stream gets its video track when negotiation ends): the view
// follows them.
import { createElement as h, useEffect, useState } from 'react'

import { onStreamsChange, videoTrackOf } from '../modules/builtin/webrtc.js'
import { View } from './core.js'

const FIT = { contain: 'contain', cover: 'cover' }

export function RTCVideoView({ streamURL, mirror, objectFit = 'contain', style, ...rest }) {
  const [track, setTrack] = useState(() => videoTrackOf(streamURL))
  useEffect(() => {
    const update = () => setTrack(videoTrackOf(streamURL))
    update()
    return onStreamsChange(update)
  }, [streamURL])
  if (track == null) return h(View, { ...rest, style })
  return h('Video', {
    ...rest,
    style: mirror ? [style, { transform: [{ scaleX: -1 }] }] : style,
    source: { uri: `webrtc://${track}` },
    resizeMode: FIT[objectFit] ?? 'contain',
    // Remote audio plays in the peer's pipeline; the view has the picture only.
    muted: true,
  })
}
