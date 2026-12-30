// MediaStreamTrackProcessor and AudioData, as the web (WebCodecs, Insertable Streams) has them:
// the samples of an audio MediaStreamTrack from react-native-webrtc's getUserMedia, read from
// the same capture as the track (native/src/rtc.rs `rtc_track_read`), so the microphone opens
// once. The samples are S16 interleaved at the track's rate and channels (getUserMedia's
// `sampleRate` and `channelCount` constraints). Video tracks are not done.
import native from '../native.js'
import { trackHandleOf } from '../modules/builtin/webrtc.js'

const FORMATS = ['s16', 's16-planar', 'f32', 'f32-planar']
const bytesPer = (format) => (format.startsWith('s16') ? 2 : 4)

export class AudioData {
  #samples // Int16Array, interleaved
  #closed = false

  constructor(init) {
    const { format, sampleRate, numberOfFrames, numberOfChannels, timestamp, data } = init
    if (format !== 's16') throw new TypeError('AudioData: only s16 data is made here')
    this.format = format
    this.sampleRate = sampleRate
    this.numberOfFrames = numberOfFrames
    this.numberOfChannels = numberOfChannels
    this.timestamp = timestamp
    this.duration = Math.round((numberOfFrames / sampleRate) * 1e6)
    this.#samples =
      data instanceof Int16Array
        ? data
        : new Int16Array(
            data.buffer ?? data,
            data.byteOffset ?? 0,
            numberOfFrames * numberOfChannels,
          )
  }

  #check(options = {}) {
    if (this.#closed) throw new DOMException('AudioData is closed', 'InvalidStateError')
    const format = options.format ?? this.format
    if (!FORMATS.includes(format)) throw new DOMException(`format ${format}`, 'NotSupportedError')
    const planar = format.endsWith('-planar')
    const plane = options.planeIndex ?? 0
    if (plane >= (planar ? this.numberOfChannels : 1)) throw new RangeError('planeIndex')
    const offset = options.frameOffset ?? 0
    const count = options.frameCount ?? this.numberOfFrames - offset
    if (offset + count > this.numberOfFrames) throw new RangeError('frameOffset and frameCount')
    return { format, planar, plane, offset, count }
  }

  allocationSize(options) {
    const { format, planar, count } = this.#check(options)
    return count * (planar ? 1 : this.numberOfChannels) * bytesPer(format)
  }

  copyTo(destination, options) {
    const { format, planar, plane, offset, count } = this.#check(options)
    const channels = this.numberOfChannels
    const values = count * (planar ? 1 : channels)
    const buf = ArrayBuffer.isView(destination) ? destination.buffer : destination
    const at = ArrayBuffer.isView(destination) ? destination.byteOffset : 0
    if (
      (ArrayBuffer.isView(destination) ? destination.byteLength : buf.byteLength) <
      values * bytesPer(format)
    )
      throw new RangeError('destination is too small')
    const out = format.startsWith('s16')
      ? new Int16Array(buf, at, values)
      : new Float32Array(buf, at, values)
    const scale = format.startsWith('f32') ? 1 / 32768 : 1
    for (let i = 0; i < values; i++) {
      const frame = offset + (planar ? i : Math.floor(i / channels))
      const channel = planar ? plane : i % channels
      out[i] = this.#samples[frame * channels + channel] * scale
    }
  }

  clone() {
    if (this.#closed) throw new DOMException('AudioData is closed', 'InvalidStateError')
    return new AudioData({ ...this, data: this.#samples })
  }

  close() {
    this.#closed = true
  }
}

export class MediaStreamTrackProcessor {
  constructor({ track, maxBufferSize = 10 } = {}) {
    if (track?.kind !== 'audio') {
      throw new TypeError('MediaStreamTrackProcessor: only audio tracks can be read here')
    }
    const handle = trackHandleOf(track.id)
    if (handle == null) throw new TypeError('MediaStreamTrackProcessor: the track is not live')
    let reader = null
    const stop = () => {
      if (reader == null) return
      native.rtcTrackReadStop(reader)
      reader = null
    }
    this.readable = new ReadableStream(
      {
        start: (controller) => {
          reader = native.rtcTrackRead(handle, ({ data, sampleRate, channels }) => {
            if (reader == null) return
            const frames = data.length / 2 / channels
            // The app reads too slowly: drop the new block (the queue holds maxBufferSize).
            if (controller.desiredSize <= 0) return
            // Int16Array needs an even offset.
            const bytes = data.byteOffset % 2 ? Buffer.from(data) : data
            controller.enqueue(
              new AudioData({
                format: 's16',
                sampleRate,
                numberOfFrames: frames,
                numberOfChannels: channels,
                timestamp: Math.round(performance.now() * 1000),
                data: new Int16Array(bytes.buffer, bytes.byteOffset, frames * channels),
              }),
            )
          })
          track.addEventListener?.('ended', () => {
            stop()
            try {
              controller.close()
            } catch {
              // Canceled already.
            }
          })
        },
        cancel: stop,
      },
      { highWaterMark: maxBufferSize },
    )
  }
}

export const installMediaGlobals = () => {
  globalThis.AudioData ??= AudioData
  globalThis.MediaStreamTrackProcessor ??= MediaStreamTrackProcessor
}
