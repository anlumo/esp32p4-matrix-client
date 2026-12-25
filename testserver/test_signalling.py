#!/usr/bin/env python3
"""Our client in calls with Element Web: ringing, media keys, leaving. The media is in test_media.py.

  ./up.sh
  (cd ../crates && cargo build -p p4m-client --features pc --example shell)
  test_signalling.py [runs]
"""
import re
import sys
import time

from calls import Caller
from element import Shell, new_account, playwright


def main():
    runs = int(sys.argv[1]) if len(sys.argv) > 1 else 1
    for run in range(1, runs + 1):
        start = time.time()
        with playwright() as p:
            one_run(p)
        print(f"run {run} of {runs}: ok, {time.time() - start:.0f} s", flush=True)


def one_run(p):
    anna, ben = Caller(p, "anna"), Caller(p, "ben")
    shells = []
    Shell.pause = staticmethod(lambda seconds: anna.page.wait_for_timeout(seconds * 1000))
    try:
        for caller in (anna, ben):
            name = new_account(caller.name)
            caller.login(name, name)
        name = new_account("display")
        display = f"@{name}:p4m.test"
        shell = start(name, shells)

        chat = anna.start_chat(display)
        enter(shell, chat)
        anna.open(chat)
        # The keys of our device have to be there, or Element cannot send its own.
        anna.until("our joining", lambda: anna.js(
            "return client.getRoom(arg[0]).getMember(arg[1])?.membership === 'join'",
            [chat, display]))

        element_calls_and_we_decline(anna, shell)
        shell = element_calls_and_we_vanish(anna, shell, shells, chat, display)
        we_call(anna, shell, chat, display)
        three_in_a_call(anna, ben, shell, display)
    except Exception:
        for caller in (anna, ben):
            caller.shot(f"signalling-fail-{caller.name}")
            caller.report()
        for shell in shells:
            print(shell.log.read_text()[-3000:])
        raise
    finally:
        for shell in shells:
            shell.process.kill()
        anna.close()
        ben.close()


def start(name, shells):
    shell = Shell(name, name)
    shells.append(shell)
    line = shell.expect("logged in")
    shell.device = line.split(", ")[-1]
    shell.member = f"@{name}:p4m.test:{shell.device}"
    return shell


def find(shell, room):
    """Wait until our client knows the room."""
    for _ in range(40):
        shell.tell("rooms")
        shell.expect("ok rooms")
        if room in shell.log.read_text():
            return
        shell.pause(0.5)
    raise TimeoutError("no room")


def enter(shell, room):
    find(shell, room)
    shell.tell(f"join {room}")
    shell.expect("ok join")


def key(shell, whose, user="", index=None, seconds=30):
    """The hash of the latest key that the shell has printed in this call."""
    number = r"\d+" if index is None else index
    end = time.time() + seconds
    pattern = re.compile(rf"^{whose} key {number} of ({re.escape(user)}\S*): (\w+)$", re.M)
    while time.time() < end:
        found = pattern.findall(shell.log.read_text().rpartition("\nin the call\n")[2])
        if found:
            return found[-1][1]
        shell.pause(0.2)
    raise TimeoutError(f"no {whose} key {number} of {user}\n{shell.log.read_text()[-2000:]}")


def element_calls_and_we_decline(anna, shell):
    anna.start_call()
    shell.expect(f"{anna.user} calls: Ring, Audio")
    print("Element calls, it rings here: ok")
    shell.tell("decline")
    shell.expect("ok decline")
    shell.expect("the call was declined here")
    anna.until("end after our decline", lambda: not anna.in_call())
    print("we decline, Element stops calling: ok")


def element_calls_and_we_vanish(anna, shell, shells, chat, display):
    anna.start_call()
    shell.expect(f"{anna.user} calls: Ring, Audio")
    assert not anna.shows(display)
    shell.tell(f"call {chat}")
    shell.expect("in the call")
    anna.until("us in the call", lambda: shell.member in anna.members(chat))
    anna.until("us on the screen", lambda: anna.shows(display))
    shell.expect("the call no longer rings")
    print("we take the call, Element Call shows us: ok")

    ours, theirs = key(shell, "own", index=0), key(shell, "their", anna.user, 0)
    anna.until("our key", lambda: {ours, theirs} <= anna.key_hashes())
    print("both sides have both media keys: ok")

    # Longer than the leave event waits: it is renewed.
    anna.page.wait_for_timeout(22_000)
    assert shell.member in anna.members(chat) and anna.shows(display)
    print("still there after 22 s: ok")
    anna.shot("signalling-in-call")
    vanish(anna, shell, chat)
    # In a chat of two Element Call ends the call then.
    anna.until("end of the call", lambda: not anna.in_call())
    return start(display[1:].split(":")[0], shells)


def vanish(anna, shell, room):
    shell.process.kill()
    killed = time.time()
    anna.until("our disappearing", lambda: shell.member not in anna.members(room), 40)
    took = time.time() - killed
    assert took < 25, took
    print(f"killed, out of the call after {took:.0f} s: ok")


def we_call(anna, shell, chat, display):
    find(shell, chat)
    shell.tell(f"call {chat} ring")
    shell.expect("in the call")
    anna.decline()
    shell.expect(f"{anna.user} declines the call")
    print("we call, it rings in Element, declining arrives here: ok")
    shell.tell("hangup")
    shell.expect("ok hangup")
    anna.until("end of our call", lambda: not anna.members(chat))

    shell.tell(f"call {chat} ring")
    shell.expect("in the call")
    anna.accept()
    anna.until("us on the screen", lambda: anna.in_call() and anna.shows(display))
    ours = key(shell, "own")
    anna.until("our key", lambda: ours in anna.key_hashes())
    print("we call, Element takes the call: ok")
    shell.tell("hangup")
    shell.expect("ok hangup")
    anna.until("our leaving", lambda: shell.member not in anna.members(chat), 5)
    print("we hang up, gone at once: ok")
    anna.until("end of the call", lambda: not anna.in_call())


def three_in_a_call(anna, ben, shell, display):
    group = anna.start_group(ben.user, display)
    ben.until("invitation", lambda: ben.js("return !!client.getRoom(arg)", group))
    ben.join(group)
    enter(shell, group)
    anna.open(group)
    ben.open(group)
    anna.until("all three", lambda: anna.js(
        "return client.getRoom(arg).getJoinedMemberCount()", group) == 3)
    anna.start_call("Video")
    anna.leave_lobby()
    ben.accept()
    ben.until("two in the call", lambda: len(ben.members(group)) == 2)
    shell.tell(f"call {group}")
    shell.expect("in the call")
    for caller in (anna, ben):
        caller.until("three in the call", lambda: len(caller.members(group)) == 3)
        caller.until("us on the screen", lambda: caller.shows(display))
    ours = key(shell, "own")
    for caller in (anna, ben):
        theirs = key(shell, "their", caller.user)
        caller.until("the keys", lambda: {ours, theirs} <= caller.key_hashes())
    print("three in a call, everybody has the keys: ok")

    before = len(shell.log.read_text())
    ben.hang_up()
    left = time.time()
    anna.until("the leaving", lambda: len(anna.members(group)) == 2)
    end = time.time() + 30
    pattern = re.compile(r"^(own|their) key (\d+) of (\S+): (\w+)$", re.M)
    while time.time() < end:
        new = {whose: (index, key) for whose, index, _, key
               in pattern.findall(shell.log.read_text()[before:])}
        if len(new) == 2:
            break
        shell.pause(0.2)
    assert len(new) == 2, new
    took = time.time() - left
    anna.until("the new keys", lambda: {key for _, key in new.values()} <= anna.key_hashes())
    print(f"somebody left, new keys on both sides after {took:.0f} s"
          f" (ours is {new['own'][0]}, Element's {new['their'][0]}): ok")

    vanish(anna, shell, group)
    anna.until("one less on the screen", lambda: anna.in_call() and not anna.shows(display))
    print("Element Call goes on without us: ok")
    anna.hang_up()


if __name__ == "__main__":
    main()
