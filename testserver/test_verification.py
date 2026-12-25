#!/usr/bin/env python3
"""Verification, backup and encrypted chat between Element Web and our client.

  ./up.sh
  (cd ../crates && cargo build -p p4m-client --features pc --example shell)
  test_verification.py
"""
import re
import time

from element import Element, Shell, new_account, playwright

OLD = "von Element, vor der Anmeldung"


def main():
    with playwright() as p:
        user = new_account("web")
        element = Element(p)
        page = element.page
        shells = []
        try:
            element.login(user, user)
            key = make_recovery_key(page)

            # A chat with an old message.
            friend_name = new_account("freund")
            friend = Shell(friend_name, friend_name)
            shells.append(friend)
            friend.expect("logged in")
            friend.tell(f"chat @{user}:p4m.test")
            friend.expect("ok chat")
            open_invitation(page, friend_name)
            page.get_by_role("button", name=re.compile("Accept|Start chatting|Join")).first.click()
            say(page, OLD)
            wait_for(friend, OLD)
            print("Element -> our client, encrypted: ok")
            friend.tell("send 0 Antwort an Element")
            page.get_by_text("Antwort an Element").last.wait_for(timeout=20_000)
            print("our client -> Element, encrypted: ok")

            # We ask, Element accepts.
            display = Shell(user, user)
            shells.append(display)
            display.expect("Unverified")
            time.sleep(2)
            display.tell("verify")
            page.get_by_role("button", name="Start Verification").click(timeout=20_000)
            compare(element, display, "we asked")
            wait_for(display, OLD)
            print("old message with the key from Element: ok")
            display.tell("logout")
            display.expect("ok logout")

            # The recovery key that Element made.
            display = Shell(user, user)
            shells.append(display)
            display.expect("Unverified")
            display.tell(f"recover {key}")
            display.expect("ok recover")
            display.expect("Verified), true")
            wait_for(display, OLD)
            print("old message with the recovery key: ok")
            element.shot("verification-end")
            for shell in (display, friend):
                shell.tell("logout")
                shell.expect("ok logout")
        except Exception:
            element.shot("verification-fail")
            for shell in shells:
                print(shell.log.read_text()[-1500:])
            raise
        finally:
            for shell in shells:
                shell.process.kill()
            element.close()


def make_recovery_key(page):
    page.get_by_role("button", name="Create recovery key").click(timeout=30_000)
    text = page.get_by_text(re.compile(r"^Es\w\w( \w{4}){11}$")).inner_text(timeout=30_000)
    page.get_by_role("button", name="Continue").last.click()
    page.get_by_label("Enter recovery key").fill(text)
    page.get_by_role("button", name="Finish set up").click()
    page.get_by_role("button", name="Finish set up").wait_for(state="hidden", timeout=30_000)
    page.get_by_role("button", name="Done").click(timeout=20_000)
    return text


def open_invitation(page, name):
    hint = page.get_by_role("button", name="Ok", exact=True)
    invites = page.get_by_role("button", name="Toggle Invites section")
    invites.wait_for(timeout=20_000)
    if hint.count():
        hint.click()
    if not page.get_by_text(name).count():
        invites.click()
    page.get_by_text(name).first.click()


def say(page, text):
    box = page.get_by_role("textbox", name=re.compile("message", re.I)).last
    box.click(timeout=20_000)
    box.fill(text)
    box.press("Enter")


def wait_for(shell, text):
    # A key that was not in the backup yet is looked up again after 10 s.
    for _ in range(45):
        shell.tell("show 0")
        shell.expect("ok show")
        if text in shell.log.read_text():
            return
        time.sleep(1)
    raise TimeoutError(f"no {text!r}")


def compare(element, shell, name):
    page = element.page
    line = shell.expect("pictures: ").removeprefix("pictures: ")
    match = page.get_by_role("button", name="They match")
    match.wait_for(timeout=30_000)
    element.shot("compare")
    shown = page.get_by_role("dialog").last.inner_text().replace("\ufe0f", "")
    ours = line.split()
    assert [word for word in shown.split() if word in ours] == ours, (shown, line)
    print(f"same pictures ({name}): {line}")
    shell.tell("same")
    match.click()
    shell.expect("Done")
    shell.expect("Verified), true")
    print(f"verified, with the backup ({name}): ok")
    done = page.get_by_role("button", name=re.compile("Got it|Done"))
    if done.count():
        done.first.click()


if __name__ == "__main__":
    main()
