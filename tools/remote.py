#!/usr/bin/env python3
"""Operate a board that runs a build with the `remote` feature.

  remote.py <ip> shot <file.png>       picture on the glass, as the user sees it
  remote.py <ip> tap <x> <y>
  remote.py <ip> drag <x0> <y0> <x1> <y1> [milliseconds]
  remote.py <ip> type <text>           on the keyboard at the bottom of the screen
  remote.py <ip> get <url>             fetch it on the board; the result is in its log
  remote.py <ip> echo <url>            the same with a websocket that echoes
  remote.py <ip> photo <file.png> [width]
                                       picture of the camera, upright; width of the
                                       sensor's picture: 1280 or 640
  remote.py <ip> pictures <file.yuv> <width> <count>
                                       pictures in a row as the encoder gets them,
                                       352x640, yuv420p
  remote.py <ip> video <file.h264> <size> <kbit/s> <preview> <x> <y> <seconds> [fps] [width]
                                       sizes in sixteenths of 720x1280, 0 for none:
                                       4, 8, 12 or 16 for the clip (8 is 352x640),
                                       up to 9 for the preview (4 is 180x320)
  remote.py <ip> camera <command>      `bitrate <kbit/s>`, `rate <fps>` or `key`, while a
                                       video runs
  remote.py <ip> code <file.png>       QR codes in a picture, read as those of the camera
  remote.py <ip> grey <name>           what the reader of QR codes gets: <name>-automatic.pgm with the
                                       exposure for all of the picture, <name>-middle.pgm for its middle
  remote.py <ip> decode <core> <file.ivf>...
                                       how long VP8 takes, and whether the pictures are
                                       those of ffmpeg
  remote.py <ip> ppa                   how long the jobs of the PPA take
  remote.py <ip> play <file.ivf> <core> <x> <y> <w> <h> <seconds> <own> [camera]
                                       show it in that part of the screen; own: so many
                                       pictures per second as preview and for the encoder,
                                       from the camera with this width (640 or 1280), or
                                       a test picture

The camera shows a private room: do not put its pictures into the repository.
Needs Pillow for `shot` and `code`, and ffmpeg for `photo` and `decode`.
"""
import socket
import struct
import subprocess
import sys
import time
import zlib
from pathlib import Path

W, H = 1280, 720
KEYS = ["qwertzuiopü", "asdfghjklöä", "\1yxcvbnmß\2"]
SYMBOLS = ["1234567890", "-_.,:;!?'\"", "@#$%&*()+=/"]


class Board:
    def __init__(self, ip):
        if subprocess.run([Path(__file__).with_name("board.sh"), "check"]).returncode:
            sys.exit(1)
        self.s = socket.create_connection((ip, 4211), timeout=20)

    def send(self, line):
        self.s.sendall(line.encode() + b"\n")

    def tap(self, x, y):
        self.send(f"tap {int(x)} {int(y)}")
        time.sleep(0.16)

    def shot(self, path):
        from PIL import Image

        self.send("shot")
        data = b""
        while len(data) < W * H * 2:
            part = self.s.recv(65536)
            if not part:
                sys.exit("the board closed the connection")
            data += part
        glass = Image.frombuffer("RGB", (H, W), data, "raw", "BGR;16", 0, 1)
        glass.transpose(Image.Transpose.ROTATE_270).save(path)

    def receive(self, count):
        data = bytearray()
        while len(data) < count:
            part = self.s.recv(min(65536, count - len(data)))
            if not part:
                sys.exit("the board closed the connection")
            data += part
        return bytes(data)

    def line(self):
        head = b""
        while not head.endswith(b"\n"):
            head += self.receive(1)
        return head.decode()

    def planes(self, width, height):
        row = width * 3 // 2
        # Lines "U Y Y ..." and "V Y Y ..." in turns
        data = self.receive(row * height)
        y = bytearray(row * height * 2 // 3)
        y[0::2], y[1::2] = data[1::3], data[2::3]
        lines = [data[i : i + row : 3] for i in range(0, len(data), row)]
        return bytes(y) + b"".join(lines[0::2]) + b"".join(lines[1::2])

    def pictures(self, path, width, count):
        self.send(f"camera pictures {width} {count}")
        width, height, state = self.line().split(" ", 2)
        with open(path, "wb") as out:
            for _ in range(int(count)):
                out.write(self.planes(int(width), int(height)))
        print(state.strip())

    def photo(self, path, width="1280"):
        self.send(f"camera photo {width}")
        width, height, state = self.line().split(" ", 2)
        planes = self.planes(int(width), int(height))
        ffmpeg = "ffmpeg -v error -y -f rawvideo -pix_fmt yuv420p -i - -frames:v 1 -vf transpose=cclock".split()
        ffmpeg[4:4] = ["-s", f"{width}x{height}"]
        subprocess.run([*ffmpeg, path], input=planes, check=True)
        print(state.strip())

    def video(self, path, *numbers):
        """Next to the packets a .txt with one line each: kind, bytes, times."""
        numbers += ("30", "0")[len(numbers) - 6 :]
        self.send("camera video " + " ".join(numbers))
        with open(path, "wb") as clip, open(path + ".txt", "w") as log:
            while True:
                kind, key, length, taken, delay = struct.unpack("<cB2xIII", self.receive(16))
                content = self.receive(length)
                if kind == b"V":
                    clip.write(content)
                    log.write(f"{'key' if key else 'p'} {length} {taken} {delay}\n")
                elif kind == b"T":
                    print(content.decode(), flush=True)
                else:
                    break

    def ask(self, command, data=b""):
        """For `audio` and `video`."""
        self.s.settimeout(900)
        self.send(command)
        self.s.sendall(data)
        return self.receive(int(self.line().split()[1])).decode()

    def code(self, path):
        from PIL import Image

        picture = Image.open(path).convert("L")
        print(self.ask("code %d %d" % picture.size, picture.tobytes()))

    def grey(self, name):
        self.send("camera grey")
        for exposure in ("automatic", "middle"):
            width, height, state = self.line().split(" ", 2)
            pixels = self.receive(int(width) * int(height))
            with open(f"{name}-{exposure}.pgm", "wb") as out:
                out.write(f"P5 {width} {height} 255\n".encode() + pixels)
            print(state.strip())

    def ppa(self):
        print(self.ask("video ppa"))

    def load(self, path):
        data = Path(path).read_bytes()
        self.ask(f"video load {len(data)}", data)

    def decode(self, core, *paths):
        for path in paths:
            self.load(path)
            text = self.ask(f"video bench {core}").strip()
            same = f"checksum {checksum(path):08x};" in text
            print(f"{Path(path).name}: {text}\n  {'the same pictures as ffmpeg' if same else 'OTHER PICTURES THAN FFMPEG'}", flush=True)

    def play(self, path, *numbers):
        self.load(path)
        numbers += ("0",)[len(numbers) - 7 :]
        print(self.ask("video play " + " ".join(numbers)))

    def drag(self, x0, y0, x1, y1, ms=300):
        steps = max(2, int(ms) // 15)
        for i in range(steps + 1):
            self.send(f"down {x0 + (x1 - x0) * i // steps} {y0 + (y1 - y0) * i // steps}")
            time.sleep(0.015)
        self.send("up")

    def type(self, text):
        # Geometry of crates/ui/ui/keyboard.slint: 4 rows of 76 px, 6 px margin.
        top, width = H - 316 + 6, W - 12
        def row(i):
            return top + 76 * i + 38
        def key(rows, c):
            for i, keys in enumerate(rows):
                if c in keys:
                    if "\1" in keys:  # wide keys at both ends
                        unit = width / 11
                        return 6 + unit * (1.5 + keys.index(c) - 1 + 0.5), row(i)
                    return 6 + width / len(keys) * (keys.index(c) + 0.5), row(i)
            return None
        for c in text:
            if c == " ":
                self.tap(720, row(3))
            elif key(KEYS, c.lower()):
                if c != c.lower():
                    self.tap(80, row(2))
                self.tap(*key(KEYS, c.lower()))
            elif key(SYMBOLS, c):
                self.tap(100, row(3))
                self.tap(*key(SYMBOLS, c))
                self.tap(100, row(3))
            else:
                sys.exit(f"no key for {c!r}")

def checksum(path):
    """Of all pictures as ffmpeg decodes them, packed as for the PPA (`write_packed`)."""
    probe = "ffprobe -v error -show_entries stream=width,height -of csv=p=0".split()
    w, h = map(int, subprocess.run([*probe, path], capture_output=True, text=True, check=True).stdout.split(","))
    ffmpeg = ["ffmpeg", "-v", "fatal", "-c:v", "vp8", "-i", path]
    ffmpeg += "-fps_mode passthrough -pix_fmt yuv420p -f rawvideo -".split()
    raw = subprocess.run(ffmpeg, capture_output=True, check=True).stdout
    crc = 0
    for at in range(0, len(raw), w * h * 3 // 2):
        y = raw[at : at + w * h]
        chroma = raw[at + w * h : at + w * h * 3 // 2]
        packed = bytearray(w * h * 3 // 2)
        packed[1::3], packed[2::3] = y[0::2], y[1::2]
        both = bytearray(w * h // 2)
        for row in range(h):
            start = (row // 2 + row % 2 * (h // 2)) * (w // 2)
            both[row * (w // 2) : (row + 1) * (w // 2)] = chroma[start : start + w // 2]
        packed[0::3] = both
        crc = zlib.crc32(packed, crc)
    return crc


if __name__ == "__main__":
    if len(sys.argv) < 3 or len(sys.argv) < 4 and sys.argv[2] != "ppa":
        sys.exit(__doc__)
    board, what, args = Board(sys.argv[1]), sys.argv[2], sys.argv[3:]
    if what in ("get", "echo"):
        board.send(f"{what} {args[0]}")
    elif what == "camera":
        board.send("camera " + " ".join(args))
    elif what in ("shot", "type", "photo", "pictures", "video", "ppa", "decode", "play", "code", "grey"):
        getattr(board, what)(*args)
    else:
        getattr(board, what)(*map(int, args))
    time.sleep(0.2)
