#!/usr/bin/env python3
"""Test the sound for calls on a board that runs a build with the `remote` feature.

  sound.py <ip> bench                         how long Opus and the echo canceller take
  sound.py <ip> echo <speaker> <near> <name>  play a voice, write what was heard to
                                              <name>-*.wav; see src/remote/sound.rs
  sound.py <ip> call <speaker> <seconds>      start everything a call needs
  sound.py <ip> report                        how the call is doing

The last three files of `echo` are what the microphones hear and what is left of it for
the others. crates/sound/examples/echo.rs measures them.
"""
import subprocess
import sys
import wave
from array import array
from pathlib import Path

from remote import Board

CHANNELS = ["loudspeaker", "microphone1", "microphone2", "clean"]


def ask(board, what):
    board.s.settimeout(500)
    board.send(f"audio {what}")
    stream = board.s.makefile("rb")
    kind, length = stream.readline().split()
    data = stream.read(int(length))
    if len(data) < int(length):
        sys.exit("the board closed the connection")
    if kind == b"text" and data.startswith(b"error"):
        sys.exit(data.decode())
    return data


def main():
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    board, what = Board(sys.argv[1]), sys.argv[2:]
    if what[0] != "echo":
        print(ask(board, " ".join(what)).decode(), end="")
        return
    samples = array("h", ask(board, " ".join(what[:3])))
    for i, channel in enumerate(CHANNELS):
        path = Path(f"{what[3]}-{channel}.wav")
        path.parent.mkdir(parents=True, exist_ok=True)
        with wave.open(str(path), "wb") as out:
            out.setnchannels(1)
            out.setsampwidth(2)
            out.setframerate(16000)
            out.writeframes(samples[i :: len(CHANNELS)].tobytes())
    print(f"{len(samples) / len(CHANNELS) / 16000:.1f} s in {what[3]}-*.wav")


if __name__ == "__main__":
    main()
