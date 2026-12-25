#!/usr/bin/env python3
"""Verifications that Element Web starts, and ones that a power cut interrupts.

  ./up.sh
  (cd ../crates && cargo build -p p4m-client --features pc --example shell)
  test_verification_restart.py [rounds]
  test_verification_restart.py end <cuts>    only cuts near the end of a verification
"""
import random
import re
import sys
import time

from element import new_account, playwright
from restart import SEND, Display, Friend
from test_verification import compare, make_recovery_key

OLD = "von Element, vor der Anmeldung"
CREATE = """
async () => (await mxMatrixClientPeg.get().createRoom({initial_state: [
  {type: 'm.room.encryption', state_key: '', content: {algorithm: 'm.megolm.v1.aes-sha2'}}]})).room_id
"""


def main():
    if sys.argv[1:2] == ["end"]:
        with playwright() as p:
            for _ in range(int(sys.argv[2])):
                run(p, cut_at_the_end)
        return
    rounds = int(sys.argv[1]) if len(sys.argv) > 1 else 1
    with playwright() as p:
        for i in range(rounds):
            for test in (element_starts, cut_when_asked, cut_at_the_pictures,
                         cut_after_our_answer, cut_at_the_end):
                run(p, test)
                print(f"{test.__name__}: ok", flush=True)
            print(f"round {i + 1} of {rounds}: ok", flush=True)


def run(p, test):
    """Every test has a new account, with a message that only the backup opens."""
    user = new_account("web")
    element = Friend(p)
    display = None
    try:
        element.login(user, user)
        make_recovery_key(element.page)
        room = element.run(CREATE)
        element.run(SEND, [room, [OLD]])
        # A hint that would be taken for the dialog with the pictures.
        element.page.get_by_role("button", name="Ok", exact=True).click(timeout=20_000)
        display = Display(user)
        display.logged_in()
        display.expect("Unverified")
        test(element, display)
        # The backup may not have the key at once.
        display.reads(room, [OLD], 60)
        element.run(SEND, [room, ["danach"]])
        display.reads(room, [OLD, "danach"])
        # All that is still so after one more start.
        display.cut()
        display.on()
        display.logged_in()
        display.expect("Verified), true")
        display.in_room(room)
        display.reads(room, [OLD, "danach"])
    except Exception:
        element.shot("verification-restart-fail")
        for log in display.logs if display else []:
            print(f"--- {log}\n{log.read_text()[-2000:]}")
        raise
    finally:
        if display:
            display.process.kill()
        element.close()


def element_starts(element, display):
    start(element, display)
    answer(display)
    compare(element, display, "Element asked")


def cut_when_asked(element, display):
    start(element, display)
    display.expect("Asked")
    display.cut()
    again(display)
    close(element)
    start(element, display)
    answer(display)
    compare(element, display, "Element asked again")


def cut_at_the_pictures(element, display):
    start(element, display)
    answer(display)
    display.expect("pictures: ")
    display.cut()
    again(display)
    assert "Unverified" in display.expect("trust and backup")
    # Element still shows the old pictures.
    close(element)
    ask(element, display)


def cut_after_our_answer(element, display):
    """Element waits for the rest, which never comes. Nobody trusts anybody."""
    start(element, display)
    answer(display)
    display.expect("pictures: ")
    match = element.page.get_by_role("button", name="They match")
    match.wait_for(timeout=30_000)
    assert display.ask("same")[0] == "ok same"
    display.cut()
    match.click()
    element.page.wait_for_timeout(2000)
    again(display)
    assert "Unverified" in display.expect("trust and backup")
    close(element)
    start(element, display)
    answer(display)
    compare(element, display, "once more")


def cut_at_the_end(element, display):
    """Both have agreed, and the power goes somewhere in the last steps."""
    start(element, display)
    answer(display)
    display.expect("pictures: ")
    match = element.page.get_by_role("button", name="They match")
    match.wait_for(timeout=30_000)
    delay = random.uniform(0, 0.4)
    match.click()
    display.tell("same")
    time.sleep(delay)
    display.cut()
    element.page.wait_for_timeout(2000)
    again(display)
    display.in_room("!")
    time.sleep(3)
    trusted = "(Verified)" in [re.sub(r".*Some\((\w+)\), \w+.*", r"(\1)", line)
                               for line in display.log.read_text().splitlines()]
    print(f"cut {delay:.2f} s after the answer, {'verified' if trusted else 'not verified'}",
          flush=True)
    close(element)
    if trusted:
        # Then the key of the backup has to come as well.
        end = time.time() + 30
        while "Verified), true" not in display.log.read_text():
            assert time.time() < end, "verified, but without the backup"
            time.sleep(0.2)
    else:
        # Element may trust us already, and then only we can start.
        ask(element, display)


def ask(element, display):
    display.tell("verify")
    element.page.get_by_role("button", name="Start Verification").click(timeout=20_000)
    compare(element, display, "we asked after the cut")


def answer(display):
    display.expect("Asked")
    display.tell("accept")
    display.expect("ok accept")


def again(display):
    display.on()
    display.logged_in()


def start(element, display):
    page = element.page
    page.get_by_role("button", name="User menu").click()
    page.get_by_role("menuitem", name="All settings").click()
    page.get_by_role("tab", name="Devices").click()
    line = page.locator("li", has_text=display.device)
    line.get_by_role("button", name="Show details").click()
    line.get_by_role("button", name=re.compile("Verify")).click()


def close(element):
    """Whatever dialogs Element has open."""
    page = element.page
    for _ in range(5):
        dialogs = page.locator(".mx_Dialog")
        if not dialogs.count():
            return
        done = page.get_by_role("button", name=re.compile("Got it|Done"))
        if done.count():
            done.first.click()
        else:
            page.keyboard.press("Escape")
        page.wait_for_timeout(500)
    raise TimeoutError("Element's dialogs stay open")


if __name__ == "__main__":
    main()
