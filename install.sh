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
cd "$(dirname "$0")"

if [ "${1:-}" = "--uninstall" ]; then
    rm -f "$BIN" "$DESKTOP" "$EXTENSION" "$SCRIPT"
    update-desktop-database -q "$DATA/applications" 2>/dev/null || true
    echo "Hulotte est désinstallé. Relancez Nautilus : nautilus -q"
    exit 0
fi

cargo build --release --locked -p hulotte
install -Dm755 target/release/hulotte "$BIN"
# Chemin absolu : la session GNOME n'a pas toujours ~/.local/bin dans son PATH.
sed "s|^Exec=hulotte|Exec=$BIN|" "data/$APP_ID.desktop" > "$DESKTOP.tmp"
install -Dm644 "$DESKTOP.tmp" "$DESKTOP" && rm -f "$DESKTOP.tmp"
update-desktop-database -q "$DATA/applications" 2>/dev/null || true
install -Dm644 data/nautilus/hulotte.py "$EXTENSION"

if rpm -q nautilus-python >/dev/null 2>&1 || [ -d /usr/share/nautilus-python ]; then
    rm -f "$SCRIPT"
    echo "Menu clic droit : « Envoyer avec Hulotte… »"
else
    install -Dm755 data/nautilus/envoyer-avec-hulotte.sh "$SCRIPT"
    sed -i "s|^exec hulotte|exec $BIN|" "$SCRIPT"
    echo "nautilus-python n'est pas installé : en attendant, l'entrée est dans"
    echo "clic droit > Scripts > Envoyer avec Hulotte."
    echo "Pour le vrai menu : sudo dnf install nautilus-python, puis relancez ./install.sh"
fi
echo "Relancez Nautilus pour voir le menu : nautilus -q"
