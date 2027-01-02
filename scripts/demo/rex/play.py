"""Plays a demo tape in a Rex session, recording the Rex window while shown.

    python3 play.py TAPE SESSION WINDOW-ID OUT.mp4

VHS can't record Rex, a GUI app, so this plays the tape's steps itself:
Type through `rex send`, a character at a time at the tape's TypingSpeed,
keys through `rex send-key`, and Sleep as itself. A `Rex ARGS` line, which
VHS and tape.py skip, runs `rex ARGS` for what Rex's own keys would do,
since `rex send-key` reaches the terminal and not the app: `{session}`,
`{session_id}`, `{window_id}` and `{shell}` in it are filled in. Each step
starts when tape.py says it does, so the marks land where tape.py puts
them. winrec records the window from Show until the tape ends.
"""

import json
import os
import shlex
import subprocess
import sys

here = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(here))
import playback


def rex(*args):
    subprocess.run(["rex", *args], check=True, stdout=subprocess.DEVNULL)


class Rex(playback.Backend):
    custom_word = "Rex"

    def __init__(self, session, fill):
        self.session = session
        self.fill = fill

    def begin_type(self, text):
        return lambda ch: rex("send", "-s", self.session, ch)

    def begin_keys(self, word):
        key = playback.key_name(word, self.keys)
        return lambda: rex("send-key", "-s", self.session, key)

    def custom(self, rest):
        rex(*shlex.split(rest.format(**self.fill)))


def main():
    path, session, window, out = sys.argv[1:5]
    view = json.loads(
        subprocess.run(
            ["rex", "api", "call", "-s", session, "session.view"],
            check=True,
            capture_output=True,
            text=True,
        ).stdout
    )
    fill = {
        "session": session,
        "session_id": view["session_id"],
        "window_id": view["active_window_id"],
        "shell": shlex.quote(os.path.join(here, "shell.sh")),
    }
    backend = Rex(session, fill)
    print(f"{playback.play(path, window, out, backend):.3f}")


if __name__ == "__main__":
    main()
