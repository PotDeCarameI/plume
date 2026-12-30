# Plume

Partage d'écran ultra léger pour Windows. Un seul `.exe` pour partager, un simple navigateur pour regarder.

## Utilisation

1. Lancer `Plume.exe`, choisir un écran ou une fenêtre, cliquer sur **Partager**.
2. Au premier lancement, accepter la demande du pare-feu Windows.
3. Envoyer le lien.

Réseau local : ça marche directement. À distance, au choix :

- cocher **Accessible par Internet** : Plume ouvre le port 8787 (TCP et UDP) sur la box par UPnP et le referme à l'arrêt ;
- rediriger ce port à la main vers le PC ;
- utiliser Tailscale des deux côtés (remplacer l'adresse du lien par l'IP Tailscale), seule solution si l'opérateur partage l'IP (CGNAT).

## Pourquoi c'est léger

| Étape | Technique |
|---|---|
| Capture | Windows Graphics Capture : une image seulement quand l'écran change |
| Mise à l'échelle, NV12 | Processeur vidéo du GPU, sans copie en mémoire centrale |
| Encodage | H.264 matériel par Media Foundation (NVENC, AMF, Quick Sync), une seule fois pour tous les spectateurs |
| Envoi | WebRTC (`str0m`), un thread et un socket, chiffrement Windows |
| Sans spectateur | GPU libéré, threads endormis |

Débit et images/s suivent la connexion Internet du spectateur le plus lent. Si l'envoi prend du retard, Plume saute des images au lieu d'accumuler de la latence.

## Limites

- Pas de son.
- Il faut un encodeur H.264 matériel (pas de repli logiciel).
- L'envoi est multiplié par le nombre de spectateurs (10 maximum).
- La vidéo est chiffrée, mais la page et la clé passent en HTTP : quelqu'un qui intercepte le réseau pourrait voir le lien. Le lien change à chaque partage.

## Développement

    cargo build --release
    cargo test
    node tests/e2e/run.mjs target/release/plume.exe                     # latence, couleurs, fluidité
    node tests/e2e/run.mjs target/release/plume.exe --lien 6000,1500    # spectateur distant, chute de débit

Rust GNU + MinGW-w64 suffisent (dont `windres` pour l'icône), sans Visual Studio. Sans fenêtre : `plume --console --source 0 --qualite 2` (`PLUME_LOG=1` pour le diagnostic).
