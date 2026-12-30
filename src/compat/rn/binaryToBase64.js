// react-native/Libraries/Utilities/binaryToBase64
export default (data) => {
  const bytes = ArrayBuffer.isView(data)
    ? new Uint8Array(data.buffer, data.byteOffset, data.byteLength)
    : new Uint8Array(data)
  return Buffer.from(bytes).toString('base64')
}
