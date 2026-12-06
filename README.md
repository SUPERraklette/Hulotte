# Hulotte

Interface GNOME (GTK4 / libadwaita) pour échanger des fichiers avec un iPhone, un Mac ou tout appareil LocalSend :

- **LocalSend**, sur le réseau local (Wi-Fi ou Ethernet), avec la [bibliothèque officielle de LocalSend](https://github.com/localsend/localsend/tree/main/packages/core) : rien d'autre à installer ;
- **AirDrop**, avec [owly](https://github.com/t4t5/owly) et une carte Wi-Fi compatible (par exemple une Intel AX210). Hulotte détecte owly ; sans lui, l'option AirDrop est grisée dans les Préférences.

## Installation

### 1. Les outils de compilation

Il faut [rustup](https://rustup.rs) (il installe tout seul la version de Rust du projet) et les en-têtes de GTK 4 / libadwaita :

| Distribution | Commande |
|---|---|
| Fedora 41 et + | `sudo dnf install gcc git gtk4-devel libadwaita-devel` |
| Debian 13 et +, Ubuntu 24.04 et + | `sudo apt install build-essential git libgtk-4-dev libadwaita-1-dev` |
| Arch, Manjaro, CachyOS | `sudo pacman -S --needed base-devel git gtk4 libadwaita` |

Debian 12 (bookworm) ne convient pas : GTK et libadwaita y sont trop anciens (il faut GTK ≥ 4.14, libadwaita ≥ 1.5).

### 2. Hulotte

```sh
git clone https://github.com/clacharm/Hulotte.git
cd Hulotte
./install.sh        # compile, puis installe tout dans ~/.local (rien en root)
```

Hulotte apparaît dans les Activités / le menu des applications. `./install.sh --uninstall` retire tout ; pour mettre à jour : `git pull && ./install.sh`.

### 3. Le clic droit « Envoyer avec Hulotte… » (facultatif)

- **Nautilus (GNOME)** : installer nautilus-python **avant** `./install.sh`, puis relancer Nautilus avec `nautilus -q`.
  - Fedora : `sudo dnf install nautilus-python`
  - Debian / Ubuntu : `sudo apt install python3-nautilus`
  - Arch : `sudo pacman -S python-nautilus`

  Sans lui, l'action est quand même dans clic droit > **Scripts**.
- **Dolphin (KDE Plasma 5 et 6)** : rien à installer, `./install.sh` ajoute l'action dans clic droit > **Actions**.

### 4. AirDrop (facultatif)

1. Une carte Wi-Fi prise en charge par owly ([liste testée](https://github.com/t4t5/owly#supported-hardware)). Le **Diagnostic** de Hulotte dit si la vôtre l'est.
2. [Installer owly](https://github.com/t4t5/owly#install) : paquets pour Fedora 44+, Debian 12+, Ubuntu 22.04+, Arch (AUR) et NixOS. Puis `sudo systemctl enable --now owlyd`.
3. Dans Hulotte, **Préférences** > AirDrop > « Détecter à nouveau » : owly est trouvé (chemin et version affichés) et l'option **Activer AirDrop** devient disponible.
4. Sur l'iPhone ou le Mac : AirDrop réglé sur **Tout le monde pendant 10 minutes**.

Si un pare-feu filtre l'interface `awdl0`, autorisez le port TCP 8771 (sous firewalld : `sudo firewall-cmd --zone=trusted --add-interface=awdl0 --permanent && sudo firewall-cmd --reload`).

## Utilisation

- Activer **Visible des appareils à proximité** : les appareils LocalSend et AirDrop apparaissent dans la liste ; cliquer sur l'un d'eux pour lui envoyer des fichiers.
- Les fichiers reçus arrivent dans `~/Téléchargements` (modifiable dans les Préférences), après accord.
- Depuis le gestionnaire de fichiers : clic droit > **Envoyer avec Hulotte…**.
- En cas de souci : menu ☰ > **Diagnostic**.

## État

- `crates/hulotte-core` : le modèle commandes / événements entre l'interface et les moteurs, l'aiguillage qui les fait tourner ensemble (`multi.rs`), le moteur **LocalSend** (`localsend.rs`), le moteur **AirDrop** sur les bibliothèques d'owly (`owly/`), le **Diagnostic** (`diagnostic.rs`), et un AirDrop simulé pour le développement (`fake.rs`, activé par `HULOTTE_SIMULATION=1`).
- `crates/hulotte` : l'application GNOME.
- `data/` : icône, fichier .desktop, menus Nautilus et Dolphin.
- Le moteur AirDrop suit `owly send` / `owly receive` (radio par le D-Bus `io.github.t4t5.Owly.Radio1`, protocole par `owly-airdrop`, réveil des iPhone par une annonce Bluetooth). Il reste à l'essayer avec de vrais iPhone.

## LocalSend

Hulotte utilise le code Rust officiel de LocalSend (dépendance git figée dans `crates/hulotte-core/Cargo.toml`) : pour suivre une nouvelle version de LocalSend, changer `rev`, puis `cargo update -p localsend` et `cargo test`.

- Réglages dans **Préférences** : nom de l'appareil, dossier de réception, port (53317 par défaut).
- L'appli LocalSend officielle et Hulotte ne peuvent pas écouter sur le même port en même temps : quittez l'une, ou changez le port.
- Les messages texte reçus s'affichent, avec un bouton Copier.
- Pas encore pris en charge : l'envoi de dossiers, le code PIN.

Test sans interface, contre un autre appareil LocalSend :

```sh
cargo run -p hulotte-core --example localsend_peer -- "Mon test" 53318 /tmp/hulotte-test [FICHIER…]
```

## Diagnostic

Menu ☰ > **Diagnostic** vérifie le réseau local, le pare-feu (firewalld, ufw), le port et le multicast de LocalSend, le dossier de réception, la carte Wi-Fi (d'après la liste testée par owly), owly et le Bluetooth. Un bouton **Corriger** ouvre le port dans firewalld (mot de passe demandé par le système), et le rapport se copie pour un signalement de bug.

Sans interface : `cargo run -p hulotte-core --example diagnostic`.

## Mode debug

Quand quelque chose ne marche pas, quittez Hulotte (menu ☰ > Quitter, ou `pkill -x hulotte`), puis lancez-le depuis un terminal :

```sh
hulotte --debug
```

Tout s'affiche dans le terminal et est aussi écrit dans `~/.cache/hulotte/debug.log` : réglages, owly détecté ou non, chaque commande et chaque événement, et pour AirDrop chaque étape (radio demandée à owlyd, lien `awdl0`, annonces mDNS et Bluetooth, pairs AWDL interrogés, réponses `/Discover`, envois et réceptions), avec les traces internes d'owly et de LocalSend. Joignez ce fichier à un signalement de bug.

Plus de détails : `HULOTTE_DEBUG=trace hulotte` (ou tout filtre `tracing`, par exemple `HULOTTE_DEBUG=info,owly_airdrop=trace`).

## Développement

```sh
cargo run -p hulotte                          # l'appli
cargo run -p hulotte -- fichier1 fichier2     # avec des fichiers prêts à envoyer
HULOTTE_SIMULATION=1 cargo run -p hulotte     # AirDrop simulé (un iPhone et un MacBook fictifs)
cargo test
```

## Licence

MIT, voir [LICENSE](LICENSE).
