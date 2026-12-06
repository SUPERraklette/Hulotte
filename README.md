# Hulotte

Interface GNOME (GTK4 / libadwaita) pour AirDrop sous Linux, au-dessus d'[owly](https://github.com/t4t5/owly).

## État

- `crates/hulotte-core` : le modèle commandes / événements entre l'interface et un backend AirDrop, et **un owly simulé** (`fake.rs`) : radio, un iPhone et un MacBook simulés, une offre de deux fichiers entrants (qui arrivent vraiment dans `~/Téléchargements`), envois acceptés par l'iPhone et refusés par le MacBook.
- `crates/hulotte` : l'application GNOME.
- `data/nautilus` : l'entrée « Envoyer avec Hulotte… » du clic droit (extension nautilus-python, et un script de secours).
- À venir : le backend owly réel (D-Bus `io.github.t4t5.Owly.Radio1` pour la radio, crate `owly-airdrop` pour le protocole).

## Distributions

Hulotte demande GTK ≥ 4.14 et libadwaita ≥ 1.5, et Rust ≥ 1.88 pour compiler.

| Distribution | Hulotte | Paquets pour compiler | Menu Nautilus |
|---|---|---|---|
| Fedora 41 et + | ✅ | `gtk4-devel libadwaita-devel` | `nautilus-python` |
| Debian 13 (trixie) et + | ✅ | `libgtk-4-dev libadwaita-1-dev` | `python3-nautilus` |
| Ubuntu 24.04 et + | ✅ | `libgtk-4-dev libadwaita-1-dev` | `python3-nautilus` |
| Arch, Manjaro, CachyOS | ✅ | `gtk4 libadwaita` | `python-nautilus` |
| Debian 12 (bookworm) | ❌ GTK et libadwaita trop anciens | | |

Pour le vrai AirDrop, il faut aussi [owly](https://github.com/t4t5/owly) et une carte Wi-Fi qu'il prend en charge. owly fournit des paquets pour Fedora 44+, Debian 12+, Ubuntu 22.04+, Arch (AUR) et NixOS.

Le menu clic droit est propre à Nautilus (GNOME). Hulotte lui-même marche sous d'autres bureaux.

## Lancer

```sh
# Fedora : sudo dnf install gtk4-devel libadwaita-devel (voir le tableau pour les autres)
cargo run -p hulotte                          # l'appli
cargo run -p hulotte -- fichier1 fichier2     # avec des fichiers prêts à envoyer
cargo test                                      # les tests du cœur
```

## Installer (menu GNOME + clic droit dans Nautilus)

```sh
sudo dnf install nautilus-python   # menu « Envoyer avec Hulotte… » (nom selon la distribution, voir plus haut)
./install.sh                       # tout en ~/.local, rien en root
nautilus -q                        # relance Nautilus pour charger le menu
```

Clic droit sur un ou plusieurs fichiers, **Envoyer avec Hulotte…** : Hulotte s'ouvre (ou reprend la fenêtre déjà ouverte), active AirDrop et attend qu'on choisisse l'appareil.
Sans `nautilus-python`, la même action est dans clic droit > **Scripts** > Envoyer avec Hulotte.

`./install.sh --uninstall` retire tout.

## Licence

MIT, voir [LICENSE](LICENSE).
