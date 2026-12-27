#!/usr/bin/env python3
"""Video calls between the board and Element Web. Reserve the board first (tools/board.sh).
It runs a test build and is logged in to the test server.

  test_video.py <ip> long [minutes [element|board]]
                                   a call from each side or one, with measurements
  test_video.py <ip> keyboard [minutes [closed|open|small|typing]]
                                   the same with the on-screen keyboard closed, open when the
                                   call comes, and with a small call without and with typing
  test_video.py <ip> faults        what can go wrong
  test_video.py <ip> many [count]  one call after the other, and the memory
  test_video.py <ip> group         three people, one of them speaks
  test_video.py <ip> upright       shows the ROOM for some seconds: compares what Element
                                   gets with the preview, only by numbers

Everywhere else the camera shows the coloured bars of the sensor. The board says a tone
instead of what its microphones hear. The speaker is at 20 % until the next restart.
"""
import math
import os
import struct
import sys
import tempfile
import time
import wave

from calls import Caller
from element import new_account, playwright
from test_board import (BACKSPACE, COMPOSER, ECHO, PITCH, SPEAKER, Display, beeps, joined, ours,
                        over, reconnect)

ACCEPT, ACCEPT_VIDEO = (640, 582), (910, 582)
CAMERA, HANG_UP = (350, 630), (640, 630)
SHRINK, BADGE = (1006, 46), (180, 38)
FIRST_ROOM = (200, 118)
PREVIEW = (1030, 92, 1030 + 180, 92 + 320)
SIZE = (352, 640)

# Both directions as the browser sees them.
VIDEO = """
async () => {
  const found = {in: null, out: []};
  for (const connection of window.p4mConnections || []) {
    if (connection.connectionState === 'closed') continue;
    for (const s of (await connection.getStats()).values()) {
      if (s.type === 'inbound-rtp' && s.kind === 'video' && s.frameWidth === 352)
        found.in = {time: s.timestamp, decoded: s.framesDecoded, packets: s.packetsReceived,
                    lost: s.packetsLost, bytes: s.bytesReceived, freezes: s.freezeCount,
                    frozen: s.totalFreezesDuration, keys: s.keyFramesDecoded, plis: s.pliCount,
                    nacks: s.nackCount, width: s.frameWidth, height: s.frameHeight,
                    buffer: Math.round(1000 * s.jitterBufferDelay / s.jitterBufferEmittedCount)};
      if (s.type === 'outbound-rtp' && s.kind === 'video')
        found.out.push({time: s.timestamp, width: s.frameWidth, encoded: s.framesEncoded,
                        bytes: s.bytesSent, plis: s.pliCount, codec: s.codecId});
      if (s.type === 'candidate-pair' && s.nominated && s.currentRoundTripTime !== undefined)
        found.trip = Math.round(s.currentRoundTripTime * 1000);
    }
  }
  return found;
}
"""

# Our picture in Element, as brightness, a quarter as large.
PICTURE = """
() => {
  for (const video of document.querySelectorAll('video')) {
    if (video.videoWidth !== 352 || video.videoHeight !== 640) continue;
    const canvas = document.createElement('canvas');
    [canvas.width, canvas.height] = [88, 160];
    const context = canvas.getContext('2d');
    context.drawImage(video, 0, 0, 88, 160);
    const {data} = context.getImageData(0, 0, 88, 160);
    const mirrored = new DOMMatrix(getComputedStyle(video).transform).a < 0;
    const grey = [];
    for (let i = 0; i < data.length; i += 4)
      grey.push(0.299 * data[i] + 0.587 * data[i + 1] + 0.114 * data[i + 2]);
    return {grey, mirrored};
  }
  return null;
}
"""



def speech(path):
    """Something like speech that goes on. The beeps of the made-up microphone are too short
    to count as somebody who speaks."""
    rate, phase, samples = 48000, 0.0, []
    for i in range(rate * 8):
        t = i / rate
        phase += (130 + 30 * math.sin(2.3 * t) + 12 * math.sin(7.1 * t)) / rate
        voice = sum(math.sin(2 * math.pi * k * phase) / k for k in range(1, 16))
        syllables = 0.35 + 0.65 * abs(math.sin(math.pi * 2.2 * t))
        samples.append(int(7000 * syllables * voice / 1.9))
    with wave.open(path, "wb") as file:
        file.setparams((1, 2, rate, 0, "NONE", None))
        file.writeframes(struct.pack(f"<{len(samples)}h", *samples))
    return f"--use-file-for-fake-audio-capture={path}"


def main():
    display, what = Display(sys.argv[1]), sys.argv[2]
    user = display.call("state").split()[0]
    assert user.endswith(":p4m.test"), f"not on the test server: {user}"
    display.call(f"volume {SPEAKER}")
    display.call(f"tone {PITCH}")
    display.call("room 0")
    with playwright() as p:
        sound = [speech(os.path.join(tempfile.gettempdir(), "p4m-speech.wav"))] if what == "group" else []
        anna = Caller(p, "anna", *sound)
        callers = [anna]
        try:
            name = new_account("anna")
            anna.login(name, name)
            if what == "group":
                callers.append(Caller(p, "ben", *sound))
                return group(anna, callers[1], display, user)
            chat = anna.start_chat(user)
            anna.until("the board in the room", lambda: joined(anna, display, chat, user), 60)
            anna.open(chat)
            if what == "long":
                minutes = float(sys.argv[3]) if len(sys.argv) > 3 else 10
                sides = {"element": element_calls, "board": board_calls}
                for side in sys.argv[4:] or sides:
                    sides[side](anna, display, chat, user)
                    long_call(anna, display, minutes)
                    end(anna, display, chat)
            elif what == "keyboard":
                minutes = float(sys.argv[3]) if len(sys.argv) > 3 else 1
                for case in sys.argv[4:] or ("closed", "open", "small", "typing"):
                    keyboard(anna, display, chat, user, minutes, case)
            else:
                {"faults": faults, "many": many, "upright": upright}[what](
                    anna, display, chat, user)
        except Exception:
            for caller in callers:
                caller.shot(f"video-fail-{caller.name}")
                caller.report()
            raise
        finally:
            try:
                display.call("hangup")
                display.call("tone 0")
                display.call("room 0")
            finally:
                for caller in callers:
                    caller.close()


def element_calls(anna, display, chat, user):
    before = pictures(display)
    anna.start_call("Video")
    anna.until("ringing", lambda: display.phase().startswith("Incoming"))
    anna.page.wait_for_timeout(1_000)
    assert display.call("videos") == "Off None", display.call("videos")
    assert pictures(display) == before
    begin = time.time()
    display.tap(ACCEPT_VIDEO)
    talk(anna, display, begin)


def board_calls(anna, display, chat, user):
    display.call(f"video {chat}")
    assert display.call("videos").startswith("Later"), display.call("videos")
    begin = time.time()
    anna.accept()
    talk(anna, display, begin)


def pictures(display):
    """Pictures of the others that got onto the glass so far."""
    return int(display.call("pictures").split()[0])


def video(caller):
    return caller.call_frame.evaluate(VIDEO)


def they_see(caller, seconds=40):
    """Our video moves in Element."""
    first = caller.until("our video", lambda: video(caller)["in"], seconds)
    caller.until("our video moving",
                 lambda: (video(caller)["in"] or first)["decoded"] > first["decoded"] + 10, seconds)


def we_see(caller, display, seconds=40):
    before = pictures(display)
    caller.until("Element's video", lambda: pictures(display) > before + 10, seconds)


def talk(anna, display, begin):
    anna.until("talking", lambda: display.phase().startswith("Talking"), 40)
    we_see(anna, display)
    print(f"Element's video on the glass {time.time() - begin:.1f} s after accepting", flush=True)
    they_see(anna)
    print(f"our video in Element {time.time() - begin:.1f} s after accepting", flush=True)
    anna.until("Element's beeps on the board", lambda: beeps(display), 40)
    anna.until("our tone in Element", lambda: ours(anna), 40)
    print("sound and video in both directions: ok", flush=True)


def smallest(found):
    layers = [layer for layer in found["out"] if layer["width"]]
    return min(layers, key=lambda layer: layer["width"], default=None)


def keyboard(anna, display, chat, user, minutes, case):
    """Screenshots at the end of the small calls and after each one, to compare the text."""
    print(f"--- keyboard: {case}", flush=True)
    shot = os.path.join(tempfile.gettempdir(), "p4m-keyboard-" + case)
    display.tap(FIRST_ROOM)
    if case == "open":
        display.tap(COMPOSER)
        display.board.type("hallo")
        anna.page.wait_for_timeout(1_000)
        display.board.shot(shot + "-before.png")

    def types():
        until = time.time() + 30
        while time.time() < until:
            display.board.type("hallo")
            for _ in range(5):
                display.tap(BACKSPACE)
            anna.page.wait_for_timeout(300)

    element_calls(anna, display, chat, user)
    small = case in ("small", "typing")
    if small:
        display.tap(SHRINK)
        anna.page.wait_for_timeout(1_000)
    if case == "typing":
        display.tap(COMPOSER)
    long_call(anna, display, minutes, types if case == "typing" else None)
    if small:
        display.board.shot(shot + ".png")
        display.tap(BADGE)
        anna.page.wait_for_timeout(1_000)
    end(anna, display, chat)
    anna.page.wait_for_timeout(1_000)
    display.board.shot(shot + "-after.png")


def long_call(anna, display, minutes, meanwhile=None):
    display.call("load")
    gaps = display.call("gaps").split(" ", 2)
    begin, sound = time.time(), ours(anna)
    first, count, trips = video(anna), 0, None
    start = (time.time(), pictures(display))
    last, shown = first, start
    while time.time() - begin < minutes * 60:
        meanwhile() if meanwhile else anna.page.wait_for_timeout(30_000)
        count += 1
        now, seen = video(anna), (time.time(), pictures(display))
        a, b = last["in"], now["in"]
        seconds = (b["time"] - a["time"]) / 1000
        low, before = smallest(now), smallest(last)
        # Element sends nothing while the call is small here.
        sent = (low["encoded"] - before["encoded"]) * 1000 / (low["time"] - before["time"]) \
            if low and before else 0
        state = display.call("gaps").split(" ", 2)
        print(f"{time.time() - begin:4.0f} s: others {(seen[1] - shown[1]) / (seen[0] - shown[0]):.1f}/s"
              f" on the glass of {sent:.1f} sent; ours {(b['decoded'] - a['decoded']) / seconds:.1f}/s"
              f" in Element, {(b['bytes'] - a['bytes']) * 8 / seconds / 1000:.0f} kbit/s;"
              f" gaps {int(state[0]) - int(gaps[0])} out {int(state[1]) - int(gaps[1])} in;"
              f" {state[2]}\n        {display.call('load')}\n        {display.call('pictures')}\n"
              f"        sound here: {display.call('sound')}\n"
              f"        in Element: {b}, trip {now.get('trip')} ms", flush=True)
        last, shown = now, seen
        if count == 3:
            display.call("loop 1")
            trips = anna.call_frame.evaluate(ECHO, 10)
            display.call("loop 0")
    a, b, seconds = first["in"], last["in"], (last["in"]["time"] - first["in"]["time"]) / 1000
    heard = ours(anna)
    assert heard, "our tone is gone"
    made_up = (heard["concealed"] - sound["concealed"]) / (heard["samples"] - sound["samples"])
    print(f"WHOLE CALL {time.time() - begin:.0f} s: others"
          f" {(shown[1] - start[1]) / (shown[0] - start[0]):.2f}/s on the glass, ours"
          f" {(b['decoded'] - a['decoded']) / seconds:.2f}/s in Element,"
          f" {(b['bytes'] - a['bytes']) * 8 / seconds / 1000:.0f} kbit/s,"
          f" lost {b['lost'] - a['lost']} of {b['packets'] - a['packets']} packets,"
          f" frozen {b['frozen'] - a['frozen']:.1f} s in {b['freezes'] - a['freezes']} times,"
          f" sound made up {made_up:.2%}, sound there and back in ms: {trips}", flush=True)
    assert display.phase().startswith("Talking")


def end(anna, display, chat):
    display.tap(HANG_UP)
    over(anna, display, chat)
    assert display.call("videos") in ("None", "Off None"), display.call("videos")


def faults(anna, display, chat, user):
    anna.start_call("Video")
    anna.until("ringing", lambda: display.phase().startswith("Incoming"))
    display.tap(ACCEPT)
    anna.until("talking", lambda: display.phase().startswith("Talking"), 40)
    we_see(anna, display)
    assert display.call("videos").startswith("Off")
    assert not video(anna)["in"]
    print("--- accepted without the camera: they see nothing: ok", flush=True)

    for _ in range(3):
        display.tap(CAMERA)
        they_see(anna)
        display.tap(CAMERA)
        anna.until("our camera off", lambda: display.call("videos").startswith("Off"), 5)
        there = video(anna)["in"]["decoded"]
        anna.page.wait_for_timeout(2_000)
        assert (video(anna)["in"] or {"decoded": there})["decoded"] <= there + 5
    display.tap(CAMERA)
    they_see(anna)
    print("--- our camera off and on: ok", flush=True)

    for _ in range(3):
        anna.call.get_by_test_id("incall_videomute").click()
        anna.until("the name", lambda: "picture: false" in display.call("videos"), 10)
        anna.call.get_by_test_id("incall_videomute").click()
        anna.until("the picture", lambda: "picture: true" in display.call("videos"), 10)
        we_see(anna, display)
    print("--- Element's camera off and on: ok", flush=True)

    display.tap(SHRINK)
    anna.page.wait_for_timeout(1_500)
    before = pictures(display)
    anna.page.wait_for_timeout(2_000)
    assert pictures(display) == before
    they_see(anna)
    display.tap(BADGE)
    we_see(anna, display)
    print("--- the chats on the screen and back: ok", flush=True)

    display.board.send("call offline 10")
    begin = time.time()
    anna.page.wait_for_timeout(12_000)
    reconnect(anna, display)
    anna.until("talking again", lambda: display.phase().startswith("Talking"), 60)
    we_see(anna, display, 60)
    they_see(anna, 60)
    anna.until("Element's beeps again", lambda: beeps(display), 60)
    print(f"--- without WiFi for 10 s, all again {time.time() - begin:.0f} s after the"
          " beginning: ok", flush=True)
    end(anna, display, chat)

    for wait in (0, 300, 1000, 2000, 4000):
        anna.start_call("Video")
        anna.until("ringing", lambda: display.phase().startswith("Incoming"))
        display.tap(ACCEPT_VIDEO)
        anna.until("the call", lambda: not display.phase().startswith("Incoming"), 5)
        anna.page.wait_for_timeout(wait)
        display.tap(HANG_UP)
        anna.until("free screen", lambda: display.phase().startswith("None"), 3)
        anna.page.wait_for_timeout(2_000)
        if anna.in_call() and not anna.members(chat)[1:]:
            anna.until("end in Element", lambda: not anna.in_call(), 40)
        over(anna, display, chat)
    print("--- hung up while the video starts: ok", flush=True)

    element_calls(anna, display, chat, user)
    anna.context.set_offline(True)
    begin = time.time()
    anna.page.goto("about:blank")
    anna.until("the end", lambda: "Over" in display.phase() or "None" in display.phase(), 90)
    assert "On" not in display.call("videos")
    print(f"--- Element disappeared, the camera is off after {time.time() - begin:.0f} s: ok",
          flush=True)


def many(anna, display, chat, user):
    count = int(sys.argv[3]) if len(sys.argv) > 3 else 10
    for i in range(1, count + 1):
        board_calls(anna, display, chat, user)
        display.tap(HANG_UP)
        over(anna, display, chat)
        anna.page.wait_for_timeout(4_000)
        print(f"call {i}: {display.call('gaps')}", flush=True)


def group(anna, ben, display, user):
    name = new_account("ben")
    ben.login(name, name)
    room = anna.start_group(ben.user, user)
    ben.until("invitation", lambda: ben.js("return !!client.getRoom(arg)", room))
    ben.join(room)
    anna.until("the board in the room", lambda: joined(anna, display, room, user), 60)
    for caller in (anna, ben):
        caller.open(room)
    anna.start_call("Video")
    anna.leave_lobby()
    ben.accept()
    ben.until("two in the call", lambda: len(ben.members(room)) == 2)
    display.call(f"video {room}")
    anna.until("talking", lambda: display.phase().startswith("Talking"), 40)
    they_see(anna)
    they_see(ben)
    print("both see us: ok", flush=True)
    ben.call.get_by_test_id("incall_mute").click()
    for speaks, silent in ((anna, None), (ben, anna), (anna, ben), (ben, anna)):
        if silent:
            silent.call.get_by_test_id("incall_mute").click()
            speaks.call.get_by_test_id("incall_mute").click()
        begin, name = time.time(), speaks.user[1:].split(":")[0]
        speaks.until("the one who speaks", lambda: name in display.call("videos"), 30)
        took = time.time() - begin
        we_see(speaks, display)
        print(f"{speaks.name} speaks and is shown after {took:.1f} s, moving after"
              f" {time.time() - begin:.1f} s: ok", flush=True)
    display.tap(HANG_UP)
    anna.until("our leaving", lambda: len(anna.members(room)) == 2, 40)
    print("we hang up, the others go on: ok", flush=True)


def upright(anna, display, chat, user):
    import numpy
    from PIL import Image

    display.call("room 1")
    board_calls(anna, display, chat, user)
    anna.page.wait_for_timeout(4_000)
    path = "/dev/shm/p4m-upright.png"
    results = []
    try:
        for _ in range(3):
            there = anna.call_frame.evaluate(PICTURE)
            display.board.shot(path)
            preview = Image.open(path).convert("L").crop(PREVIEW).resize((88, 156))
            theirs = numpy.array(there["grey"]).reshape(160, 88)[2:158]
            here = numpy.asarray(preview, dtype=float)
            versions = {"the same": theirs, "mirrored left to right": theirs[:, ::-1],
                        "upside down": theirs[::-1, ::-1], "mirrored top to bottom": theirs[::-1]}
            results.append({name: round(float(numpy.corrcoef(v.ravel(), here.ravel())[0, 1]), 3)
                            for name, v in versions.items()})
            print(f"the preview against Element's picture (turned by its page:"
                  f" {there['mirrored']}): {results[-1]}", flush=True)
            anna.page.wait_for_timeout(1_000)
    finally:
        if os.path.exists(path):
            os.remove(path)
    display.tap(HANG_UP)
    over(anna, display, chat)
    assert all(max(r, key=r.get) == "mirrored left to right" for r in results)
    print("Element gets the picture as it is, the preview is its mirror image: ok", flush=True)


if __name__ == "__main__":
    main()
