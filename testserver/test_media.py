#!/usr/bin/env python3
"""Our client in a call with Element Web, with sound and picture. Needs ffmpeg.

  ./up.sh
  (cd ../crates && cargo build -p p4m-client --features pc --example shell)
  test_media.py [runs]
"""
import re
import shutil
import subprocess
import sys
import time

from calls import Caller
from element import SHOTS, Shell, new_account, playwright
from test_signalling import enter, key, start

# As in crates/client/examples/calls/media.rs.
PITCH = 660
SIZE = (336, 240)
# What Chromium's made-up microphone beeps.
BEEP = 400

# What arrives from everybody: the statistics, and for sound the pitch of what comes out.
RECEIVED = """
async () => {
  const found = [];
  const ears = window.p4mEars ||= new Map();
  const context = window.p4mContext ||= new AudioContext();
  for (const connection of window.p4mConnections || []) {
    if (connection.connectionState === 'closed') continue;
    for (const {track} of connection.getReceivers()) {
      if (!track || track.readyState !== 'live') continue;
      for (const s of (await connection.getStats(track)).values()) {
        if (s.type !== 'inbound-rtp') continue;
        const one = {kind: s.kind, id: s.trackIdentifier, packets: s.packetsReceived,
                     energy: s.totalAudioEnergy || 0, samples: s.totalSamplesReceived || 0,
                     concealed: s.concealedSamples || 0, decoded: s.framesDecoded || 0,
                     dropped: s.framesDropped || 0, width: s.frameWidth, height: s.frameHeight};
        if (s.kind === 'audio') {
          let ear = ears.get(track.id);
          if (!ear) {
            ear = context.createAnalyser();
            ear.fftSize = 8192;
            context.createMediaStreamSource(new MediaStream([track])).connect(ear);
            ears.set(track.id, ear);
          }
          const levels = new Float32Array(ear.frequencyBinCount);
          ear.getFloatFrequencyData(levels);
          const top = levels.indexOf(Math.max(...levels));
          one.pitch = top * context.sampleRate / ear.fftSize;
        }
        found.push(one);
      }
    }
  }
  return found;
}
"""


def main():
    runs = int(sys.argv[1]) if len(sys.argv) > 1 else 1
    for run in range(1, runs + 1):
        begin = time.time()
        with playwright() as p:
            one_run(p)
        print(f"run {run} of {runs}: ok, {time.time() - begin:.0f} s", flush=True)


def one_run(p):
    folder = SHOTS / "media"
    shutil.rmtree(folder, ignore_errors=True)
    folder.mkdir(parents=True)
    make_video(folder / "send.h264")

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
        group = anna.start_group(ben.user, display)
        ben.until("invitation", lambda: ben.js("return !!client.getRoom(arg)", group))
        ben.join(group)
        enter(shell, group)
        for caller in (anna, ben):
            caller.open(group)
        anna.until("all three", lambda: anna.js(
            "return client.getRoom(arg).getJoinedMemberCount()", group) == 3)

        anna.start_call("Video")
        anna.leave_lobby()
        ben.accept()
        ben.until("two in the call", lambda: len(ben.members(group)) == 2)
        shell.tell(f"call {group}")
        shell.expect("in the call")
        shell.tell(f"media {folder}")
        shell.expect("ok media")
        for caller in (anna, ben):
            caller.until("us on the screen", lambda: caller.shows(display))
            they_hear_and_see(caller)
        sounds, videos = tracks(shell, 2)
        we_hear(shell, sounds)
        we_see(shell, videos, folder)
        anna.shot("media-in-call")

        ours = key(shell, "own")
        before = len(shell.log.read_text())
        ben.hang_up()
        anna.until("the leaving", lambda: len(anna.members(group)) == 2)
        wait_for(shell, before, r"^own key (\d+) of", 1)
        # Element Call uses its new key some seconds after sending it.
        new = wait_for(shell, before, r"^p4m_livekit::session: (\S+) uses key Some\((\d+)\)$", 2)
        assert key(shell, "own") != ours
        anna.until("our new key", lambda: key(shell, "own") in anna.key_hashes())
        there = {track for track, _ in new}
        print(f"somebody left, Element's sound and picture use key {new[-1][1]}: ok")
        assert there & set(sounds) and there & set(videos), (new, sounds, videos)
        they_hear_and_see(anna)
        we_hear(shell, [t for t in sounds if t in there])
        we_see(shell, [t for t in videos if t in there], folder)

        shell.tell("hangup")
        shell.expect("ok hangup")
        anna.until("our leaving", lambda: not anna.shows(display))
        wait_for(shell, before, r"^media ended: Left$", 1)
        print("we hang up: ok")
    except Exception:
        for caller in (anna, ben):
            caller.shot(f"media-fail-{caller.name}")
            caller.report()
            try:
                print(caller.call_frame.evaluate(RECEIVED))
            except Exception as e:  # noqa: BLE001 - only more information
                print(repr(e))
        for shell in shells:
            print(shell.log.read_text()[-5000:])
        raise
    finally:
        for shell in shells:
            shell.process.kill()
        anna.close()
        ben.close()


def make_video(path):
    """Like the encoder of the display: baseline, one slice, no delay."""
    size = "x".join(map(str, SIZE))
    subprocess.run(
        ["ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i", f"testsrc=size={size}:rate=15",
         "-t", "10", "-pix_fmt", "yuv420p", "-c:v", "libx264", "-profile:v", "baseline",
         "-preset", "veryfast", "-tune", "zerolatency", "-g", "150", "-b:v", "300k",
         "-x264-params", "aud=1:sliced-threads=0:threads=1", "-f", "h264", path], check=True)
    start = b"\0\0\0\1"
    units = path.read_bytes().split(start)
    changed = [short_settings(u) if u[:1] and u[0] & 0x1f == 7 else u for u in units]
    assert changed != units
    path.write_bytes(start.join(changed))


def short_settings(unit):
    """The settings (SPS) without the additional information (VUI), as simple encoders
    write them. Browsers want it, so our client has to add it."""
    bits = "".join(f"{byte:08b}" for byte in unit.replace(b"\0\0\3", b"\0\0"))
    at = 32

    def number():
        nonlocal at
        zeros = bits.index("1", at) - at
        at += 2 * zeros + 1
        return int(bits[at - zeros - 1:at], 2) - 1

    number(), number()
    order = number()
    assert order in (0, 2), order
    if order == 0:
        number()
    number()
    at += 1
    number(), number()
    # Whole pictures, prediction, and no part cut off.
    assert bits[at] == "1" and bits[at + 2:at + 4] == "01", bits[at:at + 4]
    bits = bits[:at + 3] + "01"
    bits += "0" * (-len(bits) % 8)
    return bytes(int(bits[i:i + 8], 2) for i in range(0, len(bits), 8))


def wait_for(shell, since, pattern, count, seconds=40):
    """What the shell has printed after `since`, once there is enough of it."""
    end = time.time() + seconds
    while time.time() < end:
        found = re.findall(pattern, shell.log.read_text()[since:], re.M)
        if len(found) >= count:
            return found
        shell.pause(0.2)
    raise TimeoutError(f"not {count} times {pattern}")


def tracks(shell, people):
    """The IDs of what we get: sounds and videos."""
    pattern = r"^track (\S+) of .* kind: {},"
    return [sorted(set(wait_for(shell, 0, pattern.format(kind), people)))
            for kind in ("Audio", "Video")]


def they_hear_and_see(caller):
    """Element plays our tone and shows our video."""
    def ours():
        found = caller.call_frame.evaluate(RECEIVED)
        sound = [s for s in found if s["kind"] == "audio" and abs(s["pitch"] - PITCH) < 10
                 and s["energy"]]
        video = [s for s in found if s["kind"] == "video"
                 and (s["width"], s["height"]) == SIZE and s["decoded"]]
        return sound and video and (sound[0], video[0])

    first = caller.until("our tone and our video", ours)
    caller.page.wait_for_timeout(4_000)
    second = caller.until("our tone and our video", ours, 2)
    sound, video = ({name: b[name] - a[name] for name in
                     ("packets", "energy", "samples", "concealed", "decoded", "dropped")}
                    for a, b in zip(first, second))
    assert sound["packets"] > 150 and sound["energy"] > 0.05, sound
    assert sound["concealed"] < sound["samples"] / 20, sound
    assert video["decoded"] > 40, video
    print(f"{caller.name} hears {second[0]['pitch']:.0f} Hz (+{sound['packets']} packets, energy"
          f" +{sound['energy']:.3f}, {sound['concealed']} of {sound['samples']} samples made up)"
          f" and sees our video (+{video['decoded']} pictures decoded,"
          f" {video['dropped']} dropped): ok")


def we_hear(shell, sounds):
    """The beeps of Element are in what we decrypt, from now on."""
    since = len(shell.log.read_text())
    for track in sounds:
        pattern = rf"^sound of {track}: \d+ packets, (\S+) at (\d+) Hz$"
        found = wait_for(shell, since, pattern, 4)
        good = [level for level, pitch in found
                if float(level) > 0.01 and abs(int(pitch) - BEEP) <= 20]
        assert len(good) >= len(found) - 1, (track, found)
        print(f"we hear {track}, {BEEP} Hz with level {good[-1]}: ok")


def we_see(shell, videos, folder):
    """The videos of Element grow, and ffmpeg plays what we have written."""
    since = len(shell.log.read_text())
    for track in videos:
        wait_for(shell, since, rf"^video of {track}: (\d+) frames, (\w+)$", 3)
        path = next(folder.glob(f"{track}.*"))
        copy = path.with_name("copy" + path.suffix)
        shutil.copy(path, copy)
        played = subprocess.run(
            ["ffprobe", "-v", "error", "-count_frames", "-select_streams", "v", "-show_entries",
             "stream=codec_name,width,height,nb_read_frames", "-of", "csv=p=0", copy],
            capture_output=True, text=True, check=True)
        codec, width, height, frames = played.stdout.strip().split(",")
        assert not played.stderr, played.stderr
        assert int(frames) > 40 and int(width) <= 480, played.stdout
        subprocess.run(["ffmpeg", "-v", "error", "-y", "-i", copy, "-vf",
                        f"select=eq(n\\,{int(frames) - 5})", "-frames:v", "1",
                        folder / f"{track}.png"], check=True)
        print(f"we see {track}, ffmpeg plays {frames} pictures {codec} {width}x{height}: ok")


if __name__ == "__main__":
    main()
