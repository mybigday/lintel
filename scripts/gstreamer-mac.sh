#!/bin/bash
# GStreamer's official macOS framework, unpacked into the user's cache (no root, not into
# /Library: a shared machine stays as it is). Prints the framework's Versions/1.0, which
# GSTREAMER_FRAMEWORK names (native/build.rs, packaging/gstreamer-runtime.mjs). Not Homebrew's
# GStreamer: its libraries have fixed paths, so a release could not carry them.
set -euo pipefail
v=1.26.10
framework="${XDG_CACHE_HOME:-$HOME/.cache}/lintel-gstreamer/$v"
root="$framework/Versions/1.0"
# .complete: written last, so an unpacking cut short starts again.
if [ ! -f "$root/.complete" ]; then
  base="https://gstreamer.freedesktop.org/data/pkg/osx/$v"
  work=$(mktemp -d)
  rm -rf "$framework"
  mkdir -p "$root"
  for p in "gstreamer-1.0-$v-universal.pkg" "gstreamer-1.0-devel-$v-universal.pkg"; do
    curl -fsSL --retry 5 --retry-all-errors -o "$work/$p" "$base/$p"
    curl -fsSL --retry 5 --retry-all-errors -o "$work/$p.sha256sum" "$base/$p.sha256sum"
    (cd "$work" && shasum -a 256 -c "$p.sha256sum" >&2)
    pkgutil --expand-full "$work/$p" "$work/${p%.pkg}"
    # Each component goes to its install location in the framework: most to Versions/1.0, one
    # (the framework's top-level links) to the framework itself.
    for component in "$work/${p%.pkg}"/*.pkg; do
      [ -d "$component/Payload" ] || continue
      location=$(sed -n 's/.*install-location="\([^"]*\)".*/\1/p' "$component/PackageInfo" | head -n 1)
      target="$framework${location#/Library/Frameworks/GStreamer.framework}"
      mkdir -p "$target"
      ditto "$component/Payload" "$target"
    done
  done
  # The .pc files name the install location: point them here.
  sed -i '' "s|^prefix=.*|prefix=$root|" "$root"/lib/pkgconfig/*.pc
  rm -rf "$work"
  touch "$root/.complete"
fi
echo "$root"
