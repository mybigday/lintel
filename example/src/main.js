// The main thread: the platform loop. The app (app.js) runs on the app thread.
import { startApp } from '../../src/app.js'

startApp(new URL('./app.mjs', import.meta.url))
