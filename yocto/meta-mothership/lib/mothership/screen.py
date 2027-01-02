"""What the phone's own screen is made of, checked before it is on a phone: the programs that have it start with the phone,
no compositor or toolkit is left beside them. Each function returns the problems it found. Trees: tree.py"""
import os
import re

# the one that has the displays, and the home screen
SERVICES = ("mship-screen.service", "mship-home.service")
# a compositor, what came with it and its libraries: nothing of the images starts them, and one beside mship-screen would take
# the displays from it. GTK: only the screen before mship-home needed it
NOT_HERE = re.compile(r"(?:(?:mship-)?sway(?:-mship|bg|idle|msg|nag|bar|lock)?|wvkbd(?:-\w+)?|foot(?:client)?|grim|seatd(?:-launch)?)"
                      r"(?:\.service|\.socket)?|lib(?:wlroots|seat|gtk-4|adwaita-1)\b.*")


def session(tree):
    """mship-screen and mship-home are enabled (that their programs are there: tree.units), and nothing of NOT_HERE is"""
    files = [p for p, _ in tree.files()]
    enabled = {os.path.basename(p) for p in files if os.path.dirname(p).endswith(".wants")}
    out = ["%s: not enabled, the phone's screen would stay empty" % u for u in SERVICES if u not in enabled]
    where = re.compile(r"/s?bin$|/lib(/|$)|/systemd/system(/|$)")
    return out + sorted("%s: nothing of the images uses it" % p for p in files
                        if where.search(os.path.dirname(p)) and NOT_HERE.fullmatch(os.path.basename(p)))
