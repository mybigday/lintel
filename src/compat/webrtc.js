// react-native-webrtc on the native host: the library's own JS (lib/commonjs) on the host's
// WebRTCModule (src/modules/builtin/webrtc.js, GStreamer webrtcbin). The bundle aliases
// `react-native-webrtc` to this file and `react-native-webrtc-lib` to the library.
//
// webrtc-setup.js must run first: each library file reads NativeModules.WebRTCModule and
// requireNativeComponent('RTCVideoView') when it loads.
import './webrtc-setup.js'

import * as lib from 'react-native-webrtc-lib'

// The library asks for permissions on Android, iOS and macOS only, and rejects on other
// platforms ('Unsupported platform'). The desktop has no prompt: media are granted to the app,
// as in Electron. The object is the library's singleton, which getUserMedia uses too.
lib.permissions.request = async () => true
lib.permissions.query = async () => lib.permissions.RESULT.GRANTED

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
