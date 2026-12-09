#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")"
REV=19a6ac08d22ca997f8938ab592dbe74751aa7e45
if [ "$(git -C deps/ps5-rust rev-parse HEAD 2>/dev/null)" != "$REV" ]; then
    rm -rf deps/ps5-rust
    git clone -q https://github.com/neokuze/ps5-rust deps/ps5-rust
    git -C deps/ps5-rust -c advice.detachedHead=false checkout -q "$REV"
fi
