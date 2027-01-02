"""Shared tape playback engine for demo tapes VHS can't record.

A backend supplies how to type text into its app, send a key and run its
own directive; the engine plays Type, keys, Sleep, Hide, Show and custom
lines at the tape's timing, recording the window with winrec while shown.
"""

import os
import subprocess
import sys
import time

import tape

KEYS = {
    "Enter": "enter",
    "Escape": "escape",
    "Space": "space",
    "Backspace": "backspace",
    "Delete": "delete",
    "Tab": "tab",
    "Up": "up",
    "Down": "down",
    "Left": "left",
    "Right": "right",
}


def key_name(word, keys=KEYS):
    if word in keys:
        return keys[word]
    mod, _, key = word.partition("+")
    return f"{mod.lower()}+{keys.get(key, key.lower())}"


def tape_root():
    return os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))


class Backend:
    """What one app's playback needs: its keys, directive and input."""

    keys = KEYS
    custom_word = None

    def begin_type(self, text):
        """A function that types one character of `text` into the app."""
        raise NotImplementedError

    def begin_keys(self, word):
        """A function that presses the tape's key `word` once."""
        raise NotImplementedError

    def custom(self, rest):
        """Runs a custom directive's arguments, `rest` after its word."""
        raise NotImplementedError


def play(path, window, out, backend):
    """Plays tape `path` into `window`, recording `out` while shown:
    the shown part's length in seconds."""
    winrec = os.path.join(tape_root(), "target", "demo", "winrec")
    speed = 0.05
    shown = False
    start = 0.0
    at = 0.0  # seconds into the shown part this step starts at
    recording = []

    def wait():
        # hidden steps run as they come; shown ones at their time
        if shown:
            delay = start + at - time.monotonic()
            if delay > 0:
                time.sleep(delay)

    # the recorders, once Show starts them, are stopped however the tape ends
    try:
        with open(path) as f:
            lines = f.read().splitlines()
        for raw in lines:
            line = raw.strip()
            if not line or line.startswith("#"):
                continue
            word = line.split()[0]
            if word == "Set" and line.split()[1] == "TypingSpeed":
                speed = tape.seconds(line.split()[2])
            elif word in ("Set", "Require", "Output"):
                continue
            elif word == "Hide":
                shown = False
            elif word == "Show":
                recorder = subprocess.Popen(
                    [winrec, window, "record", out, "30"],
                    stdout=subprocess.PIPE,
                    text=True,
                )
                recording.append(recorder)
                if recorder.stdout.readline().strip() != "recording":
                    sys.exit("winrec didn't start")
                shown = True
                start = time.monotonic()
                at = 0.0
            elif word == "Sleep":
                pause = tape.seconds(line.split()[1])
                if shown:
                    at += pause
                    wait()
                else:
                    time.sleep(pause)
            elif word.startswith("Type"):
                each = tape.seconds(word[5:]) if word.startswith("Type@") else speed
                text = line.split(None, 1)[1][1:-1]
                send = backend.begin_type(text)
                for ch in text:
                    wait()
                    send(ch)
                    at += each
                    if not shown:
                        time.sleep(each)
            elif word == backend.custom_word:
                wait()
                backend.custom(line[len(word) :].strip())
            elif m := tape.KEY_RE.match(line):
                each = tape.seconds(m.group(2)[1:]) if m.group(2) else speed
                send = backend.begin_keys(m.group(1))
                for _ in range(int(m.group(3) or 1)):
                    wait()
                    send()
                    at += each
                    if not shown:
                        time.sleep(each)
            else:
                sys.exit(f"{path}: can't play {line}")
        wait()
    finally:
        for recorder in recording:
            recorder.terminate()
            recorder.wait()
    return at
