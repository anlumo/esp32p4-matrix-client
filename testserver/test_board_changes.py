#!/usr/bin/env python3
"""The board edits and deletes its messages, seen by Element Web. Reserve the board first
(tools/board.sh). It runs a test build and is logged in to the test server.

  test_board_changes.py <ip>

Screenshots: target/shots/board-change-*.png
"""
import sys
import time

from calls import Caller
from element import SHOTS, new_account, playwright
from test_board import Display, joined
from test_changes import MESSAGES

FIELD, FIRST_CHAT, HEADING = (700, 680), (200, 110), (800, 38)
# The last message, and in it "Bearbeiten" or the red "Löschen", and the grey "Löschen".
LAST, LEFT, RIGHT = (1200, 600), (1006, 586), (1180, 586)
# While the keyboard is open: the arrow or the check mark, and left of the first letter.
SEND, START = (1234, 364), (424, 364)


def main():
    display = Display(sys.argv[1])
    user = display.call("state").split()[0]
    assert user.endswith(":p4m.test"), f"not on the test server: {user}"
    SHOTS.mkdir(parents=True, exist_ok=True)
    with playwright() as p:
        anna = Caller(p, "anna")

        def pause(ms):
            anna.page.wait_for_timeout(ms)

        def shot(name):
            display.board.shot(SHOTS / f"board-change-{name}.png")

        def messages():
            found = anna.page.evaluate(MESSAGES, chat)
            assert not any(m["text"] == "broken" for m in found), found
            return found

        def until(what, check):
            begin = time.time()
            anna.until(what, check, 30)
            print(f"{what}: in Element after {time.time() - begin:.1f} s", flush=True)

        def write(text):
            display.tap(FIELD)
            pause(800)
            display.board.type(text)
            display.tap(SEND)
            pause(300)
            display.tap(HEADING)
            until(f"{text!r}", lambda: text in [m["text"] for m in messages()])
            pause(800)

        def message():
            return next(m for m in messages() if m["id"] == ours)

        try:
            name = new_account("anna")
            anna.login(name, name)
            chat = anna.start_chat(user)
            anna.until("the board in the room", lambda: joined(anna, display, chat, user), 60)
            anna.open(chat)
            anna.js("await client.sendMessage(arg, {msgtype: 'm.text', body: 'Wann?'})", chat)
            pause(6000)
            display.tap(FIRST_CHAT)
            pause(2500)
            write("um acht")
            ours = next(m["id"] for m in messages() if m["text"] == "um acht")

            display.tap(LAST)
            pause(400)
            shot("1-buttons")
            display.tap(LEFT)
            pause(800)
            display.board.type(" oder neun")
            pause(300)
            shot("2-typing")
            display.tap(SEND)
            until("edited", lambda: message()["text"] == "um acht oder neun")
            pause(800)
            shot("3-edited")

            # The start of the text.
            display.tap(LAST)
            pause(400)
            display.tap(LEFT)
            pause(800)
            display.tap(START)
            pause(300)
            display.board.type("so ")
            display.tap(SEND)
            until("edited at the start", lambda: message()["text"] == "so um acht oder neun")
            pause(800)

            # Twice at the same place does nothing.
            for place in LAST, RIGHT, RIGHT:
                display.tap(place)
                pause(400)
            shot("4-not-deleted")
            pause(2000)
            assert not message()["deleted"]
            for place in LAST, RIGHT:
                display.tap(place)
                pause(400)
            shot("5-sure")
            display.tap(LEFT)
            until("deleted", lambda: message()["deleted"])
            pause(1500)
            shot("6-deleted")
            print("ok")
        except BaseException:
            anna.shot("board-change-fail")
            shot("fail")
            raise
        finally:
            anna.close()


if __name__ == "__main__":
    main()
