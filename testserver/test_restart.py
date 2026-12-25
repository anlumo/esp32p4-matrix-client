#!/usr/bin/env python3
"""Our client loses its power in the middle of a chat with Element Web.

  ./up.sh
  (cd ../crates && cargo build -p p4m-client --features pc --example shell)
  test_restart.py [rounds]

Our client has no backup of the keys here: it would hide a key that got lost.
"""
import re
import sys

from element import Shell, new_account, playwright
from restart import Display, Friend
from test_verification import make_recovery_key, open_invitation, say


def main():
    rounds = int(sys.argv[1]) if len(sys.argv) > 1 else 1
    with playwright() as p:
        for i in range(rounds):
            run(p)
            print(f"round {i + 1} of {rounds}: ok", flush=True)


def run(p):
    web, name = new_account("web"), new_account("display")
    element = Friend(p)
    page = element.page
    shells = []
    try:
        element.login(web, web)
        make_recovery_key(page)
        display = Display(name)
        shells.append(display)
        display.logged_in()
        answer, lines = display.ask(f"chat @{web}:p4m.test")
        assert answer == "ok chat", answer
        room = lines[-1]
        open_invitation(page, name)
        page.get_by_role("button", name=re.compile("Accept|Start chatting|Join")).first.click()
        texts = []

        def from_element(*new):
            for text in new:
                say(page, text)
                element.reads(room, text)
                texts.append(text)

        def from_display(text):
            answer, _ = display.ask(f"send {room} {text}")
            assert answer == "ok send", answer
            texts.append(text)
            return element.reads(room, text)["session"]

        def back_on():
            display.on()
            display.logged_in()
            display.in_room(room)
            everything()

        def everything():
            """Both sides can read all there is, once."""
            display.reads(room, texts)
            there = element.timeline(room)
            assert [m["body"] for m in there] == texts, there
            assert not any(m["broken"] for m in there), there

        from_element("Hallo Display", "Bist du da?")
        display.reads(room, texts)
        from_display("Ja, hier")
        keys = element.device_keys(display)

        display.cut()
        from_element("Eins, du bist aus", "Zwei, du bist aus", "Drei, du bist aus")
        back_on()
        from_display("Wieder da")
        from_element("Willkommen")
        everything()
        print("messages from while we were off: ok", flush=True)

        # The key of our session has to go to somebody we have never seen.
        third = new_account("dritt")
        guest = Shell(third, third)
        shells.append(guest)
        guest.expect("logged in")
        display.cut()
        element.run("([room, user]) => mxMatrixClientPeg.get().invite(room, user)",
                    [room, f"@{third}:p4m.test"])
        guest.pause(1)
        guest.tell(f"join {room}")
        guest.expect("ok join")
        from_element("Jetzt sind wir drei")
        back_on()
        before = from_display("Hallo zu dritt")
        see(guest, room, "Hallo zu dritt")
        guest.tell(f"send {room} Hallo vom Gast")
        guest.expect("ok send")
        texts.append("Hallo vom Gast")
        element.reads(room, "Hallo vom Gast")
        everything()
        print("somebody joined while we were off: ok", flush=True)

        display.cut()
        element.run("([room, user]) => mxMatrixClientPeg.get().kick(room, user)",
                    [room, f"@{third}:p4m.test"])
        from_element("Wieder zu zweit")
        back_on()
        after = from_display("Der Gast darf das nicht lesen")
        assert after != before, "the one who left still has the key"
        everything()
        print("somebody left while we were off, new session: ok", flush=True)

        # Our new session goes on after a restart, it does not start again.
        display.cut()
        back_on()
        assert from_display("Gleiche Sitzung") == after
        # And Element's session changes, once while we are there and once while not.
        old = element.reads(room, "Wieder zu zweit")["session"]
        say(page, "/discardsession")
        from_element("Neue Sitzung")
        display.reads(room, texts)
        new = element.reads(room, "Neue Sitzung")["session"]
        display.cut()
        say(page, "/discardsession")
        from_element("Noch eine neue Sitzung")
        newest = element.reads(room, "Noch eine neue Sitzung")["session"]
        assert len({old, new, newest}) == 3, (old, new, newest)
        back_on()
        from_display("Alles gelesen")
        from_element("Dann ist es gut")
        everything()
        print("restart after the session was changed: ok", flush=True)
        assert element.device_keys(display) == keys
        assert "Der Gast" not in guest.log.read_text()
        for shell in shells:
            shell.tell("logout")
            shell.expect("ok logout")
    except Exception:
        element.shot("restart-fail")
        for shell in shells:
            print(shell.log.read_text()[-3000:])
        raise
    finally:
        for shell in shells:
            shell.process.kill()
        element.close()


def see(shell, room, text):
    for _ in range(30):
        shell.tell(f"show {room}")
        shell.expect("ok show")
        if text in shell.log.read_text():
            return
        shell.pause(1)
    raise TimeoutError(f"no {text!r}")


if __name__ == "__main__":
    main()
