#!/bin/sh
# Serves the emulator; browsers refuse workers and audio on file:// pages.
cd "$(dirname "$0")"
[ -f web/minirust-emu.wasm ] || ./build-web.sh
echo "Ouvre http://127.0.0.1:8123 (Ctrl+C pour arrêter)"
cd web && exec python3 -m http.server 8123 --bind 127.0.0.1
