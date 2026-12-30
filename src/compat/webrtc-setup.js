// Runs before react-native-webrtc loads (compat/webrtc.js): its native module and view.
import { registerNativeComponent } from '../components/core.js'
import { RTCVideoView } from '../components/rtc-view.js'
import { createWebRTCModule } from '../modules/builtin/webrtc.js'
import { registry } from '../modules/index.js'

if (!registry.getDefinition('WebRTCModule')) registry.register(createWebRTCModule())
registerNativeComponent('RTCVideoView', RTCVideoView)
