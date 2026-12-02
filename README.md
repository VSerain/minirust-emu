<p align="center"><img src="assets/logo.svg" alt="logo minirust-emu" width="128"></p>

# minirust-emu

*Français · [English](README.en.md)*

Émulateur **non officiel** du baladeur **Snowsky Echo Mini**, en Rust, dans le navigateur
ou en ligne de commande. Il fait tourner le firmware d'origine sans modification : écran,
boutons, son, mémoire interne, carte SD, USB, Bluetooth simulé.

Ce projet n'est ni affilié à FiiO/Snowsky ni approuvé par eux. « Snowsky » et « Echo Mini »
sont des marques de leurs propriétaires, citées seulement pour dire quel appareil est émulé.

Il a servi à retrouver le fonctionnement du matériel (puce Rockchip RKnano, deux cœurs
Cortex-M3, deux DAC CS43131) et à écrire un firmware libre : voir le dépôt **minirust**.

## Organisation

| Dossier | Contenu |
|---|---|
| `crates/core` | l'émulateur : CPU Thumb-2, SoC, périphériques, disques FAT32 virtuels |
| `crates/cli` | l'émulateur en ligne de commande, pour les tests et le débogage |
| `crates/wasm` | l'émulateur compilé pour le navigateur |
| `web/` | la page de l'émulateur |
| `tools/` | parcours de test, comparaisons de firmwares, captures |
| `docs/HARDWARE_MAP.md` | carte des accès matériel relevés sur le firmware d'origine |

## Ce qu'il faut

- Rust, avec la cible `wasm32-unknown-unknown` pour la version web :
  `rustup target add wasm32-unknown-unknown`
- Python 3 (et Pillow) pour les outils
- **ta propre copie** d'une image de firmware (`HIFIEC40.IMG` pour le modèle 8 Go,
  `MINIV400.IMG` pour le 512 Mo), à télécharger chez Snowsky, ou une image construite avec
  minirust. Aucune n'est dans ce dépôt.

## Dans le navigateur

```sh
./serve.sh
```

Ouvre <http://127.0.0.1:8123> (pas `web/index.html` directement : le navigateur bloquerait
le Worker et l'audio). Dépose une image `.IMG`, puis choisis un dossier pour la mémoire
interne et, si tu veux, un pour la carte SD. Le clavier ou les boutons à l'écran
remplacent ceux du lecteur. Un casque Bluetooth simulé peut s'y connecter.

## En ligne de commande

```sh
cargo build --release -p minirust-emu
./target/release/minirust-emu HIFIEC40.IMG 2000000000 --internal ./musique --shot ecran.ppm --wav sortie.wav
python3 tools/ppm2png.py ecran.ppm ecran.png
```

`--keys "instruction:touche:1,..."` simule des appuis (0 marche, 1 moins, 2 plus, 3 lecture,
4 menu, 5 retour). `--repl` ouvre un mode piloté, dont se sert `tools/explore.py` pour jouer
un parcours de touches et garder une capture d'écran et une trace matérielle à chaque étape.

## Tests et comparaisons

- `tools/difftest.py` compare le CPU émulé à Unicorn, instruction par instruction.
- `tools/parcours.py AVANT.IMG APRES.IMG` joue des parcours d'interface sur deux images et
  compare les captures au pixel près.
- `tools/explore.py` et `tools/sheet.py` : parcours libres et planches de captures.
- `tools/perfdiff.py ORIGINAL.IMG AUTRE.IMG --internal DOSSIER` compare l'usage du
  processeur et de la mémoire sur les mêmes actions.
- `tools/hwdiff.py` compare l'état laissé dans le matériel (horloges, resets, broches), et la
  commande `warnings` de l'émulateur signale un périphérique utilisé sans sa broche ou son
  horloge.
- `tools/screen_off_test.py`, `tools/bt_buttons_test.py` : lecture écran éteint, boutons
  avec un casque Bluetooth, vérifiés au son produit.

L'émulateur ne reproduit pas les délais du vrai matériel (mémoire flash, carte SD) : un
essai qui passe ici ne prouve rien pour l'écriture sur un vrai lecteur.

## Licence

**MIT OR Apache-2.0**, au choix (`LICENSE-MIT`, `LICENSE-APACHE`).
