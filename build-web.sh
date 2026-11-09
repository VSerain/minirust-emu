#!/bin/sh
# Builds the emulator core to WebAssembly next to the page.
set -e
cd "$(dirname "$0")"
cargo build --release -p echo-wasm --target wasm32-unknown-unknown
cp target/wasm32-unknown-unknown/release/echo_wasm.wasm web/echo.wasm
ls -la web/echo.wasm
