<p align="center"><img src="assets/logo.svg" alt="minirust-emu logo" width="128"></p>

# minirust-emu

*[Français](README.md) · English*

**Unofficial** emulator for the **Snowsky Echo Mini** music player, written in Rust, for
the browser or the command line. It runs the stock firmware unmodified: screen, keys,
sound, internal memory, SD card, USB, simulated Bluetooth.

This project is neither affiliated with nor endorsed by FiiO/Snowsky. "Snowsky" and
"Echo Mini" are trademarks of their owners, mentioned only to say which device is
emulated.

It was used to work out how the hardware behaves (Rockchip RKnano chip, two Cortex-M3
cores, two CS43131 DACs) and to write a free firmware: see the **minirust** repository.

Code comments are written in French.

## Layout

| Folder | Contents |
|---|---|
| `crates/core` | the emulator: Thumb-2 CPU, SoC, peripherals, virtual FAT32 disks |
| `crates/cli` | the command-line emulator, for tests and debugging |
| `crates/wasm` | the emulator compiled for the browser |
| `web/` | the emulator page |
| `tools/` | test walkthroughs, firmware comparisons, captures |
| `docs/HARDWARE_MAP.md` | map of the hardware accesses recorded from the stock firmware |

## Requirements

- Rust, with the `wasm32-unknown-unknown` target for the web version:
  `rustup target add wasm32-unknown-unknown`
- Python 3 (and Pillow) for the tools
- **your own copy** of a firmware image (`HIFIEC40.IMG` for the 8 GB model, `MINIV400.IMG`
  for the 512 MB one), downloaded from Snowsky, or an image built with minirust. None is
  included in this repository.

## In the browser

```sh
./serve.sh
```

Open <http://127.0.0.1:8123> (not `web/index.html` directly: the browser would block the
Worker and audio). Drop a `.IMG` image, then pick a folder for the internal memory and,
optionally, one for the SD card. The keyboard or on-screen buttons replace the player's
keys. A simulated Bluetooth headset can connect to it.

## On the command line

```sh
cargo build --release -p minirust-emu
./target/release/minirust-emu HIFIEC40.IMG 2000000000 --internal ./music --shot screen.ppm --wav out.wav
python3 tools/ppm2png.py screen.ppm screen.png
```

`--keys "instruction:key:1,..."` simulates key presses (0 power, 1 minus, 2 plus, 3 play,
4 menu, 5 back). `--repl` opens a scripted mode, used by `tools/explore.py` to play a key
sequence and keep a screenshot and a hardware trace at each step.

## Tests and comparisons

- `tools/difftest.py` compares the emulated CPU against Unicorn, instruction by
  instruction.
- `tools/parcours.py BEFORE.IMG AFTER.IMG` plays UI walkthroughs on two images and
  compares the screenshots pixel by pixel.
- `tools/explore.py` and `tools/sheet.py`: free walkthroughs and contact sheets.
- `tools/perfdiff.py STOCK.IMG OTHER.IMG --internal FOLDER` compares CPU and memory use on
  the same actions.
- `tools/hwdiff.py` compares the hardware state left behind (clocks, resets, pins), and the
  emulator's `warnings` command reports a peripheral used without its pin or clock.
- `tools/screen_off_test.py`, `tools/bt_buttons_test.py`: playback with the screen off,
  keys with a Bluetooth headset, checked against the produced sound.

The emulator does not reproduce real hardware timings (flash memory, SD card): a test that
passes here proves nothing about writing to a real player.

## License

**MIT OR Apache-2.0**, at your option (`LICENSE-MIT`, `LICENSE-APACHE`).
