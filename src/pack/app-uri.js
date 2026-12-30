// URIs of the app's own files. A packed app's build writes `lintel-app:///<name>` for its images,
// fonts and Lottie files, as the app folder is known only at run time (design.md §12.5;
// the Rust side: native/src/pack.rs `uri_path`).
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

export const APP_SCHEME = 'lintel-app:///'

/** The file path of a `lintel-app:///` or `file://` URI, else null. */
export const appFilePath = (uri) => {
  if (uri.startsWith(APP_SCHEME)) {
    return join(process.env.LINTEL_APP_DIR ?? '', decodeURI(uri.slice(APP_SCHEME.length)))
  }
  return uri.startsWith('file://') ? fileURLToPath(uri) : null
}
