#!/usr/bin/env bash
# Builds a minimal, static, LGPL FFmpeg (AAC decoder + swresample only) with the MSVC toolchain.
# Run via scripts/build-ffmpeg.ps1, which sets up the MSVC environment and MSYS2.
#
# Usage: build-ffmpeg.sh <prefix>
set -euo pipefail

FFMPEG_VERSION="9.0.3"
FFMPEG_SHA256="ca9648b3add91f598ae8fecdddc18d8e58adc210efff22fd14a3ed39664aa7da"

PREFIX="$1"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
WORK="$ROOT/src-tauri/target/ffmpeg-build"

# MSYS2 ships its own `link.exe` (coreutils); make sure MSVC's linker wins.
CL_DIR="$(dirname "$(command -v cl.exe)")"
export PATH="$CL_DIR:$PATH"

mkdir -p "$WORK"
cd "$WORK"
ARCHIVE="ffmpeg-$FFMPEG_VERSION.tar.xz"
if [ ! -f "$ARCHIVE" ]; then
  curl -fL --retry 3 -o "$ARCHIVE.part" "https://ffmpeg.org/releases/$ARCHIVE"
  mv "$ARCHIVE.part" "$ARCHIVE"
fi
echo "$FFMPEG_SHA256  $ARCHIVE" | sha256sum -c -

rm -rf src
mkdir src
tar -xJf "$ARCHIVE" -C src --strip-components=1
cd src

./configure \
  --toolchain=msvc --arch=x86_64 --target-os=win64 \
  --prefix="$PREFIX" \
  --disable-everything --disable-autodetect \
  --disable-programs --disable-doc --disable-network \
  --disable-avdevice --disable-avformat --disable-avfilter --disable-swscale \
  --enable-swresample --enable-decoder=aac \
  --enable-static --disable-shared \
  --disable-debug --disable-x86asm \
  --extra-cflags="-MD"

make -j"$(nproc)"
mkdir -p "$PREFIX"
find "$PREFIX" -mindepth 1 -delete
make install

# MSVC/Rust expect `name.lib`; older FFmpeg versions name static libs `libname.a`.
shopt -s nullglob
for f in "$PREFIX"/lib/lib*.a; do
  base="$(basename "$f" .a)"
  mv "$f" "$PREFIX/lib/${base#lib}.lib"
done
rm -rf "$PREFIX/lib/pkgconfig" "$PREFIX/share"

cp COPYING.LGPLv2.1 "$PREFIX/LICENSE.LGPLv2.1"
cat > "$PREFIX/BUILD-INFO.txt" <<INFO
FFmpeg $FFMPEG_VERSION (https://ffmpeg.org/releases/$ARCHIVE, sha256 $FFMPEG_SHA256)
License: LGPL-2.1-or-later. Source code: https://ffmpeg.org/releases/$ARCHIVE
Built by TeazPlay scripts/build-ffmpeg.sh with:
$(grep -m1 'FFMPEG_CONFIGURATION' config.h || true)
INFO
echo "$FFMPEG_VERSION" > "$PREFIX/.version"
echo "FFmpeg $FFMPEG_VERSION installed to $PREFIX"
