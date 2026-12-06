#!/bin/sh
# Installe Hulotte pour l'utilisateur courant (rien en root) :
#   ~/.local/bin/hulotte, le lanceur GNOME, et l'entrée Nautilus.
# ./install.sh --uninstall pour tout retirer.
set -eu

APP_ID=io.github.clacharm.Hulotte
DATA="${XDG_DATA_HOME:-$HOME/.local/share}"
BIN="$HOME/.local/bin/hulotte"
DESKTOP="$DATA/applications/$APP_ID.desktop"
EXTENSION="$DATA/nautilus-python/extensions/hulotte.py"
SCRIPT="$DATA/nautilus/scripts/Envoyer avec Hulotte"
ICON="$DATA/icons/hicolor/scalable/apps/$APP_ID.svg"
# Dolphin (KDE) : Plasma 6, et Plasma 5.
DOLPHIN6="$DATA/kio/servicemenus/hulotte.desktop"
DOLPHIN5="$DATA/kservices5/ServiceMenus/hulotte.desktop"
cd "$(dirname "$0")"

if [ "${1:-}" = "--uninstall" ]; then
    rm -f "$BIN" "$DESKTOP" "$EXTENSION" "$SCRIPT" "$ICON" "$DOLPHIN6" "$DOLPHIN5"
    update-desktop-database -q "$DATA/applications" 2>/dev/null || true
    echo "Hulotte est désinstallé. Relancez Nautilus (nautilus -q) ou Dolphin."
    exit 0
fi

cargo build --release --locked -p hulotte
install -Dm755 target/release/hulotte "$BIN"
# Chemin absolu : la session GNOME n'a pas toujours ~/.local/bin dans son PATH.
sed "s|^Exec=hulotte|Exec=$BIN|" "data/$APP_ID.desktop" > "$DESKTOP.tmp"
install -Dm644 "$DESKTOP.tmp" "$DESKTOP" && rm -f "$DESKTOP.tmp"
update-desktop-database -q "$DATA/applications" 2>/dev/null || true
install -Dm644 data/nautilus/hulotte.py "$EXTENSION"
install -Dm644 "data/icons/$APP_ID.svg" "$ICON"
gtk-update-icon-cache -q -t "$DATA/icons/hicolor" 2>/dev/null || true

# Dolphin : le menu de service doit être exécutable (Plasma 6).
for menu in "$DOLPHIN6" "$DOLPHIN5"; do
    mkdir -p "$(dirname "$menu")"
    sed "s|^Exec=hulotte|Exec=$BIN|" data/dolphin/hulotte.desktop > "$menu"
    chmod 755 "$menu"
done
if command -v dolphin >/dev/null 2>&1; then
    echo "Dolphin : clic droit > « Envoyer avec Hulotte… » (relancez Dolphin)"
fi

# nautilus-python : nautilus-python (Fedora), python3-nautilus (Debian,
# Ubuntu), python-nautilus (Arch). On cherche le module, pas le paquet.
has_nautilus_python() {
    for dir in /usr/lib64 /usr/lib /usr/lib/x86_64-linux-gnu /usr/lib/aarch64-linux-gnu; do
        [ -e "$dir/nautilus/extensions-4/libnautilus-python.so" ] && return 0
    done
    return 1
}

if has_nautilus_python; then
    rm -f "$SCRIPT"
    echo "Nautilus : clic droit > « Envoyer avec Hulotte… »"
else
    install -Dm755 data/nautilus/envoyer-avec-hulotte.sh "$SCRIPT"
    sed -i "s|^exec hulotte|exec $BIN|" "$SCRIPT"
    echo "nautilus-python n'est pas installé : en attendant, l'entrée est dans"
    echo "clic droit > Scripts > Envoyer avec Hulotte."
    echo "Pour le vrai menu, installez nautilus-python, puis relancez ./install.sh :"
    echo "  Fedora : sudo dnf install nautilus-python"
    echo "  Debian, Ubuntu : sudo apt install python3-nautilus"
    echo "  Arch : sudo pacman -S python-nautilus"
fi
if command -v nautilus >/dev/null 2>&1; then
    echo "Relancez Nautilus pour voir le menu : nautilus -q"
fi
