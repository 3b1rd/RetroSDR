#!/usr/bin/env bash
#
# Builds RetroSDR for 32-bit ARM Linux (armv7-unknown-linux-gnueabihf) inside an Ubuntu 24.04
# container, so the result matches the libraries on Ubuntu 24.04 devices such as the PicoCalc
# with a Luckfox Lyra.
#
# Usage:  scripts/build-armv7.sh
# Output: dist/retrosdr-armv7-linux-gnueabihf and dist/SHA256SUMS
#
# Requirements: podman or docker, plus ARM emulation on the host (qemu-user-static with binfmt;
# Docker Desktop includes it). Set CONTAINER_RUNTIME=docker or CONTAINER_RUNTIME=podman to
# choose the runtime explicitly. The first run takes a while because everything is compiled under
# emulation; later runs reuse the cached toolchain and dependencies.
#
# Why the extra steps below
# -------------------------
# Ubuntu 24.04 and Debian 13 use a 64-bit `time_t` on 32-bit ARM, and libasound follows that.
# The Rust `libc` crate assumes a 32-bit `time_t` unless told otherwise, so the `alsa` crate
# hands libasound a buffer that is too small for a timestamp. The overflow corrupts the stack and
# the program crashes with a segmentation fault as soon as audio starts. This script therefore
#
#   1. builds with RUST_LIBC_UNSTABLE_GNU_TIME_BITS=64 (and the required FILE_OFFSET_BITS=64), so
#      `libc` uses the 64-bit layout, and
#   2. builds `alsa` from a patched copy, because with the 64-bit layout its three
#      `timespec { tv_sec: 0, tv_nsec: 0 }` literals no longer compile; they become
#      `timespec::default()`. The patch is applied to a temporary copy and the sources in this
#      repository are not touched.
#
# Drop both workarounds once the dependency handles 64-bit time_t itself.

set -euo pipefail

cd "$(dirname "$0")/.."

IMAGE="docker.io/library/ubuntu:24.04"
TARGET_NAME="retrosdr-armv7-linux-gnueabihf"

# Pick the container runtime.
RUNTIME="${CONTAINER_RUNTIME:-}"
if [ -z "$RUNTIME" ]; then
    if command -v podman >/dev/null 2>&1; then
        RUNTIME=podman
    elif command -v docker >/dev/null 2>&1; then
        RUNTIME=docker
    else
        echo "error: neither podman nor docker was found" >&2
        exit 1
    fi
fi

# A missing emulator only shows up later as a confusing "exec format error", so warn early.
case "$(uname -m)" in
    armv7*|armv8l) ;;
    *)
        if [ -d /proc/sys/fs/binfmt_misc ] && [ ! -e /proc/sys/fs/binfmt_misc/qemu-arm ]; then
            echo "warning: no qemu-arm handler is registered, so the ARM container may not start." >&2
            echo "         On Fedora: sudo dnf install qemu-user-static && sudo systemctl restart systemd-binfmt" >&2
            echo "         On Debian/Ubuntu: sudo apt install qemu-user-static binfmt-support" >&2
        fi
        ;;
esac

TTY_FLAG=()
if [ -t 0 ] && [ -t 1 ]; then
    TTY_FLAG=(-t)
fi

mkdir -p dist

# This script runs inside the container.
read -r -d '' INNER <<'INNER_EOF' || true
set -euo pipefail

apt-get update
apt-get install -y --no-install-recommends \
    curl ca-certificates build-essential pkg-config librtlsdr2 libasound2-dev

if [ ! -x "$HOME/.cargo/bin/cargo" ]; then
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
fi
. "$HOME/.cargo/env"

export CARGO_TARGET_DIR=/tmp/target
export RUST_LIBC_UNSTABLE_GNU_TIME_BITS=64
export RUST_LIBC_UNSTABLE_GNU_FILE_OFFSET_BITS=64

# Build from a copy so the repository (and its Cargo.lock) stay untouched.
rm -rf /tmp/build
mkdir /tmp/build
tar -C /src --exclude=./target --exclude=./dist --exclude=./.git -cf - . | tar -C /tmp/build -xf -
cd /tmp/build

cargo fetch

ALSA_VERSION="$(awk '/^name = "alsa"$/ { getline; gsub(/"/, "", $3); print $3; exit }' Cargo.lock)"
if [ -z "$ALSA_VERSION" ]; then
    echo "error: the alsa crate is not in Cargo.lock" >&2
    exit 1
fi

ALSA_SRC="$(ls -d "$HOME"/.cargo/registry/src/*/alsa-"$ALSA_VERSION" | head -n 1)"
rm -rf /tmp/alsa-patched
cp -r "$ALSA_SRC" /tmp/alsa-patched
sed -i 's/timespec {tv_sec: 0, tv_nsec: 0}/timespec::default()/' /tmp/alsa-patched/src/pcm.rs

if grep -q 'timespec *{ *tv_sec' /tmp/alsa-patched/src/pcm.rs; then
    echo "error: the alsa $ALSA_VERSION source no longer matches the expected patch" >&2
    exit 1
fi

cargo build --release --config 'patch.crates-io.alsa.path="/tmp/alsa-patched"'

BIN=/tmp/target/release/retrosdr

# The binary must link the real librtlsdr 2.x and libasound.
readelf -d "$BIN" > /tmp/dynamic.txt
grep -q 'librtlsdr.so.2' /tmp/dynamic.txt || { echo "error: librtlsdr.so.2 is not a dependency" >&2; exit 1; }
grep -q 'libasound.so.2' /tmp/dynamic.txt || { echo "error: libasound.so.2 is not a dependency" >&2; exit 1; }

mkdir -p /src/dist
cp "$BIN" "/src/dist/$TARGET_NAME"
(cd /src/dist && sha256sum "$TARGET_NAME" > SHA256SUMS)

echo
echo "Dynamic dependencies:"
grep NEEDED /tmp/dynamic.txt
echo
echo "Highest glibc version required:"
objdump -T "$BIN" | grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -n 1
INNER_EOF

"$RUNTIME" run --rm -i ${TTY_FLAG[@]+"${TTY_FLAG[@]}"} \
    --platform linux/arm/v7 \
    -e "TARGET_NAME=$TARGET_NAME" \
    -v "$PWD":/src:Z \
    -v retrosdr-cargo:/root/.cargo \
    -v retrosdr-rustup:/root/.rustup \
    -v retrosdr-target:/tmp/target \
    -w /src \
    "$IMAGE" bash -c "$INNER"

# Rootful Docker leaves root-owned files behind.
if [ "$RUNTIME" = docker ]; then
    "$RUNTIME" run --rm -v "$PWD/dist":/dist "$IMAGE" chown -R "$(id -u):$(id -g)" /dist 2>/dev/null || true
fi

echo
echo "Done:"
ls -lh "dist/$TARGET_NAME"
cat dist/SHA256SUMS
