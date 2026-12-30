// react-native/Libraries/Image/resolveAssetSource: assets are URLs (file:// from the bundle).
const resolveAssetSource = (source) => {
  if (source == null) return null
  if (typeof source === 'string') return { uri: source }
  if (typeof source === 'number') return null
  return source
}
resolveAssetSource.setCustomSourceTransformer = () => {}
export default resolveAssetSource
