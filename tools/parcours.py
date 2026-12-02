#!/usr/bin/env python3
"""Parcours de l'interface dans l'émulateur, pour comparer deux firmwares capture par capture.

Chaque parcours est une suite de touches et de captures. On le joue sur deux images (avant
et après un changement) et on compare les captures au pixel près : c'est ainsi que chaque
écran porté sur le moteur de rendu est vérifié.

    tools/parcours.py AVANT.IMG APRES.IMG                 # tous les parcours
    tools/parcours.py AVANT.IMG APRES.IMG menus volume    # ceux-là
    tools/parcours.py --liste

Touches : 0 marche, 1 moins (descendre), 2 plus (monter), 3 lecture, 4 menu, 5 retour.
"""
import argparse
import os
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EMULATOR = os.path.join(ROOT, 'target/release/minirust-emu')
MUSIC = os.path.expanduser('~/Musique')

DOWN, UP, PLAY, MENU, BACK = 1, 2, 3, 4, 5


def keys(key, count=1, pause=0.5):
    return [('key', key, 0.15, pause)] * count


def shot(name):
    return [('shot', name)]


def wait(seconds):
    return [('wait', seconds)]


# Depuis l'accueil (onglet Musique) : onglets à gauche (UP) ou à droite (DOWN).
START = wait(6)
FILES = START + keys(UP, 2, 0.6) + keys(PLAY, 1, 1.5)
SYSTEM = START + keys(DOWN, 2, 0.6) + keys(PLAY, 1, 1.5)
MUSIC_SETTINGS = START + keys(DOWN, 1, 0.6) + keys(PLAY, 1, 1.5)
PLAYING = START + keys(PLAY, 1, 2) + keys(DOWN, 1, 1) + keys(PLAY, 1, 3) + keys(PLAY, 1, 8)

PARCOURS = {
    'lecture': (['--sd'], PLAYING + shot('lecture') + keys(UP, 1, 1) + shot('volume') + wait(1.5) + keys(PLAY, 1, 1) + shot('pause')),
    'volume': (['--sd'], PLAYING + keys(UP, 1, 0.8) + shot('ouvert') + keys(UP, 2, 0.3) + shot('plus') + keys(DOWN, 5, 0.3) + shot('moins')
               + [('key', UP, 1.6, 0.3)] + shot('repete') + wait(3) + shot('ferme')),
    'supports': (['--sd'], FILES + shot('entree') + keys(DOWN, 1, 0.6) + shot('carte') + keys(UP, 1, 0.6) + shot('interne')
                 + keys(PLAY, 1, 2) + shot('explorateur') + keys(BACK, 1, 1.5) + shot('retour') + keys(BACK, 1, 1.5) + shot('accueil')),
    'menus_systeme': ([], SYSTEM + shot('entree') + keys(DOWN, 1) + shot('ecran') + keys(DOWN, 1) + shot('alim') + keys(DOWN, 3) + shot('langue')
                      + keys(DOWN, 1) + shot('infos') + keys(DOWN, 1) + shot('formats') + keys(DOWN, 1) + shot('reset')
                      + keys(DOWN, 1) + shot('page1') + keys(UP, 4) + shot('theme') + keys(PLAY, 1, 1.5) + shot('choix')
                      + keys(DOWN, 1) + shot('choix_bas') + keys(BACK, 1, 1.5) + shot('choix_annule')
                      + keys(UP, 1) + keys(PLAY, 1, 1.5) + shot('langues') + keys(DOWN, 7) + shot('langues_page2') + keys(BACK, 1, 1.5)
                      + keys(UP, 3) + keys(PLAY, 1, 1.5) + shot('sousmenu') + keys(DOWN, 1) + shot('sousmenu_bas')
                      + keys(PLAY, 1, 1.5) + shot('sous_choix') + keys(BACK, 1, 1.5) + shot('sous_retour') + keys(BACK, 1, 1.5) + shot('sortie')
                      + keys(BACK, 1, 1.5) + shot('accueil')),
    'menus_musique': (['--sd'], MUSIC_SETTINGS + shot('entree') + keys(DOWN, 1) + shot('limite') + keys(DOWN, 1) + shot('lecture')
                      + keys(DOWN, 1) + shot('egaliseur') + keys(PLAY, 1, 1.5) + shot('eq_choix') + keys(DOWN, 2) + shot('eq_bas')
                      + keys(PLAY, 1, 1.5) + shot('eq_valide') + keys(DOWN, 1) + shot('apres_eq') + keys(DOWN, 1) + shot('suivant')
                      + keys(PLAY, 1, 1.5) + shot('suivant_ouvert') + keys(BACK, 1, 1.5) + keys(DOWN, 3) + shot('fin')
                      + keys(BACK, 1, 1.5) + shot('accueil')),
    'menus_extra': ([], MUSIC_SETTINGS + keys(DOWN, 1) + keys(PLAY, 1, 1.5) + shot('limite_ouverte') + keys(UP, 2, 0.4) + keys(BACK, 1, 1.5) + shot('apres_limite')
                    + keys(DOWN, 5) + shot('touches') + keys(PLAY, 1, 1.5) + shot('touches_choix') + keys(DOWN, 1) + shot('touches_bas') + keys(BACK, 1, 1.5)
                    + keys(DOWN, 1) + shot('vol_touches') + keys(DOWN, 2) + shot('balance') + keys(PLAY, 1, 1.5) + shot('balance_edit')
                    + keys(DOWN, 3) + shot('balance_droite') + keys(UP, 5) + shot('balance_gauche') + keys(PLAY, 1, 1.5) + shot('balance_fin')
                    + keys(BACK, 1, 1.5) + keys(DOWN, 2, 0.6) + keys(PLAY, 1, 1.5) + keys(UP, 1) + shot('reset') + keys(PLAY, 1, 1.5) + shot('reset_question')
                    + keys(DOWN, 1) + shot('reset_oui') + keys(BACK, 1, 1.5) + shot('reset_annule')),
    'bluetooth': ([], SYSTEM + keys(PLAY, 1, 1.5) + shot('sousmenu') + keys(PLAY, 1, 1.5) + shot('choix') + keys(UP, 1, 0.6) + keys(PLAY, 1, 0.3)
                  + shot('recherche') + wait(3) + shot('trouves') + wait(1.1) + shot('defile') + keys(DOWN, 1, 0.6) + shot('deuxieme')
                  + keys(PLAY, 1, 0.3) + shot('connexion') + wait(4) + shot('appaire') + keys(PLAY, 1, 1) + shot('question')
                  + keys(BACK, 1, 1) + shot('annule') + keys(BACK, 1, 1.5) + shot('retour') + keys(BACK, 1, 1.5) + shot('menu')),
    'mediatheque': (['--sd'], START + keys(PLAY, 1, 2) + shot('entree') + keys(DOWN, 1) + shot('toutes') + keys(DOWN, 1) + shot('artistes')
                    + keys(DOWN, 5) + shot('mise_a_jour') + keys(DOWN, 1) + shot('retour_haut') + keys(DOWN, 2) + keys(PLAY, 1, 1.5)
                    + shot('artistes_liste') + keys(DOWN, 3) + shot('artistes_bas') + wait(1.2) + shot('defile') + keys(DOWN, 4) + shot('page2')
                    + keys(PLAY, 1, 1.5) + shot('albums') + keys(DOWN, 1) + keys(PLAY, 1, 1.5) + shot('pistes') + keys(PLAY, 1, 4) + shot('lecture')
                    + keys(BACK, 1, 2) + shot('retour_pistes') + keys(BACK, 1, 1.5) + shot('retour_albums') + keys(BACK, 1, 1.5) + shot('retour_artistes')
                    + keys(BACK, 1, 1.5) + shot('retour_rubriques') + keys(DOWN, 4) + keys(PLAY, 1, 1.5) + shot('listes') + keys(PLAY, 1, 2)
                    + shot('liste_ouverte') + keys(DOWN, 1) + shot('liste_bas') + keys(BACK, 1, 1.5) + shot('listes_retour') + keys(BACK, 1, 1.5)
                    + keys(UP, 1) + keys(PLAY, 1, 2) + shot('dossiers') + keys(BACK, 1, 1.5) + shot('dossiers_retour') + keys(BACK, 1, 1.5) + shot('accueil')),
    'mediatheque_vide': ([], START + keys(PLAY, 1, 2) + shot('entree') + keys(DOWN, 1) + keys(PLAY, 1, 0.8) + shot('message') + wait(2.5)
                         + shot('apres') + keys(DOWN, 1) + shot('artistes') + keys(BACK, 1, 1.5) + shot('accueil')),
    'accueil': (['--sd'], START + shot('musique') + keys(DOWN, 1, 0.6) + shot('reglages_musique') + keys(DOWN, 1, 0.6) + shot('systeme')
                + keys(DOWN, 1, 0.6) + shot('fichiers') + keys(DOWN, 1, 0.6) + shot('mediatheque') + keys(UP, 3, 0.6) + shot('retour')
                + keys(PLAY, 1, 1.5) + keys(BACK, 1, 1.5) + shot('apres_menu')),
    'egaliseur': ([], MUSIC_SETTINGS + keys(DOWN, 3) + keys(PLAY, 1, 1.5) + keys(UP, 1) + keys(PLAY, 1, 1.5) + shot('ouvert')
                  + keys(UP, 3, 0.3) + shot('plus') + keys(MENU, 1, 0.5) + shot('bande2') + keys(DOWN, 2, 0.3) + shot('moins')
                  + [('key', UP, 1.5, 0.3)] + shot('repete') + keys(MENU, 4, 0.4) + shot('tour') + keys(BACK, 1, 1.5) + shot('abandon')
                  + keys(PLAY, 1, 1.5) + keys(DOWN, 1, 0.3) + keys(PLAY, 1, 1.5) + shot('enregistre') + keys(BACK, 1, 1.5) + shot('menu')),
    'heure': ([], SYSTEM + keys(DOWN, 3) + keys(PLAY, 1, 1.5) + keys(DOWN, 1) + keys(PLAY, 1, 1.5) + shot('ouvert') + keys(MENU, 1, 0.8)
              + shot('annee') + keys(UP, 2, 0.3) + shot('annee_plus') + keys(MENU, 1, 0.8) + shot('mois') + keys(DOWN, 1, 0.3) + shot('mois_moins')
              + [('key', MENU, 1.2, 0.5)] + shot('retour_annee') + keys(MENU, 4, 0.8) + shot('minute') + [('key', UP, 1.5, 0.3)] + shot('minute_repete')
              + keys(PLAY, 1, 1.5) + shot('valide') + keys(BACK, 1, 1.5) + shot('menu')),
    'lecture_complete': (['--sd'], PLAYING + wait(1.1) + shot('defile') + keys(PLAY, 1, 1) + shot('pause') + wait(1.5) + shot('pause_tenue')
                         + keys(PLAY, 1, 1) + shot('reprise') + [('key', DOWN, 2.0, 1.0)] + shot('avance') + wait(1) + shot('apres_avance')
                         + [('key', DOWN, 0.1, 0.1), ('key', DOWN, 0.1, 2.5)] + shot('suivant') + keys(MENU, 1, 1.5) + shot('menu')
                         + keys(BACK, 1, 2) + shot('retour_menu') + keys(MENU, 1, 1.5) + keys(PLAY, 1, 1.5) + keys(UP, 1, 0.5) + keys(PLAY, 1, 1)
                         + keys(BACK, 1, 0.8) + keys(BACK, 1, 3) + shot('pochette') + wait(4) + shot('pochette_tard') + keys(BACK, 1, 2) + shot('liste')),
}


def run(image, name, flags, steps, out):
    script = []
    for step in steps:
        if step[0] == 'wait':
            script.append(f'wait {step[1]}')
        elif step[0] == 'key':
            script.append(f'hold {step[1]} {step[2]}')
            script.append(f'wait {step[3]}')
        else:
            script.append(f'shot {os.path.join(out, name + "_" + step[1] + ".ppm")}')
    args = [EMULATOR, image, '0', '--repl']
    if '--sd' in flags:
        args += ['--sd', MUSIC]
    subprocess.run(args, input='\n'.join(script) + '\n', text=True, capture_output=True, timeout=1800)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument('avant', nargs='?')
    parser.add_argument('apres', nargs='?')
    parser.add_argument('noms', nargs='*')
    parser.add_argument('--liste', action='store_true')
    parser.add_argument('--garde', help='dossier où garder les captures')
    args = parser.parse_args()
    if args.liste or not args.apres:
        for name, (flags, steps) in PARCOURS.items():
            print(f'{name:16} {sum(1 for s in steps if s[0] == "shot")} captures {" ".join(flags)}')
        return
    names = args.noms or list(PARCOURS)
    out = args.garde or tempfile.mkdtemp(prefix='parcours-')
    os.makedirs(os.path.join(out, 'avant'), exist_ok=True)
    os.makedirs(os.path.join(out, 'apres'), exist_ok=True)
    jobs = [(image, side, name) for name in names for image, side in ((args.avant, 'avant'), (args.apres, 'apres'))]
    with ThreadPoolExecutor(max_workers=8) as pool:
        list(pool.map(lambda job: run(job[0], job[2], *PARCOURS[job[2]][:1], PARCOURS[job[2]][1], os.path.join(out, job[1])), jobs))
    different = 0
    for name in names:
        shots = [s[1] for s in PARCOURS[name][1] if s[0] == 'shot']
        bad = []
        for shot_name in shots:
            files = [os.path.join(out, side, f'{name}_{shot_name}.ppm') for side in ('avant', 'apres')]
            if not all(os.path.exists(f) for f in files) or open(files[0], 'rb').read() != open(files[1], 'rb').read():
                bad.append(shot_name)
        different += len(bad)
        print(f'{name:16} {len(shots) - len(bad)}/{len(shots)} identiques' + (f'  différentes : {" ".join(bad)}' if bad else ''))
    print(f'captures dans {out}')
    sys.exit(1 if different else 0)


if __name__ == '__main__':
    main()
