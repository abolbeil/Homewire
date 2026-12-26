#!/usr/bin/env bash
# Builds the Windows programs on Linux. Needs: rustup, mingw-w64, nasm.
#   Debian/Ubuntu: sudo apt install mingw-w64 nasm
# The .exe files are linked statically and need no extra DLLs.
set -euo pipefail
cd "$(dirname "$0")/.."
T=x86_64-pc-windows-gnu
CXX=x86_64-w64-mingw32-g++-posix
command -v $CXX >/dev/null || CXX=x86_64-w64-mingw32-g++
LIBS=$(dirname "$($CXX -print-file-name=libstdc++.a)")
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS="-C target-feature=+crt-static -C link-args=-static -L native=$LIBS"
export CXXSTDLIB_x86_64_pc_windows_gnu="static=stdc++"
EXTRA=()
if ! rustup target list --installed 2>/dev/null | grep -q $T; then
  # Without network access to rustup, build the standard library from source
  # (needs the matching rust-src component).
  rustup target add $T 2>/dev/null || { export RUSTC_BOOTSTRAP=1; EXTRA=(-Zbuild-std=std,panic_unwind); }
fi
cargo build --release --locked --workspace --target $T "${EXTRA[@]}"
mkdir -p dist/windows
cp target/$T/release/{HomewireHost,HomewireClient,hwnet}.exe dist/windows/ 2>/dev/null ||
  { echo 'some programs were not built'; exit 1; }
ls -l dist/windows
