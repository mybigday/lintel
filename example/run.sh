#!/bin/sh
# Build the example and run it. Arguments go to the app, for example:
#   sh example/run.sh --backend=offscreen --snapshot=example.png --wait=2000
here=$(cd "$(dirname "$0")" && pwd)
export LINTEL_ADDON="${LINTEL_ADDON:-$here/../native/lintel.node}"
node "$here/build.mjs" && exec node --enable-source-maps "$here/dist/main.mjs" "$@"
