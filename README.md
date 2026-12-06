# Hulotte

Interface GNOME (GTK4 / libadwaita) pour AirDrop sous Linux, au-dessus d'[owly](https://github.com/t4t5/owly).

## État

- `crates/hulotte-core` : le modèle commandes / événements entre l'interface et un backend AirDrop, et **un owly simulé** (`fake.rs`) : radio, un iPhone et un MacBook simulés, une offre de deux fichiers entrants (qui arrivent vraiment dans `~/Téléchargements`), envois acceptés par l'iPhone et refusés par le MacBook.
- `crates/hulotte` : l'application GNOME.
- À venir : le backend owly réel (D-Bus `io.github.t4t5.Owly.Radio1` pour la radio, crate `owly-airdrop` pour le protocole), l'intégration Nautilus.

## Lancer

```sh
sudo dnf install gtk4-devel libadwaita-devel   # une fois
cargo run -p hulotte                          # l'appli
cargo run -p hulotte -- fichier1 fichier2     # avec des fichiers prêts à envoyer
cargo test                                      # les tests du cœur
```

## Installer le lanceur (menu GNOME + « Ouvrir avec » dans Nautilus)

```sh
cargo build --release
install -Dm755 target/release/hulotte ~/.local/bin/hulotte
install -Dm644 data/io.github.clacharm.Hulotte.desktop ~/.local/share/applications/io.github.clacharm.Hulotte.desktop
```

## Licence

MIT, voir [LICENSE](LICENSE).
