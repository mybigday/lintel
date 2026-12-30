#!/bin/bash
# The macOS prebuilt packages (arm64, and x64 cross-built), on an Apple silicon Mac, while the
# Release workflow builds Linux and Windows (docs/release.md). Run in a clean checkout of the
# release tag; the .tgz files go to the folder given (default: ./prebuilt). Needs Rust with the
# x86_64-apple-darwin target, Node and Bun; GStreamer goes into the user's cache
# (scripts/gstreamer-mac.sh). build-native.mjs --prebuilt keeps this machine's paths out.
set -euo pipefail
cd "$(dirname "$0")/.."
out=$(mkdir -p "${1:-prebuilt}" && cd "${1:-prebuilt}" && pwd)
test -z "$(git status --porcelain)" || { echo 'release-mac: the checkout has changes'; exit 1; }
root=$(bash scripts/gstreamer-mac.sh)
export GSTREAMER_FRAMEWORK="$root" PKG_CONFIG_PATH="$root/lib/pkgconfig" PATH="$root/bin:$PATH"
bun i --frozen-lockfile
work=$(mktemp -d)
for arch in arm64 x64; do
  target=$([ "$arch" = x64 ] && echo '--target x86_64-apple-darwin' || true)
  # GStreamer's framework is universal: its pkg-config serves the x64 cross build too.
  # shellcheck disable=SC2086
  PKG_CONFIG_ALLOW_CROSS=1 node scripts/build-native.mjs --prebuilt $target
  node scripts/prebuilt.mjs pack "$work" "$arch"
  (cd "$work/react-native-lintel-darwin-$arch" && npm pack --pack-destination "$out")
done
rm -rf "$work"
ls -la "$out"
