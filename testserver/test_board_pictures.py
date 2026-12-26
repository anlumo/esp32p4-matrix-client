#!/usr/bin/env python3
"""Pictures from Element Web in a chat on the board. Reserve the board first
(tools/board.sh). It runs a test build and is logged in to the test server. Needs
ImageMagick.

  test_board_pictures.py <ip> <console log>

The log is that of tools/console.py, which has to run the whole time. The times of a photo
as phones make them are in it: once alone and once in a call, with the gaps in the sound.
"""
import re
import sys
import time

from calls import Caller
from element import SHOTS, new_account, playwright
from PIL import Image
from test_board import PITCH, SPEAKER, Display, joined
from test_pictures import make
from test_video import HANG_UP, SHRINK, board_calls, over

LOADED = re.compile(r"picture (\d+x\d+): (\d+) KB in (\d+) ms, decoded in (\d+) ms")
COLORS = {"r": (255, 0, 0), "g": (0, 255, 0), "b": (0, 0, 255), "w": (255, 255, 255)}
# The first chat of the list, and the last picture in a conversation.
SHRINK_VOICE = (50, 46)
FIRST_CHAT, LAST_PICTURE = (200, 110), (480, 560)


class Test:
    def __init__(self, anna, display, log):
        self.anna, self.display, self.log = anna, display, log

    def loaded(self):
        with open(self.log, errors="replace") as file:
            return LOADED.findall(file.read())

    def upload(self, path):
        page = self.anna.page
        page.locator(".mx_RoomView_body > input[type=file]").set_input_files(path)
        page.get_by_role("button", name="Upload", exact=True).click()
        page.locator(".mx_UploadConfirmDialog").wait_for(state="hidden")

    def next(self, what, before, seconds=60):
        """Waits for one more picture. Prints how long it took."""
        begin = time.time()
        self.anna.until(what, lambda: len(self.loaded()) > before, seconds)
        size, kbytes, loading, decoding = self.loaded()[before]
        print(f"  {what}: {size} from {kbytes} KB, loaded in {loading} ms, decoded in"
              f" {decoding} ms; {time.time() - begin:.1f} s in all", flush=True)
        return size

    def quarters(self, name):
        """The colours of a picture that is in the middle of the screen."""
        self.anna.page.wait_for_timeout(1500)
        path = SHOTS / f"board-{name}.png"
        self.display.board.shot(path)
        image = Image.open(path).convert("RGB")
        found = ""
        for x, y in ((500, 200), (780, 200), (500, 520), (780, 520)):
            pixel = image.getpixel((x, y))
            found += min(COLORS, key=lambda c: sum((a - b) ** 2 for a, b in zip(COLORS[c], pixel)))
        return found

    def large(self, what, name, place=LAST_PICTURE):
        before = len(self.loaded())
        self.display.tap(place)
        self.next(what, before, 150)
        colors = self.quarters(name)
        assert colors == "rgbw", f"{what}: {colors}"
        self.display.tap((640, 360))
        self.anna.page.wait_for_timeout(1000)

    def gaps(self):
        out, into = self.display.call("gaps").split()[:2]
        return int(out), int(into)


def main():
    display = Display(sys.argv[1])
    user = display.call("state").split()[0]
    assert user.endswith(":p4m.test"), f"not on the test server: {user}"
    display.call(f"volume {SPEAKER}")
    display.call(f"tone {PITCH}")
    display.call("room 0")
    SHOTS.mkdir(parents=True, exist_ok=True)
    photo = make("phone.jpg", (4000, 3000), "-attenuate", "0.5", "+noise", "Gaussian",
                 "-quality", "90")
    print(f"photo: 4000x3000, {photo.stat().st_size >> 10} KB", flush=True)
    with playwright() as p:
        anna = Caller(p, "anna")
        test = Test(anna, display, sys.argv[2])
        try:
            name = new_account("anna")
            anna.login(name, name)
            chat = anna.start_chat(user)
            anna.until("the board in the room", lambda: joined(anna, display, chat, user), 60)
            anna.open(chat)
            test.upload(photo)
            anna.page.wait_for_timeout(5000)
            before = len(test.loaded())
            display.tap(FIRST_CHAT)
            anna.page.wait_for_timeout(8000)
            print("  loaded:", test.loaded()[before:], flush=True)
            display.board.shot(SHOTS / "board-chat.png")
            if "look" in sys.argv:
                return
            test.large("encrypted photo, large", "large")
            for kind in "start", "video":
                board_calls(anna, display, chat, user) if kind == "video" else voice(
                    anna, display, chat)
                anna.page.wait_for_timeout(2000)
                display.tap(SHRINK if kind == "video" else SHRINK_VOICE)
                anna.page.wait_for_timeout(4000)
                display.board.shot(SHOTS / f"board-chat-{kind}.png")
                before = test.gaps()
                anna.page.wait_for_timeout(15000)
                quiet = test.gaps()
                for i in range(3):
                    test.large(f"in a call ({kind}), {i + 1}", f"large-{kind}")
                after = test.gaps()
                print(f"  gaps out and in: {quiet[0] - before[0]} and {quiet[1] - before[1]} in"
                      f" 15 s before, {after[0] - quiet[0]} and {after[1] - quiet[1]} with the"
                      f" pictures", flush=True)
                display.call("hangup")
                over(anna, display, chat)
                anna.page.wait_for_timeout(2000)
            print("ok")
        finally:
            display.call("hangup")
            anna.close()


def voice(anna, display, chat):
    display.call(f"start {chat}")
    anna.accept()
    anna.until("talking", lambda: display.phase().startswith("Talking"), 40)


if __name__ == "__main__":
    main()
