#!/usr/bin/env python3
"""Calls between the board and Element Web. Reserve the board first (tools/board.sh). It
runs a test build and is logged in to the test server.

  test_board.py <ip> long [minutes [element|board]]
                                       a call from each side or one, with measurements
  test_board.py <ip> faults            what can go wrong
  test_board.py <ip> redraw            a call while the whole screen changes all the time

The board says a tone instead of what its microphones hear, except in one short part of
the long calls. The speaker is at 20 %, only until the next restart of the board.
"""
import sys
import time
from pathlib import Path

from calls import Caller
from element import new_account, playwright
from test_media import RECEIVED

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "tools"))
from remote import Board  # noqa: E402

PITCH = 660
SPEAKER = 20
# So much of a beep is its lowest tone, a little less when the sound is stretched.
BEEPS = 0.6
ACCEPT, DECLINE, HANG_UP = (640, 582), (370, 582), (640, 630)
SHRINK, BADGE = (50, 46), (180, 38)
COMPOSER, BACKSPACE = (800, 680), (1187, 600)

# Round trip in ms, and how long the browser holds our sound back.
DELAY = """
async () => {
  const found = {};
  for (const connection of window.p4mConnections || []) {
    if (connection.connectionState === 'closed') continue;
    for (const s of (await connection.getStats()).values()) {
      if (s.type === 'candidate-pair' && s.nominated && s.currentRoundTripTime !== undefined)
        found.trip = Math.round(s.currentRoundTripTime * 1000);
      if (s.type === 'inbound-rtp' && s.kind === 'audio' && s.jitterBufferEmittedCount) {
        found.buffer = Math.round(1000 * s.jitterBufferDelay / s.jitterBufferEmittedCount);
        found.lost = s.packetsLost;
        found.jitter = Math.round(s.jitter * 1000);
      }
    }
  }
  return found;
}
"""


# Times in ms from Element's beep leaving to the same beep coming back.
ECHO = """
async (seconds) => {
  const context = window.p4mContext ||= new AudioContext();
  await context.resume();
  const ear = (track) => {
    const node = context.createAnalyser();
    node.fftSize = 256;
    context.createMediaStreamSource(new MediaStream([track])).connect(node);
    return {node, loud: true, data: new Float32Array(256), times: []};
  };
  let sent, back;
  for (const connection of window.p4mConnections || []) {
    if (connection.connectionState === 'closed') continue;
    for (const {track} of connection.getSenders())
      if (track?.kind === 'audio') sent ||= ear(track);
    for (const {track} of connection.getReceivers())
      if (track?.kind === 'audio' && track.readyState === 'live') back ||= ear(track);
  }
  const end = performance.now() + seconds * 1000;
  while (performance.now() < end) {
    for (const e of [sent, back]) {
      e.node.getFloatTimeDomainData(e.data);
      const loud = Math.max(...e.data) > 0.05;
      if (loud && !e.loud && performance.now() - (e.last || 0) > 300) e.times.push(performance.now());
      if (loud) e.last = performance.now();
      e.loud = loud;
    }
    await new Promise((done) => setTimeout(done, 2));
  }
  return sent.times.map((t) => back.times.find((b) => b > t) - t).filter((d) => d < 900)
    .map(Math.round);
}
"""


class Display:
    """The board, by the commands of src/remote/calls.rs."""

    def __init__(self, ip):
        self.ip = ip
        self.board = Board(ip)

    def again(self):
        """A new connection, after the old one was lost."""
        self.board.s.close()
        self.board = Board(self.ip)

    def call(self, line):
        self.board.send("call " + line)
        head = b""
        while not head.endswith(b"\n"):
            head += self.board.receive(1)
        return self.board.receive(int(head)).decode().strip()

    def tap(self, place):
        self.board.tap(*place)

    def phase(self):
        return self.call("state").split(" ", 1)[1]

    def hears(self):
        """Loudness of the loudspeaker's sound in dB, and whether it is Element's beep."""
        level, share, _ = self.call("hear").split()
        return float(level), float(share)


def main():
    display = Display(sys.argv[1])
    what = sys.argv[2]
    user = display.call("state").split()[0]
    assert user.endswith(":p4m.test"), f"not on the test server: {user}"
    display.call(f"volume {SPEAKER}")
    display.call(f"tone {PITCH}")
    with playwright() as p:
        anna = Caller(p, "anna")
        try:
            name = new_account("anna")
            anna.login(name, name)
            chat = anna.start_chat(user)
            anna.until("the invitation", lambda: display.call(f"join {chat}") == "ok")
            anna.until("the board in the room", lambda: joined(anna, display, chat, user), 60)
            anna.open(chat)
            if what == "long":
                minutes = float(sys.argv[3]) if len(sys.argv) > 3 else 10
                sides = {"element": element_calls, "board": board_calls}
                for side in sys.argv[4:] or sides:
                    start = sides[side]
                    start(anna, display, chat, user)
                    long_call(anna, display, minutes)
                    end(anna, display, chat)
            elif what == "redraw":
                board_calls(anna, display, chat, user)
                redraw(anna, display)
                end(anna, display, chat)
            else:
                faults(anna, display, chat, user)
        except Exception:
            anna.shot("board-fail")
            anna.report()
            raise
        finally:
            try:
                display.call("hangup")
                display.call("tone 0")
            finally:
                anna.close()


def joined(anna, display, chat, user):
    display.call(f"join {chat}")
    return anna.js("return client.getRoom(arg[0]).getMember(arg[1])?.membership === 'join'",
                   [chat, user])


def element_calls(anna, display, chat, user):
    begin = time.time()
    anna.start_call()
    anna.until("ringing", lambda: display.phase().startswith("Incoming"))
    print(f"Element calls, the board rings after {time.time() - begin:.1f} s: ok", flush=True)
    begin = time.time()
    display.tap(ACCEPT)
    talk(anna, display, user, begin)


def board_calls(anna, display, chat, user):
    display.call(f"start {chat}")
    begin = time.time()
    anna.accept()
    talk(anna, display, user, begin)


def ours(anna):
    """Our tone in Element."""
    found = anna.call_frame.evaluate(RECEIVED)
    return next((s for s in found if s["kind"] == "audio" and s["energy"]
                 and abs(s["pitch"] - PITCH) < 10), None)


def beeps(display):
    level, share = display.hears()
    return level > -50 and share > BEEPS


def talk(anna, display, user, begin):
    anna.until("talking", lambda: display.phase().startswith("Talking"), 40)
    anna.until("Element's beeps on the board", lambda: beeps(display), 40)
    anna.until("our tone in Element", lambda: ours(anna), 40)
    print(f"both hear each other {time.time() - begin:.1f} s after accepting: ok", flush=True)


def long_call(anna, display, minutes):
    display.call("load")
    gaps = display.call("gaps").split(" ", 2)
    first = ours(anna)
    begin = time.time()
    silent, count, room, trips = 0, 0, None, None
    while time.time() - begin < minutes * 60:
        anna.page.wait_for_timeout(7_000)
        count += 1
        # The other half of the time the call is small and somebody types.
        if count % 6 == 3:
            display.tap(SHRINK)
        elif count % 6 == 0:
            display.tap(BADGE)
        elif count % 6 > 3:
            display.tap(COMPOSER)
            display.board.type("hallo welt")
            for _ in range(10):
                display.tap(BACKSPACE)
        heard = display.hears()
        if not (heard[0] > -50 and heard[1] > BEEPS):
            silent += 1
            print(f"{time.time() - begin:4.0f} s: no beep: {heard}")
        if count == 12:
            room = microphone(anna, display)
        if count == 14:
            display.call("loop 1")
            trips = anna.call_frame.evaluate(ECHO, 10)
            display.call("loop 0")
        if count % 6 == 1:
            now = display.call("gaps").split(" ", 2)
            print(f"{time.time() - begin:4.0f} s: gaps {int(now[0]) - int(gaps[0])} out"
                  f" {int(now[1]) - int(gaps[1])} in; {now[2]}\n"
                  f"        {display.call('load')}\n"
                  f"        {display.call('sound')}\n"
                  f"        Element: {anna.call_frame.evaluate(DELAY)}", flush=True)
    if count % 6 in (3, 4, 5):
        display.tap(BADGE)
    last = ours(anna)
    assert last, "our tone is gone"
    made_up = (last["concealed"] - first["concealed"]) / (last["samples"] - first["samples"])
    print(f"{time.time() - begin:.0f} s: Element got {last['packets'] - first['packets']} packets,"
          f" energy +{last['energy'] - first['energy']:.2f}, {made_up:.2%} made up;"
          f" no beep on the board in {silent} of {count} looks; microphone {room};"
          f" there and back in ms: {trips}", flush=True)
    assert display.phase().startswith("Talking")


def redraw(anna, display):
    """The largest changes of the screen, 1.5 per second."""
    before = display.call("gaps").split()
    for i in range(120):
        display.tap(SHRINK if i % 2 == 0 else BADGE)
        if i % 8 == 0:
            display.tap(COMPOSER)
            display.board.type("hallo")
            for _ in range(5):
                display.tap(BACKSPACE)
        anna.page.wait_for_timeout(500)
    after = display.call("gaps").split()
    print(f"120 whole screens: gaps {int(after[0]) - int(before[0])} out"
          f" {int(after[1]) - int(before[1])} in", flush=True)
    print(display.call("sound"), flush=True)


def microphone(anna, display):
    """What the microphones really hear arrives too, and nothing when they are muted. The
    numbers are not the same: WebRTC seems to count the peaks, the board the average."""
    energy = lambda: sum(s["energy"] for s in anna.call_frame.evaluate(RECEIVED))  # noqa: E731
    display.call("tone 0")
    anna.page.wait_for_timeout(3_000)
    display.call("energy")
    before = energy()
    anna.page.wait_for_timeout(20_000)
    ours, theirs = float(display.call("energy")), energy() - before
    display.call("mute 1")
    anna.page.wait_for_timeout(2_000)
    before = energy()
    anna.page.wait_for_timeout(5_000)
    muted = energy() - before
    display.call("mute 0")
    display.call(f"tone {PITCH}")
    anna.page.wait_for_timeout(1_000)
    return f"energy in 20 s: {ours:.3g} here, {theirs:.3g} in Element; muted {muted:.3g} in 5 s"


def end(anna, display, chat):
    display.tap(HANG_UP)
    over(anna, display, chat)


def over(anna, display, chat):
    anna.until("end in Element", lambda: not anna.in_call(), 40)
    anna.until("end on the board", lambda: display.phase().startswith(("None", "Over")), 60)
    anna.until("empty call", lambda: not anna.members(chat), 40)
    print("the call is over on both sides: ok", flush=True)


def faults(anna, display, chat, user):
    anna.start_call()
    anna.until("ringing", lambda: display.phase().startswith("Incoming"))
    display.tap(DECLINE)
    over(anna, display, chat)
    print("--- we declined: ok", flush=True)

    display.call(f"start {chat}")
    anna.decline()
    anna.until("being declined", lambda: "Declined" in display.phase())
    over(anna, display, chat)
    print("--- Element declined: ok", flush=True)

    for wait in (0, 300, 1000, 2000):
        display.call(f"start {chat}")
        anna.page.wait_for_timeout(wait)
        display.tap(HANG_UP)
        anna.until("free screen", lambda: display.phase().startswith("None"), 2)
        anna.page.wait_for_timeout(3_000)
        over(anna, display, chat)
    print("--- hung up while it connects: ok", flush=True)

    anna.start_call()
    display.call(f"start {chat}")
    talk(anna, display, user, time.time())
    end(anna, display, chat)
    print("--- both called at once: ok", flush=True)

    element_calls(anna, display, chat, user)
    # The answer is lost with the WiFi.
    display.board.send("call offline 10")
    begin = time.time()
    anna.page.wait_for_timeout(12_000)
    reconnect(anna, display)
    anna.until("talking again", lambda: display.phase().startswith("Talking"), 60)
    anna.until("Element's beeps again", lambda: beeps(display), 60)
    before = ours(anna)["packets"]
    anna.until("our tone again", lambda: (ours(anna) or {}).get("packets", 0) > before + 50, 60)
    print(f"--- without WiFi for 10 s, sound both ways {time.time() - begin:.0f} s after the"
          " beginning: ok", flush=True)

    # The page is gone without a goodbye; its server side notices later.
    anna.context.set_offline(True)
    begin = time.time()
    anna.page.goto("about:blank")
    anna.until("the end", lambda: "Over" in display.phase() or "None" in display.phase(), 90)
    print(f"--- Element disappeared, the board ends the call after {time.time() - begin:.0f} s: ok",
          flush=True)


def reconnect(anna, display):
    end_time = time.time() + 60
    while True:
        try:
            return display.again()
        except OSError:
            if time.time() > end_time:
                raise
            anna.page.wait_for_timeout(500)


if __name__ == "__main__":
    main()
