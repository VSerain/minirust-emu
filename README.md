# echo-mini-hack

Comprendre, émuler et remplacer le firmware du baladeur **Snowsky Echo Mini** (FiiO),
un lecteur audio construit sur une puce Rockchip RKnano (deux cœurs Cortex-M3, deux DAC
CS43131).

Le projet a trois étages, chacun bâti sur le précédent :

1. **Un émulateur** du lecteur, en Rust, dans le navigateur ou en ligne de commande. Il fait
   tourner le firmware d'origine sans modification : écran, boutons, son, mémoire interne,
   carte SD, Bluetooth simulé.
2. **Un SDK** (`sdk/`) qui décrit le matériel, retrouvé en observant le firmware d'origine
   dans l'émulateur. C'est le seul code qui touche aux registres.
3. **Un firmware libre** (`firmware/`), réécrit en Rust sur ce SDK, à parité avec le
   firmware d'origine V4.0, et un **firmware de diagnostic** (`diag/`) pour un premier
   essai prudent sur un vrai lecteur.

> **État** : tout fonctionne dans l'émulateur, rien n'a encore tourné sur un vrai lecteur.
> Ne flashe pas un lecteur sans avoir lu « Essayer sur un vrai lecteur » plus bas.

## Organisation

| Dossier | Contenu |
|---|---|
| `crates/core` | l'émulateur : CPU Thumb-2, SoC, périphériques, disques FAT32 virtuels |
| `crates/cli` | l'émulateur en ligne de commande, pour les tests et le débogage |
| `crates/wasm` | l'émulateur compilé pour le navigateur |
| `web/` | la page de l'émulateur |
| `sdk/` | le SDK matériel : un module par composant (écran, boutons, DAC, stockage, Bluetooth…) |
| `firmware/` | le firmware libre ; voir `firmware/README.md` |
| `diag/` | le firmware de diagnostic ; voir `diag/README.md` |
| `tools/` | extraction du firmware d'origine, empaquetage, parcours de test, flashage |
| `docs/HARDWARE_API.md` | la référence du matériel, pour écrire son propre firmware |
| `docs/HARDWARE_MAP.md` | carte des accès matériel relevés sur le firmware d'origine |
| `docs/ROADMAP_FIRMWARE.md` | ce qui est fait, ce qui reste, et les différences voulues avec l'origine |

## Ce qu'il faut

- Rust, avec les cibles `wasm32-unknown-unknown` (émulateur web) et `thumbv7m-none-eabi`
  (firmwares) : `rustup target add wasm32-unknown-unknown thumbv7m-none-eabi`
- `arm-none-eabi-binutils` (`objcopy`, `size`) et Python 3 pour empaqueter les firmwares
- une image du firmware d'origine (`HIFIEC40.IMG` pour le modèle 8 Go, `MINIV400.IMG` pour
  le 512 Mo), à télécharger chez Snowsky. Elle n'est pas dans ce dépôt.

## L'émulateur

### Dans le navigateur

```sh
./serve.sh
```

Ouvre <http://127.0.0.1:8123> (pas `web/index.html` directement : le navigateur bloquerait
le Worker et l'audio). Dépose une image `.IMG`, puis choisis un dossier pour la mémoire
interne et, si tu veux, un pour la carte SD. Le clavier ou les boutons à l'écran
remplacent ceux du lecteur. Un casque Bluetooth simulé peut s'y connecter.

### En ligne de commande

```sh
cargo build --release -p echo-cli
./target/release/echo-cli HIFIEC40.IMG 2000000000 --internal ./musique --shot ecran.ppm --wav sortie.wav
python3 tools/ppm2png.py ecran.ppm ecran.png
```

`--keys "instruction:touche:1,..."` simule des appuis (0 marche, 1 moins, 2 plus, 3 lecture,
4 menu, 5 retour). `--repl` ouvre un mode piloté, dont se sert `tools/explore.py` pour jouer
un parcours de touches et garder une capture d'écran et une trace matérielle à chaque étape :
c'est ainsi que le firmware libre est comparé à l'original, écran par écran.

## Le firmware libre

```sh
cp ~/Téléchargements/HIFIEC40.IMG .   # une fois : ses images, police, textes et décodeurs sont extraits
./firmware/build.sh
```

Produit `firmware/ECHORUST.IMG` (8 Go) et `firmware/MINIRUST.IMG` (512 Mo), à déposer dans
l'émulateur. Il refait l'interface et le comportement de l'origine : explorateur,
médiathèque (artistes, albums, genres, listes `.m3u`), écran de lecture avec pochettes et
paroles, égaliseurs dont un personnalisé, filtre, gain, balance, thèmes, horloge,
Bluetooth, mise à jour, reprise de lecture. Les décodeurs audio sont encore ceux de
l'origine, qui tournent sur le second cœur.

Quelques différences sont voulues : médiathèque commune à la mémoire interne et à la carte,
titres plutôt que noms de fichiers, listes `.m3u` dans la médiathèque. Les favoris, la
suppression de fichiers, le formatage et la lecture de l'ALAC ont été retirés. La liste complète est dans
`docs/ROADMAP_FIRMWARE.md`.

L'image produite contient des éléments extraits du firmware d'origine (images, police,
textes, décodeurs) : garde-la pour ton usage, ne la redistribue pas.

## Le firmware de diagnostic

```sh
./diag/build.sh
```

Produit `diag/DIAGECHO.IMG` et `diag/MINIDIAG.IMG`. Ce firmware minimal n'utilise que la mise
en route, l'écran et les boutons, sans rien de l'origine. Il affiche le modèle du processeur,
sa fréquence mesurée et la taille réelle de la RAM. C'est le premier essai prévu sur un vrai
lecteur : s'il s'affiche, la base du SDK fonctionne sur le matériel.

## Essayer sur un vrai lecteur

Rien de ce dépôt n'a encore tourné sur du matériel. Les points inconnus sont listés dans
`docs/ROADMAP_FIRMWARE.md`, section « Avant tout essai sur un vrai lecteur ».

- Essaie sur un lecteur de rechange, pas sur celui de tous les jours.
- Passe **uniquement** par le mode MaskRom, avec `sudo tools/flash_maskrom.sh IMAGE.IMG`.
  Ne dépose jamais une image modifiée dans la mémoire du lecteur : la mise à jour intégrée
  peut boucler sans fin.
- Pour revenir à l'original, relance le même script avec l'image d'origine du même modèle.

## Tests

- `tools/difftest.py` compare le CPU émulé à Unicorn, instruction par instruction.
- `firmware/decoders/` contient un décodeur FLAC en Rust, testé contre ffmpeg sur PC.
- Les parcours de `tools/explore.py` et les planches de `tools/sheet.py` servent à comparer
  le firmware libre à l'original dans l'émulateur.
- `tools/perfdiff.py ORIGINAL.IMG NOTRE.IMG --internal DOSSIER` compare l'usage du processeur
  et de la mémoire sur les mêmes actions (démarrage, accueil, lecture écran allumé ou éteint,
  pause, menus), à durée égale : temps où chaque cœur travaille, fréquence, réveils, accès au
  stockage, RAM.
- `tools/hwdiff.py` compare l'état laissé dans le matériel (horloges, resets, broches), et la
  commande `warnings` de l'émulateur signale un périphérique utilisé sans sa broche ou son
  horloge.
