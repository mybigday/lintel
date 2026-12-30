// JS environment shim for React Native code in plain Node. Imported first,
// after the host's app thread (which sets the React Native globals).
globalThis.__DEV__ = process.env.NODE_ENV !== 'production'
