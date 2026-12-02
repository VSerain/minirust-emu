#!/bin/sh
# Builds the emulator core to WebAssembly next to the page.
set -e
cd "$(dirname "$0")"
cargo build --release -p minirust-emu-wasm --target wasm32-unknown-unknown
cp target/wasm32-unknown-unknown/release/minirust_emu_wasm.wasm web/minirust-emu.wasm
ls -la web/minirust-emu.wasm
