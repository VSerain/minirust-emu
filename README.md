# Echo Mini Emulator

Émulateur matériel du baladeur Snowsky Echo Mini (Rockchip RKnano, double Cortex-M3),
en Rust compilé en WebAssembly. Il exécute le firmware d'origine sans modification.

## Lancer

```sh
rustup target add wasm32-unknown-unknown
./serve.sh
```

Ouvre <http://127.0.0.1:8123> (pas le fichier `index.html` directement : le navigateur bloquerait le Worker et l'audio), dépose un `HIFIECxx.IMG` ou `MINIVxx.IMG`, puis choisis
tes dossiers pour la mémoire interne et la carte SD.

## Déboguer en ligne de commande

```sh
cargo build --release -p echo-cli
./target/release/echo-cli HIFIEC40.IMG 2000000000 --internal ./musique --shot ecran.ppm --wav sortie.wav
python3 tools/ppm2png.py ecran.ppm ecran.png
```

`--keys "instruction:touche:1,..."` simule des appuis (0 marche, 1 moins, 2 plus, 3 lecture,
4 menu, 5 retour).

## Organisation

| Dossier | Contenu |
|---|---|
| `crates/core` | CPU, SoC, périphériques, FAT32 virtuel |
| `crates/cli` | exécution sans interface pour le débogage |
| `crates/wasm` | interface exportée au navigateur |
| `web` | application web |
| `tools/difftest.py` | test différentiel du CPU contre Unicorn |
| `docs/HARDWARE_API.md` | référence matériel pour écrire ton propre firmware |
