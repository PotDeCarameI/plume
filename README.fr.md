<div align="center">

<img src="assets/plume.svg" width="88" alt="Plume">

# Plume

Partage d'écran ultra léger pour Windows. Un seul `.exe` pour partager, un simple navigateur pour regarder.

[Télécharger](https://github.com/PotDeCarameI/plume/releases/latest) · [English](README.md)

<img src="assets/screenshot.fr.png" width="820" alt="Plume avant et pendant un partage">

</div>

## Utilisation

1. Lancer `Plume.exe`, choisir un écran ou une fenêtre, cliquer sur **Partager**.
2. Au premier lancement, accepter la demande du pare-feu Windows.
3. Envoyer le lien, ou faire scanner le QR code.

Pendant le partage : pause (`Ctrl` + `Maj` + `F9` depuis n'importe quelle application), coupure du son, et changement de source ou de son sans changer le lien. L'interface suit la langue de Windows ; elle se change dans les réglages.

Fermer la fenêtre garde Plume ouvert près de l'horloge : un clic sur son icône le rouvre, un clic droit permet de le quitter. L'option **Garder Plume ouvert** des réglages désactive ce comportement.

Réseau local : ça marche directement. À distance, au choix :

- activer **Accessible par Internet** : Plume ouvre le port 8787 (TCP et UDP) sur la box par UPnP et le referme à l'arrêt ;
- rediriger ce port à la main vers le PC ;
- utiliser Tailscale des deux côtés (remplacer l'adresse du lien par l'IP Tailscale), seule solution si l'opérateur partage l'IP (CGNAT).

## Son

Plume partage le son d'**une seule application**, jamais celui de tout le PC : une conversation Discord ne part pas dans le stream.

- Fenêtre partagée : le son de son application est pris par défaut.
- Écran entier : pas de son par défaut, choisir l'application dans la liste **Son**.
- **Renforcer le son** (réglages, actif par défaut) remonte jusqu'à +18 dB les applications trop discrètes, sans saturer ni toucher à celles qui sont déjà fortes.
- Navigateurs : Windows ne sépare pas les onglets, le son de tous les onglets est partagé.

Côté spectateur : volume jusqu'à 300 %, coupure (`M`), plein écran (`F`) et petite fenêtre (`P`). Le navigateur peut demander un clic sur « Activer le son ».

## Mises à jour

Au lancement, Plume cherche la dernière release GitHub, vérifie son empreinte SHA-256 et remplace l'exe. La nouvelle version sert au lancement suivant. Pour désactiver : variable d'environnement `PLUME_NO_UPDATE=1`.

## Pourquoi c'est léger

| Étape | Technique |
|---|---|
| Capture | Windows Graphics Capture : une image seulement quand l'écran change |
| Mise à l'échelle, NV12 | Processeur vidéo du GPU, sans copie en mémoire centrale |
| Encodage | H.264 matériel par Media Foundation (NVENC, AMF, Quick Sync), une seule fois pour tous les spectateurs |
| Son | WASAPI par processus et Opus 96 kbit/s, presque rien pendant les silences |
| Envoi | WebRTC (`str0m`), un thread et un socket, chiffrement Windows |
| Sans spectateur | GPU libéré, threads endormis |

Débit et images/s suivent la connexion Internet du spectateur le plus lent. Si l'envoi prend du retard, Plume saute des images au lieu d'accumuler de la latence.

## Limites

- Le son demande Windows 10 version 2004 ou plus récent.
- Il faut un encodeur H.264 matériel (pas de repli logiciel).
- L'envoi est multiplié par le nombre de spectateurs (10 maximum).
- La vidéo est chiffrée, mais la page et la clé passent en HTTP : quelqu'un qui intercepte le réseau pourrait voir le lien. Le lien change à chaque partage.

## Développement

    cargo build --release
    cargo test
    node tests/e2e/run.mjs target/release/plume.exe                     # latence, couleurs, fluidité
    node tests/e2e/run.mjs target/release/plume.exe --lien 6000,1500    # spectateur distant, chute de débit
    node tests/e2e/run.mjs target/release/plume.exe --son               # stéréo, isolation des autres applis

Rust GNU + MinGW-w64 (WinLibs, avec CMake et Ninja ; `CMAKE_GENERATOR=Ninja`) suffisent (dont `windres` pour l'icône), sans Visual Studio. Sans fenêtre : `plume --console --source 0 --qualite 2` (`PLUME_LOG=1` pour le diagnostic).

## Crédits

Police [Geist](https://github.com/vercel/geist-font) (OFL 1.1) et icônes [Lucide](https://lucide.dev) (ISC), licences dans `assets/`.
