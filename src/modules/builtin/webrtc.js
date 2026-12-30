// WebRTCModule for react-native-webrtc (its JS layer runs as on iOS and Android; the native
// side is GStreamer webrtcbin in the addon, native/src/rtc.rs). This file keeps the library's
// model: string ids of tracks, streams, transceivers (sender ids) and data channels, and the
// events it listens to. Rust has the media and gives numeric handles.
//
// What libwebrtc does and webrtcbin does not is done here:
// - `negotiationneeded`: after a track, transceiver or the first data channel is added or a
//   sender is removed, once the signaling state is stable (webrtcbin's own timing is not used).
// - `track` events, before setRemoteDescription resolves: one per transceiver the remote offer
//   or answer sends media on, with the streams of its `a=msid` line.
// - A remote data channel is announced when it opens (the library dispatches `open` at once).
// - An offer that comes in `have-local-offer` rolls the local offer back first.
import native from '../../native.js'
import { onHostEvent } from '../../renderer/events.js'
import { codedError, defineNativeModule } from '../define.js'

export const WEBRTC_MODULE_NAME = 'WebRTCModule'

const EVENTS = [
  'peerConnectionSignalingStateChanged',
  'peerConnectionStateChanged',
  'peerConnectionOnRenegotiationNeeded',
  'peerConnectionIceConnectionChanged',
  'peerConnectionIceGatheringChanged',
  'peerConnectionGotICECandidate',
  'peerConnectionDidOpenDataChannel',
  'peerConnectionOnRemoveTrack',
  'peerConnectionOnTrack',
  'dataChannelStateChanged',
  'dataChannelReceiveMessage',
  'dataChannelDidChangeBufferedAmount',
  'mediaStreamTrackMuteChanged',
  'mediaStreamTrackEnded',
]

const uuid = () => globalThis.crypto.randomUUID()

const RTP_PARAMETERS = () => ({
  transactionId: '',
  codecs: [],
  headerExtensions: [],
  encodings: [],
  rtcp: { cname: '', reducedSize: false },
})

// Tracks and streams, shared with the RTCVideoView component (src/components/rtc-view.js).
const tracks = new Map() // track id → { handle, kind, remote, pcId, enabled }
const streams = new Map() // stream reactTag → track ids
const streamListeners = new Set()

const streamsChanged = () => streamListeners.forEach((fn) => fn())

/** The addon handle of a track by its id (MediaStreamTrack.id), or null. */
export const trackHandleOf = (id) => tracks.get(id)?.handle ?? null

/** The addon handle of the first video track of a stream (RTCView's `streamURL`), or null. */
export const videoTrackOf = (streamURL) => {
  for (const id of streams.get(streamURL) ?? []) {
    const t = tracks.get(id)
    if (t?.kind === 'video') return t.handle
  }
  return null
}

/** Call `fn` when a stream gets or loses a track. Gives the unsubscribe function. */
export const onStreamsChange = (fn) => {
  streamListeners.add(fn)
  return () => streamListeners.delete(fn)
}

// The m-line sections of an SDP: [{ mid, direction, msid: [streamId, trackId] | null }].
export const sdpMedia = (sdp = '') =>
  sdp
    .split(/\r?\nm=/)
    .slice(1)
    .map((section) => {
      const line = (name) => section.match(new RegExp(`^a=${name}:(.*)$`, 'm'))?.[1]?.trim()
      const direction =
        section.match(/^a=(sendrecv|sendonly|recvonly|inactive)\s*$/m)?.[1] ?? 'sendrecv'
      // `a=msid:<stream> <track>`, or the source-level form (webrtcbin writes that one):
      // `a=ssrc:<ssrc> msid:<stream> <track>`.
      const msid =
        (line('msid') ?? section.match(/^a=ssrc:\d+ msid:(.*)$/m)?.[1]?.trim())?.split(/\s+/) ??
        null
      return { mid: line('mid') ?? null, direction, msid, kind: section.split(' ')[0] }
    })

export function createWebRTCModule({ rtc = native } = {}) {
  return defineNativeModule({
    name: WEBRTC_MODULE_NAME,
    events: EVENTS,
    methods: ({ emit }) => {
      const peers = new Map() // pcId → peer
      const requests = new Map() // request id → { resolve, reject }
      let nextReq = 1

      const call = (start) =>
        new Promise((resolve, reject) => {
          const req = nextReq++
          requests.set(req, { resolve, reject })
          try {
            start(req)
          } catch (e) {
            requests.delete(req)
            reject(e)
          }
        })

      const peerOf = (pcId) => {
        const p = peers.get(pcId)
        if (!p) throw codedError('E_INVALID', `no peer connection ${pcId}`)
        return p
      }

      // --- transceivers --------------------------------------------------------------------

      const trackInfo = (id) => {
        const t = tracks.get(id)
        return {
          id,
          kind: t.kind,
          label: t.label ?? '',
          enabled: t.enabled,
          readyState: 'live',
          remote: t.remote,
          peerConnectionId: t.pcId ?? -1,
          settings: t.settings ?? {},
        }
      }

      // Read webrtcbin's transceivers; give new ones their ids and remote tracks.
      const refresh = (p) => {
        const list = JSON.parse(rtc.rtcPeerTransceivers(p.handle))
        const added = []
        for (const n of list) {
          let t = p.trx[n.index]
          if (!t) {
            const receiverTrack = uuid()
            tracks.set(receiverTrack, {
              handle: n.remoteTrack,
              kind: n.kind,
              remote: true,
              pcId: p.pcId,
              enabled: true,
            })
            t = { id: uuid(), receiverId: uuid(), receiverTrack, senderTrack: null, stopped: false }
            p.trx[n.index] = t
            added.push(n.index)
          }
          Object.assign(t, {
            kind: n.kind,
            mid: n.mid,
            mline: n.mline,
            direction: n.direction ?? 'sendrecv',
            currentDirection: n.currentDirection,
          })
        }
        return added
      }

      const transceiverInfo = (p, i) => {
        const t = p.trx[i]
        return {
          id: t.id,
          peerConnectionId: p.pcId,
          mid: t.mid,
          direction: t.stopped ? 'stopped' : t.direction,
          currentDirection: t.currentDirection,
          isStopped: t.stopped,
          sender: {
            id: t.id,
            peerConnectionId: p.pcId,
            track: t.senderTrack ? trackInfo(t.senderTrack) : null,
            rtpParameters: RTP_PARAMETERS(),
          },
          receiver: {
            id: t.receiverId,
            peerConnectionId: p.pcId,
            track: trackInfo(t.receiverTrack),
            rtpParameters: RTP_PARAMETERS(),
          },
        }
      }

      const transceiversInfo = (p) =>
        p.trx.map((t) => ({
          transceiverId: t.id,
          mid: t.mid,
          isStopped: t.stopped,
          currentDirection: t.currentDirection,
          senderRtpParameters: RTP_PARAMETERS(),
          receiverRtpParameters: RTP_PARAMETERS(),
        }))

      const newTransceivers = (p, added) =>
        added.map((i) => ({ transceiverOrder: i, transceiver: transceiverInfo(p, i) }))

      // --- states and negotiation ----------------------------------------------------------

      const STATE_EVENTS = [
        ['signaling', 'peerConnectionSignalingStateChanged', 'signalingState'],
        ['connection', 'peerConnectionStateChanged', 'connectionState'],
        ['ice', 'peerConnectionIceConnectionChanged', 'iceConnectionState'],
        ['gathering', 'peerConnectionIceGatheringChanged', 'iceGatheringState'],
      ]

      const applyStates = (p, states) => {
        for (const [key, event, field] of STATE_EVENTS) {
          const value = states[key]
          if (!value || p.states[key] === value) continue
          // webrtcbin goes back to 'new' for a moment while DTLS starts; a browser never does.
          if (value === 'new' && (key === 'connection' || key === 'ice')) continue
          p.states[key] = value
          const payload = { pcId: p.pcId, [field]: value }
          if (key === 'gathering') payload.sdp = description(p).local
          emit(event, payload)
          if (key === 'signaling' && value === 'stable') maybeNegotiate(p)
        }
      }

      const description = (p) => JSON.parse(rtc.rtcPeerDescription(p.handle))

      const needNegotiation = (p) => {
        p.negotiationNeeded = true
        maybeNegotiate(p)
      }

      const maybeNegotiate = (p) => {
        if (!p.negotiationNeeded || p.negotiationQueued || p.states.signaling !== 'stable') return
        p.negotiationQueued = true
        setTimeout(() => {
          p.negotiationQueued = false
          if (!p.negotiationNeeded || p.closed || p.states.signaling !== 'stable') return
          p.negotiationNeeded = false
          emit('peerConnectionOnRenegotiationNeeded', { pcId: p.pcId })
        }, 0)
      }

      // --- events from the addon -----------------------------------------------------------

      const channelOf = (pcId, handle) => peers.get(pcId)?.channels.get(handle)

      const onEvent = (e) => {
        if (e.ev === 'result') {
          const r = requests.get(e.req)
          if (!r) return
          requests.delete(e.req)
          if (e.ok) r.resolve(e.value)
          else r.reject(codedError('E_OPERATION_ERROR', e.error))
          return
        }
        if (e.ev === 'ended') {
          for (const [id, t] of tracks) {
            if (t.handle === e.track && !t.remote) emit('mediaStreamTrackEnded', { trackId: id })
          }
          return
        }
        const p = [...peers.values()].find((q) => q.handle === e.pc)
        if (!p) return
        // webrtcbin gathers during setLocalDescription; a browser gives the candidates (and the
        // gathering state) after it resolves, so that the app sends its description first.
        if (p.settingLocal && (e.ev === 'ice' || e.ev === 'state')) {
          p.heldEvents.push(e)
          return
        }
        if (e.ev === 'state') {
          applyStates(p, e.states)
        } else if (e.ev === 'ice') {
          const local = description(p).local
          const mid = sdpMedia(local.sdp)[e.mline]?.mid ?? String(e.mline)
          emit('peerConnectionGotICECandidate', {
            pcId: p.pcId,
            candidate: { candidate: e.candidate, sdpMLineIndex: e.mline, sdpMid: mid },
            sdp: local,
          })
        } else if (e.ev === 'datachannel') {
          // Remote: announced when it opens.
          const c = { info: { ...e.channel, peerConnectionId: p.pcId }, announced: false }
          p.channels.set(e.channel.reactTag, c)
          if (e.channel.readyState === 'open') announce(p, c)
        } else if (e.ev === 'channelState') {
          const c = channelOf(p.pcId, e.channel)
          if (!c) return
          if (!c.announced && e.state === 'open') return announce(p, c)
          emit('dataChannelStateChanged', {
            reactTag: e.channel,
            peerConnectionId: p.pcId,
            id: e.id,
            state: e.state,
          })
        } else if (e.ev === 'message') {
          const c = channelOf(p.pcId, e.channel)
          if (!c?.announced) return
          emit('dataChannelReceiveMessage', {
            reactTag: e.channel,
            peerConnectionId: p.pcId,
            type: e.type,
            data: e.data,
          })
        }
      }

      const announce = (p, c) => {
        if (c.local) {
          c.announced = true
          return
        }
        c.announced = true
        emit('peerConnectionDidOpenDataChannel', {
          pcId: p.pcId,
          dataChannel: { ...c.info, readyState: 'open' },
        })
      }

      onHostEvent('rtc', onEvent)

      // After a description is in place: the track events of what the remote side sends.
      const announceTracks = (p, remoteSdp) => {
        const media = sdpMedia(remoteSdp)
        p.trx.forEach((t, i) => {
          const m = t.mline == null ? null : media[t.mline]
          // The remote side's direction: it sends with sendrecv and sendonly.
          const sends = m && (m.direction === 'sendrecv' || m.direction === 'sendonly')
          if (!sends || p.announced.has(i)) return
          p.announced.add(i)
          const streamIds = m.msid && m.msid[0] !== '-' ? [m.msid[0]] : []
          const streamsInfo = streamIds.map((streamId) => {
            const streamReactTag = `${p.pcId}:${streamId}`
            const ids = streams.get(streamReactTag) ?? []
            if (!ids.includes(t.receiverTrack)) ids.push(t.receiverTrack)
            streams.set(streamReactTag, ids)
            return { streamId, streamReactTag, tracks: [] }
          })
          streamsChanged()
          emit('peerConnectionOnTrack', {
            pcId: p.pcId,
            streams: streamsInfo,
            transceiverOrder: i,
            transceiver: transceiverInfo(p, i),
            receiver: transceiverInfo(p, i).receiver,
          })
        })
      }

      const sdpInfo = (d) => (d && d.type ? { type: d.type, sdp: d.sdp } : { type: null, sdp: '' })

      const setDescription = async (p, remote, desc) => {
        const value = await call((req) =>
          rtc.rtcPeerSetDescription(p.handle, req, remote, desc.type, desc.sdp ?? ''),
        )
        const added = refresh(p)
        applyStates(p, value.states)
        return { value, added }
      }

      const createDescription = (p, answer) =>
        call((req) => rtc.rtcPeerCreateDescription(p.handle, req, answer))

      // --- methods -------------------------------------------------------------------------

      const release = (id) => {
        const t = tracks.get(id)
        if (!t) return
        tracks.delete(id)
        if (!t.remote) rtc.rtcTrackRelease(t.handle)
      }

      return {
        // Permissions: the desktop has no prompt (as Electron grants media to the app).
        checkPermission: async () => 'granted',
        requestPermission: async () => true,

        getUserMedia(constraints, success, failure) {
          let list
          try {
            list = JSON.parse(rtc.rtcGetUserMedia(JSON.stringify(constraints ?? {})))
          } catch (e) {
            failure('NotFoundError', e.message)
            return
          }
          const streamId = uuid()
          const infos = list.map((n) => {
            const id = uuid()
            tracks.set(id, {
              handle: n.track,
              kind: n.kind,
              label: n.label,
              remote: false,
              enabled: true,
              settings: n.settings,
            })
            return trackInfo(id)
          })
          streams.set(
            streamId,
            infos.map((t) => t.id),
          )
          streamsChanged()
          success(streamId, infos)
        },
        getDisplayMedia: () => Promise.reject(codedError('E_UNSUPPORTED', 'not supported')),
        enumerateDevices(callback) {
          callback(JSON.parse(rtc.rtcEnumerateDevices()))
        },

        mediaStreamCreate(id) {
          if (!streams.has(id)) streams.set(id, [])
        },
        mediaStreamAddTrack(streamTag, _pcId, trackId) {
          const ids = streams.get(streamTag) ?? []
          if (!ids.includes(trackId)) ids.push(trackId)
          streams.set(streamTag, ids)
          streamsChanged()
        },
        mediaStreamRemoveTrack(streamTag, _pcId, trackId) {
          const ids = streams.get(streamTag)
          if (ids)
            streams.set(
              streamTag,
              ids.filter((t) => t !== trackId),
            )
          streamsChanged()
        },
        mediaStreamRelease(streamTag) {
          streams.delete(streamTag)
          streamsChanged()
        },
        mediaStreamTrackSetEnabled(_pcId, trackId, enabled) {
          const t = tracks.get(trackId)
          if (!t) return
          t.enabled = enabled
          rtc.rtcTrackSetEnabled(t.handle, enabled)
        },
        mediaStreamTrackSetVolume(_pcId, trackId, volume) {
          const t = tracks.get(trackId)
          if (t) rtc.rtcTrackSetVolume(t.handle, volume)
        },
        mediaStreamTrackRelease: release,
        mediaStreamTrackApplyConstraints: async (trackId) => tracks.get(trackId)?.settings ?? {},
        mediaStreamTrackSetVideoEffect() {},

        peerConnectionInit(configuration, pcId) {
          const handle = rtc.rtcPeerCreate(JSON.stringify(configuration ?? {}))
          peers.set(pcId, {
            pcId,
            handle,
            trx: [],
            channels: new Map(),
            announced: new Set(),
            states: { signaling: 'stable', connection: 'new', ice: 'new', gathering: 'new' },
            negotiationNeeded: false,
            negotiationQueued: false,
            settingLocal: false,
            heldEvents: [],
            closed: false,
          })
          return true
        },
        peerConnectionSetConfiguration() {},

        peerConnectionAddTrack(pcId, trackId, { streamIds = [] } = {}) {
          const p = peerOf(pcId)
          const track = tracks.get(trackId)
          if (!track) return null
          refresh(p)
          // Reuse a transceiver of the kind whose sender never sent (W3C addTrack).
          const reuse = p.trx.findIndex(
            (t) => t.kind === track.kind && !t.senderTrack && !t.sent && !t.stopped,
          )
          const index = rtc.rtcPeerAddSender(p.handle, track.handle, reuse, streamIds[0] ?? '')
          refresh(p)
          const t = p.trx[index]
          t.senderTrack = trackId
          t.sent = true
          needNegotiation(p)
          const transceiver = transceiverInfo(p, index)
          return { transceiverOrder: index, transceiver, sender: transceiver.sender }
        },
        peerConnectionAddTransceiver(pcId, { type, trackId, init = {} }) {
          const p = peerOf(pcId)
          const direction = init.direction ?? 'sendrecv'
          let index
          if (trackId) {
            const track = tracks.get(trackId)
            if (!track) return null
            index = rtc.rtcPeerAddSender(p.handle, track.handle, -1, init.streamIds?.[0] ?? '')
            rtc.rtcPeerSetDirection(p.handle, index, direction)
            refresh(p)
            Object.assign(p.trx[index], { senderTrack: trackId, sent: true })
          } else {
            index = rtc.rtcPeerAddTransceiver(p.handle, type, direction)
            refresh(p)
          }
          needNegotiation(p)
          return { transceiverOrder: index, transceiver: transceiverInfo(p, index) }
        },
        peerConnectionRemoveTrack(pcId, senderId) {
          const p = peerOf(pcId)
          const index = p.trx.findIndex((t) => t.id === senderId)
          if (index < 0) return false
          rtc.rtcPeerRemoveSender(p.handle, index)
          p.trx[index].senderTrack = null
          refresh(p)
          needNegotiation(p)
          return true
        },

        async peerConnectionCreateOffer(pcId, options = {}) {
          const p = peerOf(pcId)
          // OfferToReceive*: a recvonly transceiver where no transceiver of the kind exists.
          for (const kind of ['audio', 'video']) {
            const key = `OfferToReceive${kind[0].toUpperCase()}${kind.slice(1)}`
            if (options[key] === 'true' && !p.trx.some((t) => t.kind === kind && !t.stopped)) {
              rtc.rtcPeerAddTransceiver(p.handle, kind, 'recvonly')
            }
          }
          const added = refresh(p)
          const desc = await createDescription(p, false)
          return {
            sdpInfo: desc,
            newTransceivers: newTransceivers(p, added),
            transceiversInfo: transceiversInfo(p),
          }
        },
        async peerConnectionCreateAnswer(pcId) {
          const p = peerOf(pcId)
          const desc = await createDescription(p, true)
          refresh(p)
          return { sdpInfo: desc, transceiversInfo: transceiversInfo(p) }
        },
        async peerConnectionSetLocalDescription(pcId, desc) {
          const p = peerOf(pcId)
          if (!desc) {
            // Implicit: the offer or answer the signaling state calls for.
            const answer = p.states.signaling === 'have-remote-offer'
            desc = await createDescription(p, answer)
          }
          p.settingLocal = true
          let value
          try {
            ;({ value } = await setDescription(p, false, desc))
          } finally {
            // In a later task: after the app's code that awaits this call.
            p.settingLocal = false
            setTimeout(() => p.heldEvents.splice(0).forEach(onEvent), 0)
          }
          if (desc.type === 'offer') p.negotiationNeeded = false
          if (desc.type === 'answer') announceTracks(p, value.remote.sdp)
          return { sdpInfo: sdpInfo(value.local), transceiversInfo: transceiversInfo(p) }
        },
        async peerConnectionSetRemoteDescription(pcId, desc) {
          const p = peerOf(pcId)
          if (desc.type === 'offer' && p.states.signaling === 'have-local-offer') {
            // Glare: roll the local offer back, as libwebrtc does.
            await setDescription(p, false, { type: 'rollback', sdp: '' })
          }
          const { value, added } = await setDescription(p, true, desc)
          if (desc.type === 'answer') announceTracks(p, value.remote.sdp)
          if (desc.type === 'offer') p.pendingRemoteOffer = value.remote.sdp
          // An offer's tracks are announced now too: the library fires them before sRD resolves.
          if (desc.type === 'offer') announceTracks(p, value.remote.sdp)
          return {
            sdpInfo: sdpInfo(value.remote),
            newTransceivers: newTransceivers(p, added),
            transceiversInfo: transceiversInfo(p),
          }
        },
        async peerConnectionAddICECandidate(pcId, candidate) {
          const p = peerOf(pcId)
          const remote = description(p).remote
          let mline = candidate.sdpMLineIndex
          if (mline == null) {
            mline = sdpMedia(remote.sdp).findIndex((m) => m.mid === candidate.sdpMid)
            if (mline < 0) throw codedError('E_OPERATION_ERROR', 'unknown sdpMid')
          }
          rtc.rtcPeerAddIceCandidate(p.handle, mline, candidate.candidate)
          return sdpInfo(remote)
        },
        peerConnectionGetStats: async () => '[]',
        peerConnectionRestartIce(pcId) {
          // webrtcbin has no ICE restart: a new offer is the closest (it keeps the credentials).
          needNegotiation(peerOf(pcId))
        },
        peerConnectionClose(pcId) {
          const p = peers.get(pcId)
          if (!p || p.closed) return
          p.closed = true
          rtc.rtcPeerClose(p.handle)
        },
        peerConnectionDispose(pcId) {
          const p = peers.get(pcId)
          if (!p) return
          peers.delete(pcId)
          for (const t of p.trx) tracks.delete(t.receiverTrack)
          rtc.rtcPeerDispose(p.handle)
        },

        createDataChannel(pcId, label, init = {}) {
          const p = peerOf(pcId)
          const info = JSON.parse(rtc.rtcChannelCreate(p.handle, label, JSON.stringify(init ?? {})))
          p.channels.set(info.reactTag, { info, local: true, announced: true })
          if (![...p.channels.values()].some((c) => c !== p.channels.get(info.reactTag))) {
            needNegotiation(p)
          }
          return { ...info, peerConnectionId: pcId, readyState: 'connecting' }
        },
        dataChannelSend(pcId, reactTag, data, type) {
          rtc.rtcChannelSend(peerOf(pcId).handle, reactTag, data, type === 'binary')
        },
        dataChannelClose(pcId, reactTag) {
          const p = peers.get(pcId)
          if (p) rtc.rtcChannelClose(p.handle, reactTag)
        },
        dataChannelDispose(pcId, reactTag) {
          const p = peers.get(pcId)
          if (!p) return
          p.channels.delete(reactTag)
          rtc.rtcChannelDispose(p.handle, reactTag)
        },

        transceiverSetDirection(pcId, senderId, direction) {
          const p = peerOf(pcId)
          const index = p.trx.findIndex((t) => t.id === senderId)
          if (index < 0) return
          rtc.rtcPeerSetDirection(p.handle, index, direction)
          p.trx[index].direction = direction
          needNegotiation(p)
        },
        transceiverStop(pcId, senderId) {
          const p = peerOf(pcId)
          const index = p.trx.findIndex((t) => t.id === senderId)
          if (index < 0) return
          rtc.rtcPeerSetDirection(p.handle, index, 'inactive')
          p.trx[index].stopped = true
          needNegotiation(p)
        },
        transceiverSetCodecPreferences() {},
        async senderReplaceTrack(pcId, senderId, trackId) {
          const p = peerOf(pcId)
          const index = p.trx.findIndex((t) => t.id === senderId)
          if (index < 0) throw codedError('E_INVALID', 'no sender')
          // The sender reads the other track: no renegotiation, as in libwebrtc.
          const track = trackId ? tracks.get(trackId) : null
          if (trackId && !track) throw codedError('E_INVALID', `no track ${trackId}`)
          rtc.rtcPeerReplaceTrack(p.handle, index, track ? track.handle : 0)
          p.trx[index].senderTrack = trackId || null
        },
        senderSetParameters: async (_pcId, _senderId, parameters) => parameters,
        senderGetStats: async () => '[]',
        receiverGetStats: async () => '[]',
        senderGetCapabilities: (kind) => capabilities(kind),
        receiverGetCapabilities: (kind) => capabilities(kind),

        audioSessionDidActivate() {},
        audioSessionDidDeactivate() {},
      }
    },
  })
}

const capabilities = (kind) => ({
  codecs:
    kind === 'audio'
      ? [{ mimeType: 'audio/opus', clockRate: 48000, channels: 2 }]
      : [{ mimeType: 'video/VP8', clockRate: 90000 }],
})
