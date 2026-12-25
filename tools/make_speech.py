#!/usr/bin/env python3
"""Write the speech for the tests of crates/sound: make_speech.py

Two computer voices (espeak-ng), coded as Opus by the original encoder (ffmpeg with
libopus) the way browsers do it: 48 kHz, 20 ms per packet. The files in
crates/sound/speech hold for each packet its length in two bytes, little endian,
and the packet. The firmware contains them only with the feature `remote`.
"""
import struct
import subprocess
import tempfile
from pathlib import Path

VOICES = {
    # What the other side says; it comes out of the loudspeaker.
    "far": (
        "de",
        150,
        "Guten Tag! Schön, dass wir uns heute hören. Ich wollte dir von unserem "
        "Ausflug an den See erzählen. Zuerst hat es geregnet, aber gegen Mittag kam "
        "die Sonne heraus, und wir sind noch bis zum alten Leuchtturm gewandert. "
        "Danach gab es Kaffee und Apfelkuchen. Was habt ihr am Wochenende gemacht?",
    ),
    # What is said in front of the display.
    "near": (
        "de+f3",
        160,
        "Hallo, ich verstehe dich sehr gut. Wir waren zu Hause und haben die Küche "
        "gestrichen. Die Farbe ist jetzt hellgelb, und morgen kommen die neuen "
        "Regale. Vielleicht besucht ihr uns ja bald einmal, dann zeige ich euch "
        "alles in Ruhe.",
    ),
}


def packets(ogg):
    """The packets of an Ogg file with one stream (RFC 3533)."""
    at, packet = 0, b""
    while at < len(ogg):
        assert ogg[at : at + 4] == b"OggS"
        sizes = ogg[at + 27 : at + 27 + ogg[at + 26]]
        at += 27 + len(sizes)
        for size in sizes:
            packet += ogg[at : at + size]
            at += size
            if size < 255:
                yield packet
                packet = b""


def main():
    out = Path(__file__).parent.parent / "crates/sound/speech"
    out.mkdir(exist_ok=True)
    for name, (voice, speed, text) in VOICES.items():
        with tempfile.TemporaryDirectory() as directory:
            wav, ogg = f"{directory}/speech.wav", f"{directory}/speech.ogg"
            subprocess.run(["espeak-ng", "-v", voice, "-s", str(speed), "-w", wav, text], check=True)
            options = "-ar 48000 -ac 1 -c:a libopus -b:a 32k -application voip -frame_duration 20"
            subprocess.run(
                ["ffmpeg", "-loglevel", "error", "-i", wav, "-af", "loudnorm=I=-20:TP=-3"]
                + options.split()
                + [ogg],
                check=True,
            )
            # The first two packets are the headers.
            speech = list(packets(Path(ogg).read_bytes()))[2:]
        data = b"".join(struct.pack("<H", len(p)) + p for p in speech)
        (out / f"{name}.opus").write_bytes(data)
        print(f"{name}: {len(speech) / 50:.1f} s, {len(data)} bytes")


if __name__ == "__main__":
    main()
