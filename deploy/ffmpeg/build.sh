#!/bin/sh
# =============================================================================
# A slim ffmpeg and ffprobe under PREFIX (default /opt/ffmpeg), built from
# the running Debian's own source of its ffmpeg package (with Debian's
# patches, so a rebuild brings its security fixes). Used by the build stages
# of the Rave image (Dockerfile) and of the all-in-one image
# (deploy/aio/Dockerfile), each on the Debian its runtime is based on.
#
# Debian's ffmpeg package brings about 380 MB of libraries (X11, Vulkan, SDL,
# Tesseract, ...). This one has every built-in codec, container and filter,
# plus:
#
#   x264, zimg (zscale)  Rave's video previews: what a browser cannot play
#                        (HEVC, 10-bit, HDR from phones) as H.264, HDR tone
#                        mapped to SDR (docs/files.md)
#   Opus, VP8/VP9, WebP  the chat bridges (voice messages, GIFs, stickers)
#   lavfi                the X bridge makes a video of a voice message over
#                        a generated picture
#
# No network protocols, other devices or hardware acceleration. Shared
# libraries the base image does not have are copied next to ffmpeg's own,
# found through its rpath, so the runtime stage needs only PREFIX copied in
# (and the binaries linked onto PATH).
# =============================================================================
set -eu

prefix=${1:-/opt/ffmpeg}

# What the base image has already (the runtime stage starts from the same).
find / -xdev \( -name '*.so' -o -name '*.so.*' \) -printf '%f\n' 2>/dev/null | sort -u >/tmp/base-libs

sed -i 's/^Types: deb$/Types: deb deb-src/' /etc/apt/sources.list.d/debian.sources
apt-get update
apt-get install -y --no-install-recommends build-essential dpkg-dev nasm pkg-config \
    libopus-dev libx264-dev libvpx-dev libwebp-dev libzimg-dev zlib1g-dev

mkdir -p /src
cd /src
apt-get source -q ffmpeg
cd /src/ffmpeg-*/
./configure --prefix="$prefix" --enable-gpl --enable-shared --disable-static \
    --disable-doc --disable-debug --disable-ffplay --disable-autodetect \
    --disable-network --disable-devices --enable-indev=lavfi --disable-hwaccels \
    --enable-zlib --enable-libopus --enable-libx264 --enable-libvpx --enable-libwebp --enable-libzimg \
    --extra-ldflags="-Wl,--disable-new-dtags,-rpath,$prefix/lib"
make -j"$(nproc)"
make install

rm -rf "$prefix/include" "$prefix/lib/pkgconfig" "$prefix/share"
strip --strip-unneeded "$prefix"/bin/* "$prefix"/lib/*.so.*
for lib in $(ldd "$prefix/bin/ffmpeg" "$prefix/bin/ffprobe" | awk '$2 == "=>" && $3 ~ /^\// {print $3}' | sort -u); do
    case $lib in "$prefix"/*) continue ;; esac
    grep -qxF "$(basename "$lib")" /tmp/base-libs || cp -L "$lib" "$prefix/lib/"
done
echo "ffmpeg $(dpkg-parsechangelog -l /src/ffmpeg-*/debian/changelog -S Version)" >"$prefix/VERSION"

# What Rave's video previews need, and the bridges.
"$prefix/bin/ffmpeg" -hide_banner -version | head -n 1
"$prefix/bin/ffmpeg" -hide_banner -encoders | grep -qw libx264
"$prefix/bin/ffmpeg" -hide_banner -encoders | grep -qw libopus
"$prefix/bin/ffmpeg" -hide_banner -filters | grep -qw zscale
"$prefix/bin/ffmpeg" -hide_banner -filters | grep -qw tonemap
# An HLG 10-bit picture tone mapped to SDR as Rave does (backend/src/video_transcode.rs).
"$prefix/bin/ffmpeg" -v error -f lavfi -i testsrc2=d=0.2:s=64x48 \
    -vf format=yuv420p10le,zscale=tin=arib-std-b67:pin=bt2020:min=bt2020nc:t=linear:npl=100:p=bt2020,format=gbrpf32le,zscale=p=bt709,tonemap=tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,format=yuv420p \
    -c:v libx264 -f mp4 -movflags frag_keyframe+empty_moov -y /dev/null
