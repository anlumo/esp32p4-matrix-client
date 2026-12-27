#!/usr/bin/env python3
"""The sleep of the board, with Element Web as the other side. Reserve the board first
(tools/board.sh). It runs a test build, is logged in to the test server, and
tools/console.py records its console into <log> meanwhile.

  test_board_sleep.py <ip> <log> press [count]     to sleep and back, the same picture after
  test_board_sleep.py <ip> <log> touch [count]     a touch wakes it and presses nothing. There
                                                   is no finger, but the controller really
                                                   reports, see src/board/touch.rs
  test_board_sleep.py <ip> <log> pin [ms ...]      the PC pulls the pin of the button through
                                                   the serial port, awake and asleep
  test_board_sleep.py <ip> <log> wake [count]      how long a message and a call need
  test_board_sleep.py <ip> <log> load [seconds]    how busy it is, awake and asleep
  test_board_sleep.py <ip> <log> long [minutes]    asleep without a break, then a message
                                                   and a call

Times are from the moment Element sends to the line in the log about the first picture.
"""
import fcntl
import os
import re
import statistics
import struct
import sys
import termios
import threading
import time

from calls import Caller
from element import SHOTS, new_account, playwright
from test_board import DECLINE, Display, joined

FIRST_CHAT = (200, 110)
WRITE = "await client.sendMessage(arg[0], {msgtype: 'm.text', body: arg[1]})"
# When the server got the last event that rings, in ms since 1970.
RANG = """
    const events = client.getRoom(arg).getLiveTimeline().getEvents();
    return events.filter((e) => e.getType().includes('rtc.notification')).at(-1).getTs();"""
AWAKE, ASLEEP = "awake, first picture after", "asleep after"


class Log:
    """The lines of the console and when they came."""

    def __init__(self, path):
        self.file = open(path, errors="replace")
        self.file.seek(0, 2)
        self.lines = []
        threading.Thread(target=self.follow, daemon=True).start()

    def follow(self):
        rest = ""
        while True:
            rest += self.file.read()
            *lines, rest = rest.split("\n")
            self.lines += [(time.time(), line) for line in lines]
            time.sleep(0.005)

    def wait(self, text, since, seconds=30, pause=time.sleep):
        end = time.time() + seconds
        while time.time() < end:
            for at, line in self.lines[since:]:
                if text in line:
                    return at, line
            pause(0.02)
        raise TimeoutError(f"no {text!r} in the log")


def main():
    display, log = Display(sys.argv[1]), Log(sys.argv[2])
    what = sys.argv[3]
    number = int(sys.argv[4]) if len(sys.argv) > 4 else None
    user = display.call("state").split()[0]
    assert user.endswith(":p4m.test"), f"not on the test server: {user}"
    SHOTS.mkdir(parents=True, exist_ok=True)
    if what == "press":
        return press(display, log, number or 20)
    if what == "touch":
        return touch(display, log, number or 10)
    if what == "pin":
        return pin(display, log, [int(ms) for ms in sys.argv[4:]] or [15, 60, 100, 300, 1000, 3000])
    if what == "load":
        return load(display, log, number or 60)
    with playwright() as p:
        anna = Caller(p, "anna")
        try:
            name = new_account("anna")
            anna.login(name, name)
            chat = anna.start_chat(user)
            anna.until("the board in the room", lambda: joined(anna, display, chat, user), 60)
            anna.open(chat)
            anna.js(WRITE, [chat, "Hallo!"])
            anna.page.wait_for_timeout(5_000)
            display.tap(FIRST_CHAT)
            anna.page.wait_for_timeout(2_000)
            if what == "wake":
                wake(anna, display, log, chat, number or 20)
            else:
                long(anna, display, log, chat, number or 120)
        except Exception:
            anna.shot("sleep-fail")
            anna.report()
            raise
        finally:
            anna.close()


def button(display, log, expected):
    """Press it and return the milliseconds that the board has measured."""
    since = len(log.lines)
    display.board.send("button")
    _, line = log.wait(expected, since)
    return milliseconds(line)


def milliseconds(line):
    number, unit = re.search(r"after ([\d.]+)(ms|s)", line).groups()
    return float(number) * (1000 if unit == "s" else 1)


def summary(times):
    times = sorted(times)
    print("       ", *(f"{t:.0f}" for t in times))
    return (f"{statistics.median(times):.0f} ms in the middle, {times[0]:.0f} to {times[-1]:.0f}"
            f" ({len(times)} times)")


def press(display, log, count):
    before, dark, after = (SHOTS / f"board-sleep-{n}.png" for n in ("before", "dark", "after"))
    display.board.shot(before)
    down, up = [], []
    for i in range(count):
        down.append(button(display, log, ASLEEP))
        time.sleep(0.5 if i % 2 else 3)
        if i == 0:
            display.board.shot(dark)
        up.append(button(display, log, AWAKE))
        time.sleep(1)
        display.board.shot(after)
        if before.read_bytes() != after.read_bytes():
            print(f"round {i}: another picture, look at {after}")
            before.write_bytes(after.read_bytes())
    print("asleep after", summary(down))
    print("first picture after", summary(up))
    print(display.call("gaps"))


def touch(display, log, count):
    before, after = (SHOTS / f"board-touch-{n}.png" for n in ("before", "after"))
    display.board.shot(before)
    pictures, naps = [], 0
    for i in range(count):
        button(display, log, ASLEEP)
        since = len(log.lines)
        # The button for the menu, at different moments of a nap.
        time.sleep(1 + i * 0.37 % 2)
        display.board.send("finger 360 38")
        _, line = log.wait(AWAKE, since)
        lines = [line for _, line in log.lines[since:]]
        assert any("a touch ends the sleep" in x for x in lines), lines
        naps += any("ended early" in x for x in lines)
        pictures.append(milliseconds(line))
        time.sleep(1)
        display.board.shot(after)
        assert before.read_bytes() == after.read_bytes(), f"round {i}: look at {after}"
    print("first picture after", summary(pictures))
    print(f"{naps} of {count} in the middle of a nap")
    # Awake, the same is a tap: it opens the menu.
    display.board.send("finger 360 38")
    time.sleep(6)
    display.board.shot(after)
    assert before.read_bytes() != after.read_bytes(), "not a tap"
    print(display.call("gaps"))


def pull(ms):
    """Hold the button for so long. The recorder has the port already, so the board does not
    restart. Opening sets both lines, which pulls no pin; DTR alone pulls that of the button,
    RTS alone the reset."""
    port = os.open(os.environ.get("PORT", "/dev/ttyACM0"), os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
    dtr, rts = (struct.pack("I", line) for line in (termios.TIOCM_DTR, termios.TIOCM_RTS))
    fcntl.ioctl(port, termios.TIOCMBIC, rts)
    time.sleep(ms / 1000)
    fcntl.ioctl(port, termios.TIOCMBIC, dtr)
    os.close(port)


def pin(display, log, times):
    asleep = False
    for ms in times * 2 + [100, 100]:
        # At different moments of a nap.
        time.sleep(4.3)
        since = len(log.lines)
        pull(ms)
        try:
            _, line = log.wait(AWAKE if asleep else ASLEEP, since, 4)
            asleep = not asleep
            print(f"{ms} ms: {line.split(': ', 1)[1]}", flush=True)
        except TimeoutError:
            print(f"{ms} ms: nothing, {'asleep' if asleep else 'awake'}", flush=True)
    if asleep:
        button(display, log, AWAKE)


def load(display, log, seconds):
    for expected in (None, ASLEEP):
        if expected:
            button(display, log, expected)
        time.sleep(5)
        display.call("load")
        time.sleep(seconds)
        print("asleep:" if expected else "awake: ", display.call("load"), flush=True)
        print("        ", display.call("power"), flush=True)
    button(display, log, AWAKE)


def sleep_for(anna, display, log, seconds):
    button(display, log, ASLEEP)
    anna.page.wait_for_timeout(seconds * 1000)


def message(anna, log, chat, text):
    since, start = len(log.lines), time.time()
    anna.js(WRITE, [chat, text])
    at, line = log.wait(AWAKE, since, 60)
    return (at - start) * 1000, milliseconds(line)


def call(anna, display, log, chat):
    since, start = len(log.lines), time.time()
    anna.start_call()
    at, line = log.wait(AWAKE, since, 40, lambda s: anna.page.wait_for_timeout(s * 1000))
    # Element needs a second or two before it calls.
    rang = anna.js(RANG, chat) / 1000
    assert display.phase().startswith("Incoming")
    # Right after waking up a touch does not count.
    time.sleep(0.5)
    display.tap(DECLINE)
    anna.until("end in Element", lambda: not anna.in_call(), 40)
    return (at - start) * 1000, (at - rang) * 1000


def wake(anna, display, log, chat, count):
    texts, calls = [], []
    for i in range(count):
        # At different moments of the long poll.
        sleep_for(anna, display, log, 3 + i * 7 % 30)
        texts.append(message(anna, log, chat, f"Nachricht {i}")[0])
        anna.page.wait_for_timeout(2_000)
    print("a message, until the first picture:", summary(texts), flush=True)
    for i in range(count):
        sleep_for(anna, display, log, 3 + i * 7 % 30)
        calls.append(call(anna, display, log, chat))
        anna.page.wait_for_timeout(5_000)
    print("a call, from the click in Element:", summary([c[0] for c in calls]))
    print("        from the server getting it:", summary([c[1] for c in calls]), flush=True)


def long(anna, display, log, chat, minutes):
    print(display.call("gaps"), display.call("power"), sep="\n", flush=True)
    begin, first = time.time(), len(log.lines)
    display.call("load")
    button(display, log, ASLEEP)
    while time.time() < begin + minutes * 60:
        anna.page.wait_for_timeout(10_000)
        woken = [line for _, line in log.lines[first:] if AWAKE in line]
        assert not woken, f"{woken} after {time.time() - begin:.0f} s"
    print(f"{(time.time() - begin) / 60:.0f} minutes asleep", flush=True)
    print(f"a message after {message(anna, log, chat, 'Guten Morgen')[0]:.0f} ms", flush=True)
    print(display.call("load"), display.call("gaps"), display.call("power"), sep="\n")
    display.board.shot(SHOTS / "board-sleep-morning.png")
    sleep_for(anna, display, log, 10)
    print(f"a call after {call(anna, display, log, chat)[1]:.0f} ms", flush=True)
    words = ("free memory", "connect", "WiFi", "sync:", "stack", "rror")
    lines = [line for _, line in log.lines[first:] if any(w in line for w in words)]
    print(*lines[:3], "...", *[x for x in lines if "free memory" not in x], *lines[-3:], sep="\n")


if __name__ == "__main__":
    main()
