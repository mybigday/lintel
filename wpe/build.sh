#!/bin/bash
# Build our own WPE WebKit for the Linux addon (docs/design.md §11.11):
# libwpe, WPEBackend-fdo and WPE WebKit, on Ubuntu 22.04 (the oldest system we support), into
# one tarball with the headers, the pkg-config files and the libraries the app ships.
#
#   wpe/build.sh <work folder> [step...]     steps: deps configure build package (default: all)
#
# The packages it needs: `wpe/build.sh --apt` (Dockerfile and CI install them). J sets the
# compile jobs (default: the CPU count; each takes up to about 2 GB of memory).
#
# The tarball (<work>/lintel-wpe-<version>-<arch>.tar.xz) unpacks to lintel-wpe/:
#   include/, lib/pkgconfig/  to build the addon (PKG_CONFIG_PATH; the paths are relative)
#   lib/*.so.*, lib/wpe-webkit-2.0/  what the app ships in lib/ next to the addon
set -euo pipefail

WPE=2.54.6
LIBWPE=1.16.3
FDO=1.16.1

if [ "${1:-}" = --apt ]; then
  echo clang-18 lld-18 libstdc++-12-dev cmake ninja-build meson pkg-config gperf ruby python3 \
    unifdef perl bison flex patch patchelf xz-utils curl ca-certificates \
    libglib2.0-dev libharfbuzz-dev libicu-dev libjpeg-dev libepoxy-dev libgcrypt20-dev \
    libsoup-3.0-dev libtasn1-6-dev libxkbcommon-dev libxml2-dev libpng-dev libsqlite3-dev \
    libwebp-dev zlib1g-dev libfreetype-dev libwoff-dev libxslt1-dev liblcms2-dev libdrm-dev \
    libgbm-dev libegl-dev libgles-dev libwayland-dev wayland-protocols libwayland-bin \
    libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev libgstreamer-plugins-bad1.0-dev \
    libseccomp-dev bubblewrap xdg-dbus-proxy libavif-dev
  exit
fi

here=$(cd "$(dirname "$0")" && pwd)
work=$(mkdir -p "$1" && cd "$1" && pwd)
shift
steps=${*:-deps configure build package}
prefix=$work/prefix
multiarch=$(gcc -print-multiarch 2>/dev/null || echo "$(uname -m)-linux-gnu")
export CC=${CC:-clang-18} CXX=${CXX:-clang++-18}
export PKG_CONFIG_PATH=$prefix/lib/pkgconfig
jobs=${J:-$(nproc)}

mkdir -p "$work/src"
cd "$work/src"
for t in libwpe-$LIBWPE wpebackend-fdo-$FDO wpewebkit-$WPE; do
  [ -d "$t" ] || { curl -fsSLO "https://wpewebkit.org/releases/$t.tar.xz" && tar -xf "$t.tar.xz"; }
done

for step in $steps; do
  SECONDS=0
  case $step in
  deps)
    for t in libwpe-$LIBWPE wpebackend-fdo-$FDO; do
      (cd "$t" && { [ -d b ] || meson setup -Dprefix="$prefix" -Dlibdir=lib -Dbuildtype=release b \
        >/dev/null; } && ninja -C b install >/dev/null)
    done
    ;;
  configure)
    cd wpewebkit-$WPE
    for p in "$here"/patches/*.patch; do
      mark=.lintel-$(basename "$p")
      [ -f "$mark" ] || { patch -p1 <"$p" && touch "$mark"; }
    done
    cd ..
    # Off: what the app does not use (the WPE Platform API: we use libwpe and WPEBackend-fdo;
    # docs, introspection, speech, spelling, gamepads, WebDriver) or what would add system
    # packages. WOFF2 comes with FreeType.
    # shellcheck disable=SC2016 # $ORIGIN is for the linker
    cmake -S wpewebkit-$WPE -B "$work/build" -GNinja -DPORT=WPE -DCMAKE_BUILD_TYPE=Release \
      -DCMAKE_INSTALL_PREFIX="$prefix" -DCMAKE_INSTALL_LIBDIR=lib \
      -DCMAKE_INSTALL_RPATH='$ORIGIN:$ORIGIN/..' -DUSE_LD_LLD=ON \
      -DENABLE_DOCUMENTATION=OFF -DENABLE_INTROSPECTION=OFF -DENABLE_JOURNALD_LOG=OFF \
      -DENABLE_WPE_PLATFORM=OFF -DENABLE_WPE_QT_API=OFF -DENABLE_MINIBROWSER=OFF \
      -DENABLE_API_TESTS=OFF -DENABLE_WEBDRIVER=OFF -DENABLE_SPELLCHECK=OFF \
      -DENABLE_SPEECH_SYNTHESIS=OFF -DENABLE_GAMEPAD=OFF -DUSE_FLITE=OFF -DUSE_ATK=OFF \
      -DUSE_LIBBACKTRACE=OFF -DUSE_LIBHYPHEN=OFF -DUSE_JPEGXL=OFF \
      -DUSE_SYSTEM_SYSPROF_CAPTURE=OFF >"$work/configure.log" ||
      { tail -40 "$work/configure.log"; exit 1; }
    ;;
  build)
    ninja -C "$work/build" -j"$jobs" >"$work/build.log" 2>&1 || { tail -60 "$work/build.log"; exit 1; }
    ninja -C "$work/build" install >/dev/null
    ;;
  package)
    out=$work/package/lintel-wpe
    lib=$out/lib
    rm -rf "$work/package"
    mkdir -p "$lib/pkgconfig" "$lib/wpe-webkit-2.0/injected-bundle"
    cp -R "$prefix/include" "$out/"
    for pc in wpe-webkit-2.0 wpebackend-fdo-1.0 wpe-1.0; do
      sed "s#$prefix#\${pcfiledir}/../..#g" "$prefix/lib/pkgconfig/$pc.pc" >"$lib/pkgconfig/$pc.pc"
    done
    for l in libWPEWebKit-2.0 libWPEBackend-fdo-1.0 libwpe-1.0; do
      cp -L "$prefix/lib/$l.so.1" "$lib/"
      ln -s $l.so.1 "$lib/$l.so"
    done
    cp "$prefix"/libexec/wpe-webkit-2.0/WPE*Process "$lib/wpe-webkit-2.0/"
    cp "$prefix"/lib/wpe-webkit-2.0/injected-bundle/*.so "$lib/wpe-webkit-2.0/injected-bundle/"
    # System libraries that a stock Ubuntu 22.04 desktop does not have (its ISO manifest):
    # libsoup 3, and AVIF with its decoders. And those that newer systems have under another
    # soname: ICU 70 (its symbols carry the version, so it can load next to the system one;
    # with the harfbuzz-icu that uses it), libjpeg 8 (Debian has 62), abseil 20210324 (libgav1's),
    # libxml2 2.9 (2.14 is libxml2.so.16: Ubuntu 26.04, current Yocto; with the libxslt that
    # uses it, as the system libxslt links .so.16).
    for l in libsoup-3.0.so.0 libavif.so.13 libaom.so.3 libdav1d.so.5 libgav1.so.0 libyuv.so.0 \
      libicudata.so.70 libicui18n.so.70 libicuuc.so.70 libharfbuzz-icu.so.0 libjpeg.so.8 \
      libxml2.so.2 libxslt.so.1; do
      cp -L "/usr/lib/$multiarch/$l" "$lib/"
    done
    for a in synchronization graphcycles_internal stacktrace symbolize time malloc_internal base \
      spinlock_wait raw_logging_internal debugging_internal demangle_internal strings time_zone \
      int128 strings_internal throw_delegate; do
      cp -L "/usr/lib/$multiarch/libabsl_$a.so.20210324" "$lib/"
    done
    find "$lib" -type f \( -name '*.so*' -o -name 'WPE*Process' \) -exec strip --strip-unneeded {} +
    # A RUNPATH applies only to the library's own dependencies: each bundled one needs it.
    patchelf --set-rpath '$ORIGIN' "$lib"/*.so.*
    patchelf --set-rpath '$ORIGIN/../..' "$lib"/wpe-webkit-2.0/injected-bundle/*.so
    tarball=$work/lintel-wpe-$WPE-$(uname -m).tar.xz
    tar -C "$work/package" -cJf "$tarball" lintel-wpe
    echo "$(du -sh --apparent-size "$lib" | cut -f1) in lib/, $(du -h "$tarball" | cut -f1) $tarball"
    ;;
  *)
    echo "unknown step: $step" >&2
    exit 1
    ;;
  esac
  echo "$step: ${SECONDS}s"
done
