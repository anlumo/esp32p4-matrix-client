#!/usr/bin/env python3
"""The power of our client goes at random moments of a chat with Element Web.

  ./up.sh
  (cd ../crates && cargo build -p p4m-client --features pc --example shell)
  test_powercut.py [rounds [seed]]

The seed decides what happens in which round and when the power goes. The server and
the network are not as punctual, so a failure may need a few tries to come back.
"""
import random
import re
import sys
import time
from collections import Counter

from element import new_account, playwright
from restart import SEND, Display, Friend, flash_log
from test_verification import make_recovery_key

# Smaller than on the board, so that the store moves to its other half now and then. A
# half has to hold the keys of all rounds, about 1.4 KB per round.
FLASH = 512 << 10
CREATE = """
async user => (await mxMatrixClientPeg.get().createRoom({
  preset: 'private_chat', invite: [user],
  // A new Megolm session every few messages, on both sides.
  initial_state: [{type: 'm.room.encryption', state_key: '', content:
    {algorithm: 'm.megolm.v1.aes-sha2', rotation_period_msgs: 5}}]})).room_id
"""
DISCARD = "room => mxMatrixClientPeg.get().getCrypto().forceDiscardSession(room)"
# Does not wait, so that the power can go in between.
START_SENDING = f"argument => {{ window.p4mSending = ({SEND.strip()})(argument); }}"


def main():
    rounds = int(sys.argv[1]) if len(sys.argv) > 1 else 50
    seed = int(sys.argv[2]) if len(sys.argv) > 2 else random.randrange(1 << 32)
    print(f"{rounds} rounds, seed {seed}", flush=True)
    with playwright() as p:
        element = Friend(p)
        display = None
        try:
            web, name = new_account("web"), new_account("display")
            element.login(web, web)
            make_recovery_key(element.page)
            display = Display(name, FLASH)
            Test(element, display, random.Random(seed)).run(rounds)
        except BaseException:
            element.shot("powercut-fail")
            for log in display.logs[-3:] if display else []:
                print(f"--- {log}\n{log.read_text()[-2500:]}")
            raise
        finally:
            if display:
                display.process.kill()
            element.close()


class Test:
    def __init__(self, element, display, rng):
        self.element, self.display, self.rng = element, display, rng
        # Everything that has to be there, and what the last two rounds added.
        self.texts, self.recent = [], [[], []]
        self.count = Counter()
        self.failures = []

    def run(self, rounds):
        element, display = self.element, self.display
        display.logged_in()
        self.room = element.run(CREATE, display.user)
        display.in_room(self.room)
        assert display.ask(f"join {self.room}")[0] == "ok join"
        element.until("our device", lambda: element.run(
            "([user, room]) => mxMatrixClientPeg.get().getRoom(room).getMember(user)"
            "?.membership === 'join'", [display.user, self.room]))
        self.expect(["Anfang"])
        element.run(SEND, [self.room, ["Anfang"]])
        display.reads(self.room, ["Anfang"])
        self.keys = element.device_keys(display)

        for number in range(1, rounds + 1):
            start = time.time()
            what = self.round(number)
            print(f"{number:3}: {what}, checked after {time.time() - start:.1f} s", flush=True)
        self.everything()
        print(f"{rounds} rounds: ok. {len(self.texts)} messages, "
              f"{', '.join(f'{k}: {v}' for k, v in sorted(self.count.items()))}, "
              f"the store moved {flash_log(display.flash)[1] - 1} times")

    def expect(self, texts):
        self.texts += texts
        self.recent[-1] += texts

    def round(self, number):
        element, display, rng, room = self.element, self.display, self.rng, self.room
        self.recent = [self.recent[-1], []]
        kind = rng.choice(["start", "send", "receive", "both", "both", "both", "idle"])
        ours = [f"d{number}.{i}" for i in range(rng.randint(1, 4))]
        theirs = [f"e{number}.{i}" for i in range(rng.randint(1, 4))]
        later = [f"l{number}.{i}" for i in range(rng.randint(0, 3))]
        discard, delay = rng.random() < 0.3, rng.uniform(0, 0.8)
        # Two of three cuts wait for the store to write something, and hit it there.
        pages = rng.choice([0, 0, 1, 2, 3, 5])
        if kind in ("send", "idle"):
            theirs = []
        if kind in ("start", "receive", "idle"):
            ours = []

        if discard:
            element.run(DISCARD, room)
        if kind == "start":
            display.cut()
        element.run(START_SENDING, [room, theirs])
        if kind == "start":
            display.on()
        for text in ours:
            display.tell(f"send {room} {text}")
        time.sleep(delay)
        in_write = pages > 0 and wait_for_writes(display.flash, pages)
        display.cut()
        self.count["cuts"] += 1
        entries, _, unfinished = flash_log(display.flash)
        self.count["torn records"] += unfinished

        element.run("() => window.p4mSending")
        element.run(SEND, [room, later])
        self.expect(theirs + later)
        # The client says so as soon as a text is in its store. After a cut in between
        # the text is there as well.
        log = display.log.read_text()
        accepted = re.findall(r"^accepted (d\S+)$", log, re.M)
        accepted = [text for text in accepted if text in ours]
        kept = [t for t in ours if any(t.encode() in v for v in entries.values())]
        taken = [t for t in ours if t in accepted or t in kept]
        self.count["accepted"] += len(accepted)
        self.count["cut before the client read them"] += len(ours) - len(taken)

        display.on()
        display.logged_in()
        display.in_room(room)
        messages = display.messages(room)
        unsent = [body for _, body, state in messages if state == "Failed"]
        if unsent:
            self.count["sent again"] += len(unsent)
            answer, _ = display.ask(f"retry {room}")
            assert answer == "ok retry", answer
        element.page.wait_for_timeout(300)
        there = [m["body"] for m in element.timeline(room)]
        lost = [t for t in taken if t not in there and t not in unsent]
        lost = [t for t in lost if not element_gets(element, room, t)]
        self.count["lost"] += len(lost)
        assert not lost, (lost, accepted, kept)
        self.expect(taken)

        recent = self.recent[0] + self.recent[1]
        display.reads(room, recent)
        for text in recent:
            message = element.reads(room, text)
            assert not message["broken"], message
        self.no_doubles()
        assert element.device_keys(display) == self.keys, "other device keys"
        return (f"{kind}, {len(accepted)} of {len(ours)} accepted, {len(theirs)}+{len(later)} "
                f"from Element, cut after {delay:.2f} s"
                f"{f' at write {pages}' if in_write else ''}"
                f"{', torn record' if unfinished else ''}, again {unsent}")

    def no_doubles(self):
        there = self.element.timeline(self.room)
        counts = Counter(m["body"] for m in there)
        assert not any(m["broken"] for m in there), [m for m in there if m["broken"]]
        assert max(counts.values()) == 1, counts.most_common(3)

    def everything(self):
        """The whole chat, on both sides and after one more start."""
        self.display.cut()
        self.display.on()
        self.display.logged_in()
        self.display.in_room(self.room)
        messages = self.display.reads(self.room, self.texts, 120)
        self.no_doubles()
        assert sorted(b for _, b, _ in messages) == sorted(self.texts)
        assert sorted(m["body"] for m in self.element.timeline(self.room)) == sorted(self.texts)


def wait_for_writes(flash, pages):
    """Until the file has changed this often. False if nothing is written for long."""
    end = time.time() + 1
    last = flash.stat().st_mtime_ns
    while pages and time.time() < end:
        now = flash.stat().st_mtime_ns
        pages -= now != last
        last = now
    return pages == 0


def element_gets(element, room, text):
    try:
        element.reads(room, text, 3)
    except TimeoutError:
        return False
    return True


if __name__ == "__main__":
    main()
