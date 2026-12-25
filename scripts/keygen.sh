#!/usr/bin/env bash
# Creates this machine's key and self-signed certificate. Nothing leaves the machine.
#   scripts/keygen.sh client      (laptop)
#   scripts/keygen.sh host        (only for tests on Linux)
set -euo pipefail
ROLE=${1:-client}
BIN=${BIN:-$(dirname "$0")/../target/release}
"$BIN/homewire-$ROLE" init
