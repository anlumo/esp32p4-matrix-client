#!/usr/bin/env python3
"""Texts between the board and Element Web, also when the board has no network and then no
power. Reserve the board first (tools/board.sh). It runs a test build and is logged in to
the test server.

  test_board_chat.py <ip> <Python with pyserial, like that of ESP-IDF>

It restarts the board: nothing else may read its console meanwhile.

Screenshots: target/shots/board-text-*.png
"""
import os
import subprocess
import sys
import tempfile
import time

from calls import Caller
from element import HERE, SHOTS, new_account, playwright
from test_board import Display, joined

FIELD, FIRST_CHAT = (700, 680), (200, 110)
# While the keyboard is open.
SEND = (1234, 364)
# Of the only message that has failed, at the bottom of the conversation.
AGAIN = (1006, 586)
TEXTS = """
return client.getRoom(arg).getLiveTimeline().getEvents()
  .filter(e => e.getType() === 'm.room.message')
  .map(e => e.isDecryptionFailure() ? 'broken' : e.getContent().body)
"""
WRITE = "await client.sendMessage(arg[0], {msgtype: 'm.text', body: arg[1]})"



class Console:
    """Restarts the board, and reaches it when it has no network."""

    def __init__(self, python):
        self.python, self.recorder = python, None
        folder = tempfile.mkdtemp(prefix="p4m-chat-")
        self.log, self.fifo = os.path.join(folder, "console.log"), os.path.join(folder, "fifo")

    def restart(self):
        self.stop()
        if os.path.exists(self.log):
            os.replace(self.log, self.log + ".before")
        self.recorder = subprocess.Popen(
            [self.python, HERE.parent / "tools/console.py", "3000", self.log, self.fifo])
        end = time.time() + 60
        while time.time() < end:
            time.sleep(1)
            if os.path.exists(self.log) and "rooms loaded" in self.text():
                return
        raise TimeoutError("the board does not start")

    def text(self):
        with open(self.log, errors="replace") as file:
            return file.read()

    def tap(self, place):
        with open(self.fifo, "w") as fifo:
            # First an end for what the restart has left in the line.
            fifo.write(f"\ntap {place[0]} {place[1]}\n")

    def stop(self):
        if self.recorder:
            self.recorder.kill()
            self.recorder.wait()


def main():
    console = Console(sys.argv[2])
    console.restart()
    time.sleep(3)
    display = Display(sys.argv[1])
    user = display.call("state").split()[0]
    assert user.endswith(":p4m.test"), f"not on the test server: {user}"
    SHOTS.mkdir(parents=True, exist_ok=True)
    with playwright() as p:
        anna = Caller(p, "anna")

        def there(text, seconds=30):
            begin = time.time()
            anna.until(text, lambda: text in anna.js(TEXTS, chat), seconds)
            assert "broken" not in anna.js(TEXTS, chat)
            return f"in Element after {time.time() - begin:.1f} s"

        def write(text, send=True):
            display.tap(FIELD)
            anna.page.wait_for_timeout(1000)
            display.board.type(text)
            display.board.shot(SHOTS / f"board-text-{text.replace(' ', '-')}.png")
            if send:
                display.tap(SEND)

        try:
            name = new_account("anna")
            anna.login(name, name)
            chat = anna.start_chat(user)
            anna.until("the board in the room", lambda: joined(anna, display, chat, user), 60)
            anna.open(chat)
            anna.js(WRITE, [chat, "von Element"])
            anna.page.wait_for_timeout(8000)
            display.tap(FIRST_CHAT)
            anna.page.wait_for_timeout(2000)
            write("hallo")
            print("a text of the board:", there("hallo"), flush=True)
            for text in "eins", "zwei":
                anna.js(WRITE, [chat, text])
            anna.page.wait_for_timeout(3000)
            display.board.shot(SHOTS / "board-text-both.png")

            # Sent without network, then the power goes.
            write("ohne netz", send=False)
            display.board.send("call offline 100")
            anna.page.wait_for_timeout(4000)
            console.tap(SEND)
            anna.page.wait_for_timeout(1500)
            x, y = SEND
            assert f"tap at {x}, {y}" in console.text().split("connection abort")[-1], console.text()[-3000:]
            console.restart()
            anna.page.wait_for_timeout(5000)
            assert anna.js(TEXTS, chat).count("ohne netz") == 0
            display = Display(sys.argv[1])
            display.tap(FIRST_CHAT)
            anna.page.wait_for_timeout(2000)
            display.board.shot(SHOTS / "board-text-failed.png")
            display.tap(AGAIN)
            print("a text without network and then without power, sent again:",
                  there("ohne netz"), flush=True)
            anna.page.wait_for_timeout(2000)
            display.board.shot(SHOTS / "board-text-again.png")
            assert anna.js(TEXTS, chat).count("ohne netz") == 1

            # The power goes at the moment of sending: it may be there or have failed.
            write("strom weg")
            console.restart()
            display = Display(sys.argv[1])
            anna.page.wait_for_timeout(5000)
            display.tap(FIRST_CHAT)
            anna.page.wait_for_timeout(2000)
            display.board.shot(SHOTS / "board-text-cut.png")
            print("in Element after a cut while sending:",
                  anna.js(TEXTS, chat).count("strom weg"), flush=True)
        finally:
            anna.close()
            console.stop()


if __name__ == "__main__":
    main()
