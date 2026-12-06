#!/bin/sh
# Script Nautilus de secours (menu clic droit > Scripts), pour quand
# nautilus-python n'est pas installé. Nautilus donne les chemins complets,
# un par ligne, dans NAUTILUS_SCRIPT_SELECTED_FILE_PATHS.
set -f
IFS='
'
# shellcheck disable=SC2086 # le découpage par ligne est voulu
exec hulotte $NAUTILUS_SCRIPT_SELECTED_FILE_PATHS
