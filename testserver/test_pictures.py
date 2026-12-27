#!/usr/bin/env python3
"""Pictures from real Element Web in our app, encrypted and not, and files that are made
to do harm. Needs ImageMagick.

  ./up.sh
  (cd ../crates && cargo build -p p4m-sim --example app)
  test_pictures.py

The app runs in the simulator (crates/sim/examples/app.rs). Screenshots: target/shots.
"""
import re
import subprocess
import time

from element import HERE, SHOTS, new_account, playwright
from restart import Friend

CREATE = """
async ([user, encrypted]) => (await mxMatrixClientPeg.get().createRoom({
  preset: 'private_chat', invite: [user], name: encrypted ? 'Mit Schloss' : 'Offen',
  initial_state: encrypted ? [{type: 'm.room.encryption', state_key: '', content:
    {algorithm: 'm.megolm.v1.aes-sha2'}}] : []})).room_id
"""
JOINED = """
([user, room]) => mxMatrixClientPeg.get().getRoom(room)?.getMember(user)?.membership === 'join'
"""
UPLOAD = """
async ([bytes, type]) => (await mxMatrixClientPeg.get().uploadContent(
  new Blob([new Uint8Array(bytes)], {type}), {type})).content_uri
"""
SEND = "([room, content]) => mxMatrixClientPeg.get().sendMessage(room, content).then(() => {})"
# What Element sent last, with the key of the file.
LAST = """
room => mxMatrixClientPeg.get().getRoom(room).getLiveTimeline().getEvents()
  .filter(e => e.getContent().msgtype === 'm.image').at(-1)?.getContent()
"""

# EXIF data of a photo that has to be turned by 90 degrees; ImageMagick adds none.
TURN_RIGHT = (b"\xff\xe1\0\x22Exif\0\0II*\0\x08\0\0\0\x01\0"
              b"\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0")


def make(name, size, *options):
    """Quarters in red, green, blue and white, with a little noise."""
    width, height = size
    path = SHOTS / name
    w, h = width // 2, height // 2
    subprocess.run(
        ["magick", "-size", f"{width}x{height}", "xc:white", "-stroke", "none",
         "-fill", "red", "-draw", f"rectangle 0,0 {w},{h}",
         "-fill", "lime", "-draw", f"rectangle {w},0 {width},{h}",
         "-fill", "blue", "-draw", f"rectangle 0,{h} {w},{height}",
         "-seed", "1", "-attenuate", "0.2", "+noise", "Gaussian", *options, path], check=True)
    return path


def same(found, expected):
    """Size and colours. Element rounds when it makes a picture smaller."""
    (size, colors), (wanted, wanted_colors) = found.split(), expected.split()
    pairs = zip(size.split("x"), wanted.split("x"))
    return colors == wanted_colors and all(abs(int(a) - int(b)) <= 1 for a, b in pairs)


class App:
    def __init__(self, user):
        host = re.search(r"HOST_IP=(.*)", (HERE / "data/env").read_text())[1]
        program = HERE.parent / "crates/target/x86_64-unknown-linux-gnu/debug/examples/app"
        self.log = SHOTS / f"app-{user}.log"
        self.process = subprocess.Popen(
            [program, f"http://{host}:18008", user, user], stdin=subprocess.PIPE,
            stdout=open(self.log, "w"), stderr=subprocess.STDOUT, text=True)

    def ask(self, command):
        before = len(self.log.read_text())
        self.process.stdin.write(command + "\n")
        self.process.stdin.flush()
        end = time.time() + 20
        while time.time() < end and self.process.poll() is None:
            text = self.log.read_text()[before:]
            if re.search(r"^ok$", text, re.M):
                return text.splitlines()
            time.sleep(0.02)
        raise RuntimeError(f"no answer to {command}:\n{self.log.read_text()[-3000:]}")

    def rows(self):
        lines = [line.split("|") for line in self.ask("rows") if line.startswith("row|")]
        names = ("text", "picture", "state", "size", "colors", "hint", "note")
        return [dict(zip(names, line[1:])) for line in lines]

    def viewer(self):
        line = next(x for x in self.ask("viewer") if x.startswith("viewer|")).split("|")
        return dict(zip(("shown", "state", "colors", "hint"), line[1:]))

    def until(self, what, check, seconds=30):
        end = time.time() + seconds
        while not (result := check()):
            if time.time() > end:
                raise TimeoutError(f"app: no {what}: {self.rows()}, {self.viewer()}")
            time.sleep(0.05)
        return result

    def picture(self, count, wanted=("Ready", "Failed")):
        """The last row, when there are so many and its picture has this state."""
        def found():
            rows = self.rows()
            return rows[-1] if len(rows) == count and rows[-1]["state"] in wanted else None
        return self.until(f"picture {count}", found)


class Test:
    def __init__(self, element, app, user):
        self.element, self.app, self.user = element, app, user

    def room(self, encrypted):
        element, app = self.element, self.app
        self.id = element.run(CREATE, [f"@{self.user}:p4m.test", encrypted])
        self.count = 0
        app.until("invitation", lambda: self.is_open())
        app.ask(f"join {self.id}")
        element.until("our app in the room", lambda: element.run(
            JOINED, [f"@{self.user}:p4m.test", self.id]))
        element.page.goto(element.page.url.split("#")[0] + f"#/room/{self.id}")
        element.page.locator(".mx_MessageComposer").wait_for()

    def is_open(self):
        self.app.ask(f"open {self.id}")
        return any(line.startswith(f"room|{self.id}|") for line in self.app.ask("rows"))

    def upload(self, path):
        """As a user does: choose a file, look at it, send."""
        page = self.element.page
        page.locator(".mx_RoomView_body > input[type=file]").set_input_files(path)
        page.get_by_role("button", name="Upload", exact=True).click()
        self.count += 1
        # Gone from the dialog, and on its way.
        page.locator(".mx_UploadConfirmDialog").wait_for(state="hidden")

    def send(self, content):
        self.element.run(SEND, [self.id, {"msgtype": "m.image", "body": "x", **content}])
        self.count += 1

    def expect(self, what, size=None, colors="rgbw", hint=None):
        row = self.app.picture(self.count)
        found = f"{row['state']} {row['size']} {row['colors']} {row['hint']}"
        print(f"  {what}: {found.strip()}", flush=True)
        if hint:
            assert row["state"] == "Failed" and hint in row["hint"], row
        else:
            assert row["state"] == "Ready", row
            assert same(row["colors"], f"{size} {colors}"), row
            assert row["colors"].startswith(row["size"]), row
        return row

    def expect_large(self, what, size, colors="rgbw", hint=None):
        """Touch the last picture. It is at the bottom, on the left."""
        app = self.app
        app.ask("tap 480 560")
        view = app.until("large picture", lambda: (
            v if (v := app.viewer())["state"] in ("Ready", "Failed") else None))
        print(f"    large: {view['state']} {view['colors']} {view['hint']}", flush=True)
        assert view["shown"] == "true", view
        if hint:
            assert view["state"] == "Failed" and hint in view["hint"], view
        else:
            assert same(view["colors"], f"{size} {colors}"), view
        app.ask(f"shoot pictures-{what}-large")
        app.ask("tap 640 360")
        assert app.viewer()["shown"] == "false"

    def from_element(self, name):
        """The same files in both kinds of rooms."""
        photo = make("photo.jpg", (4000, 3000), "-quality", "88")
        self.upload(photo)
        self.expect(f"photo of {photo.stat().st_size >> 10} KB", "320x240")
        self.app.ask(f"shoot pictures-{name}")
        self.expect_large(name, "960x720")
        self.upload(make("portrait.jpg", (900, 1600), "-interlace", "JPEG"))
        self.expect("progressive", "135x240")
        self.expect_large(f"{name}-portrait", "405x720")
        self.upload(make("drawing.png", (500, 200)))
        self.expect("PNG", "320x128")
        # Red has to be at the top left, however the camera was held.
        turned = make("turned.jpg", (600, 400), "-rotate", "270")
        data = turned.read_bytes()
        turned.write_bytes(data[:2] + TURN_RIGHT + data[2:])
        self.upload(turned)
        self.expect("photo that lies on its side", "320x213")
        self.expect_large(f"{name}-turned", "600x400")
        self.upload(make("post.webp", (800, 600)))
        self.expect("WebP", "320x240")
        self.upload(make("tiny.png", (24, 16), "-depth", "8"))
        self.expect("tiny", "24x16")

    def upload_raw(self, data, kind="image/jpeg"):
        return self.element.run(UPLOAD, [list(data), kind])

    def nonsense(self):
        """What no honest client sends, in a room without encryption."""
        good = make("good.jpg", (800, 600)).read_bytes()
        url = self.upload_raw(good)
        for w, h, size in [(1, 100000, 10), (0, -5, -1), (2**32 + 5, "x", None),
                           (2**53 - 1, 2**53 - 1, 2**53 - 1)]:
            self.send({"url": url, "info": {"w": w, "h": h, "size": size}})
            self.expect(f"claims {w}x{h}, {size} bytes", "320x240")
        self.expect_large("claims", "800x600")
        for text, data in [("a web page", b"<html><script>alert(1)</script></html>"),
                           ("half a photo", good[:len(good) // 2]),
                           ("SVG", b"<svg xmlns='http://www.w3.org/2000/svg'/>")]:
            self.send({"url": self.upload_raw(data)})
            row = self.app.picture(self.count)
            print(f"  {text}: {row['state']} {row['hint']}")
            # The server or our decoder may still find something in a half photo.
            assert row["state"] == "Failed" or text == "half a photo", row
        for bad in ["mxc://p4m.test/doesnotexist", "mxc://", "https://p4m.test/a.jpg",
                    "mxc://p4m.test/../../v3/sync"]:
            self.send({"url": bad})
            row = self.app.picture(self.count)
            print(f"  {bad}: {row['state']} {row['hint']}")
            assert row["state"] == "Failed", row
        self.app.ask("shoot pictures-nonsense")

    def encrypted_nonsense(self):
        self.upload(make("secret.jpg", (300, 200)))
        self.expect("before", "300x200")
        def sent():
            content = self.element.run(LAST, self.id)
            return content and content["body"] == "secret.jpg" and content.get("file")
        file = self.element.until("secret.jpg", sent)
        self.send({"file": {**file, "hashes": {"sha256": "A" * 43}}})
        self.expect("wrong checksum", hint="beschädigt")
        self.send({"file": {"url": file["url"]}})
        self.expect("without a key", hint="beschädigt")
        self.send({"file": file, "info": {"size": 50_000_000}})
        self.expect("claims 50 MB", hint="zu groß")
        self.send({"file": file, "filename": "a.jpg", "body": "Unser Urlaub"})
        row = self.expect("with a text", "300x200")
        assert row["text"] == "Unser Urlaub", row
        # A large one without a small version.
        gif = make("moving.gif", (300, 200))
        self.upload(gif)
        self.expect("GIF", hint="Bildformat")
        self.app.ask("shoot pictures-encrypted-nonsense")

    def many(self):
        """More than are kept: scrolling back loads the first ones again."""
        url = self.upload_raw(make("good.jpg", (800, 600)).read_bytes())
        for i in range(30):
            self.send({"url": url, "info": {"w": 800, "h": 600}})
        self.expect("30 more", "320x240")
        loaded = [r["state"] for r in self.app.rows()].count("Ready")
        print(f"  {loaded} of {self.count} loaded")
        self.app.ask("slowest")
        # Each drag is 400 px, a picture with its frame about 280.
        for _ in range(40):
            self.app.ask("drag 700 150 700 550")
            time.sleep(0.2)
        rows = self.app.rows()
        kept = [r["state"] for r in rows].count("Ready")
        print(f"  after scrolling up: {kept} kept, {self.app.ask('slowest')[0]} ms")
        # Those that need less memory than most come on top.
        assert 10 < kept <= 25, rows
        self.app.ask("shoot pictures-scrolled")


def main():
    SHOTS.mkdir(parents=True, exist_ok=True)
    with playwright() as p:
        element, app = Friend(p), None
        try:
            web, user = new_account("web"), new_account("display")
            element.login(web, web)
            app = App(user)
            test = Test(element, app, user)
            for encrypted in (False, True):
                name = "encrypted" if encrypted else "open"
                print(f"{name}:", flush=True)
                test.room(encrypted)
                test.from_element(name)
                test.encrypted_nonsense() if encrypted else test.nonsense()
            test.many()
            print("ok")
        except BaseException:
            element.shot("pictures-fail")
            if app and app.process.poll() is None:
                app.ask("shoot pictures-fail")
            raise
        finally:
            if app:
                app.process.kill()
            element.close()


if __name__ == "__main__":
    main()
