// Linking.openURL: the OS opens the URL with its default handler (browser, mail client...), as
// Electron's shell.openExternal does. The caller decides what to open, as in Electron.
import { spawn } from 'node:child_process'

const opener = (url) =>
  ({
    darwin: ['open', [url]],
    // rundll32 takes the URL as one argument, without cmd's quoting rules.
    win32: ['rundll32', ['url.dll,FileProtocolHandler', url]],
  })[process.platform] ?? ['xdg-open', [url]]

const isUrl = (url) => {
  try {
    return Boolean(new URL(url).protocol)
  } catch {
    return false
  }
}

export const openURL = (url) =>
  new Promise((resolve, reject) => {
    if (typeof url !== 'string' || !isUrl(url)) {
      reject(new Error(`Unable to open URL: ${url}`))
      return
    }
    const [command, args] = opener(url)
    const child = spawn(command, args, { detached: true, stdio: 'ignore' })
    child.once('error', reject)
    child.once('spawn', () => {
      child.unref()
      resolve(true)
    })
  })

export const canOpenURL = async (url) => typeof url === 'string' && isUrl(url)
