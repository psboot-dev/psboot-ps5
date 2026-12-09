#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")"
./deps.sh
export PS5_LINUX_LOADER_SRC="${PS5_LINUX_LOADER_SRC:-$PWD/deps/ps5-linux-loader}"
[ -d "$PS5_LINUX_LOADER_SRC" ] || git clone -q --depth 1 https://github.com/ps5-linux/ps5-linux-loader "$PS5_LINUX_LOADER_SRC"
export PS5_PAYLOAD_SDK="${PS5_PAYLOAD_SDK:-/opt/ps5-payload-sdk}"
T=x86_64-sie-ps5-std
env CARGO_TARGET_X86_64_SIE_PS5_STD_LINKER="$PS5_PAYLOAD_SDK/bin/prospero-clang" \
    "CC_$T=$PS5_PAYLOAD_SDK/bin/prospero-clang" "AR_$T=$PS5_PAYLOAD_SDK/bin/prospero-ar" \
    cargo build --release --locked --target "deps/ps5-rust/targets/$T.json" \
    -Zbuild-std=std,panic_abort -Zjson-target-spec
"$PS5_PAYLOAD_SDK/bin/prospero-strip" -o psboot.elf "target/$T/release/psboot"
ls -l psboot.elf
