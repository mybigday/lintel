import native from '../native.js'

/*
 * Cameras (§4, native/src/camera.rs).
 * The preview is a host Video whose source is `NativeCamera.uri(deviceId)`. `takePhoto` and
 * `scan` take the tag of that Video and run off the JS and render threads.
 */
export const camera = {
  // [{ id, name }]; empty without the video feature
  devices: () => native.cameraDevices(),
  uri: (id) => `camera://${encodeURIComponent(id ?? 'default')}`,
  // { width, height, path, uri, base64? }: a JPEG in the temp directory; quality 0 to 1
  takePhoto: (tag, { quality = 0.6, base64 = false } = {}) =>
    native.cameraTakePhoto(tag, quality, !!base64),
  // [{ type, data, rawData, x, y, width, height }]: zbar type names, bounds in frame pixels
  scan: (tag) => native.cameraScan(tag),
}
