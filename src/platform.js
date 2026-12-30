// Platform: its own file, so code without the addon (an app's plain Node workers) can
// use it.
export const Platform = {
  OS: 'desktop',
  Version: 1,
  isTV: false,
  isTesting: false,
  isPad: false,
  constants: { reactNativeVersion: { major: 0, minor: 85, patch: 0 } },
  // The OS (process.platform: 'linux', 'win32', 'darwin'), under the name that Electron's
  // Platform (react-native-electron) gave it; desktop code keys Platform.select by it too.
  nativeOS: process.platform,
  select: (obj) => {
    if ('desktop' in obj) return obj.desktop
    if (process.platform in obj) return obj[process.platform]
    return 'native' in obj ? obj.native : obj.default
  },
}
