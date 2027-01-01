// react-native-webrtc on the native host: the library's own JS (lib/commonjs) on the host's
// WebRTCModule (src/modules/builtin/webrtc.js, GStreamer webrtcbin). The bundle aliases
// `react-native-webrtc` to this file and `react-native-webrtc-lib` to the library.
//
// webrtc-setup.js must run first: each library file reads NativeModules.WebRTCModule and
// requireNativeComponent('RTCVideoView') when it loads.
import './webrtc-setup.js'

import * as lib from 'react-native-webrtc-lib'

import { permissions as webPermissions } from '../web/permissions.js'

// The library asks for permissions on Android, iOS and macOS only, and rejects on other
// platforms ('Unsupported platform'). Here they are the host's navigator.permissions, whose states
// have the library's names. The object is the library's singleton, which getUserMedia uses too.
lib.permissions.request = async (descriptor) =>
  (await webPermissions.request(descriptor)).state === 'granted'
lib.permissions.query = async (descriptor) => (await webPermissions.query(descriptor)).state

export const {
  RTCPeerConnection,
  RTCIceCandidate,
  RTCSessionDescription,
  RTCRtpTransceiver,
  RTCRtpReceiver,
  RTCRtpSender,
  RTCErrorEvent,
  MediaStream,
  MediaStreamTrack,
  mediaDevices,
  permissions,
  registerGlobals,
  RTCView,
  ScreenCapturePickerView,
  RTCPIPView,
  startIOSPIP,
  stopIOSPIP,
} = lib
