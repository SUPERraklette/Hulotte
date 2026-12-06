"""Nautilus: « Envoyer avec Hulotte… » dans le menu clic droit des fichiers.

Extension nautilus-python (paquet Fedora `nautilus-python`). Elle ouvre
Hulotte avec les fichiers choisis : ils attendent dans un bandeau qu'on
choisisse l'appareil, et AirDrop s'active tout seul. Si Hulotte est déjà
ouvert, c'est la même fenêtre qui les reçoit (GApplication).
"""

import subprocess

import gi

try:
    gi.require_version("Nautilus", "4.1")
except ValueError:
    gi.require_version("Nautilus", "4.0")

from gi.repository import Gio, GObject, Nautilus  # noqa: E402

APP_ID = "io.github.clacharm.Hulotte"


def _launch(locations):
    """Passe les fichiers à Hulotte, par son lanceur s'il est installé."""
    app = Gio.DesktopAppInfo.new(APP_ID + ".desktop")
    if app is not None:
        app.launch(locations, None)
        return
    paths = [location.get_path() for location in locations]
    subprocess.Popen(["hulotte", *paths], start_new_session=True)


class HulotteMenuProvider(GObject.GObject, Nautilus.MenuProvider):
    def get_file_items(self, files):
        locations = [f.get_location() for f in files]
        # Seulement des fichiers locaux : pas la corbeille, ni un partage
        # réseau sans chemin, ni « Récents ».
        if not locations or any(loc.get_path() is None for loc in locations):
            return []
        item = Nautilus.MenuItem(
            name="Hulotte::send",
            label="Envoyer avec Hulotte…",
            tip="Envoyer vers un iPhone ou un Mac à proximité, par AirDrop",
            icon="send-to-symbolic",
        )
        item.connect("activate", lambda _item: _launch(locations))
        return [item]

    def get_background_items(self, *_args):
        return []
