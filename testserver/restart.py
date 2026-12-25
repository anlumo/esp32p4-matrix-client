"""Our client with its flash in a file, and what Element knows, for tests of restarts."""
import re
import subprocess
import time
import zlib
from pathlib import Path

from element import HERE, SHOTS, Element, Shell

SECTOR = 4096

# Element's own view of a room, without the pages that its screen leaves out.
TIMELINE = """
room => mxMatrixClientPeg.get().getRoom(room).getLiveTimeline().getEvents()
  .filter(e => e.getWireType() === 'm.room.encrypted' && !e.isState())
  .map(e => ({id: e.getId(), sender: e.getSender(), body: e.getContent().body || '',
              broken: e.isDecryptionFailure(), session: e.getWireContent().session_id}))
"""
# The keys of a device as the server has them.
DEVICE_KEYS = """
async ([user, device]) => {
  const answer = await mxMatrixClientPeg.get().http.authedRequest(
    'POST', '/keys/query', undefined, {device_keys: {[user]: [device]}});
  return answer.device_keys[user][device].keys;
}
"""
SEND = """
([room, texts]) => Promise.all(
  texts.map(text => mxMatrixClientPeg.get().sendTextMessage(room, text))).then(() => {})
"""


class Friend(Element):
    """Element Web as the other side of a chat."""

    def run(self, script, argument=None):
        return self.page.evaluate(script, argument)

    def timeline(self, room):
        return self.run(TIMELINE, room)

    def device_keys(self, display):
        return self.run(DEVICE_KEYS, [display.user, display.device])

    def until(self, what, check, seconds=30):
        """Wait without blocking the page."""
        end = time.time() + seconds
        while not (result := check()):
            if time.time() > end:
                raise TimeoutError(f"Element: no {what}")
            self.page.wait_for_timeout(100)
        return result

    def reads(self, room, text, seconds=30):
        """The one message with this text."""
        def found():
            return [m for m in self.timeline(room) if m["body"] == text]
        messages = self.until(repr(text), found, seconds)
        assert len(messages) == 1, messages
        return messages[0]


class Display(Shell):
    """Our client. The power can be cut and comes back with the same flash."""

    def __init__(self, user, size=8 << 20):
        self.user = f"@{user}:p4m.test"
        self.password = user
        SHOTS.mkdir(parents=True, exist_ok=True)
        self.flash = SHOTS / f"flash-{user}"
        self.flash.write_bytes(b"\xff" * size)
        self.device = None
        self.logs = []
        self.on()

    def on(self):
        program = HERE.parent / "crates/target/x86_64-unknown-linux-gnu/debug/examples/shell"
        name = self.user[1:].split(":")[0]
        self.log = SHOTS / f"{name}-{len(self.logs) + 1}.log"
        self.logs.append(self.log)
        self.out = open(self.log, "w")
        name = self.user[1:].split(":")[0]
        self.process = subprocess.Popen(
            [program, name, self.password, self.flash], stdin=subprocess.PIPE,
            stdout=self.out, stderr=self.out, text=True)
        self.seen = 0

    def logged_in(self):
        """The login is the old one, not a new one."""
        device = self.expect("logged in as").split(", ")[1]
        assert self.device in (None, device), f"new login {device} instead of {self.device}"
        self.device = device

    def cut(self):
        """Pull the plug."""
        self.process.kill()
        self.process.wait()
        self.process.stdin.close()
        self.out.close()

    def ask(self, command):
        """The lines that a command prints."""
        before = len(self.log.read_text())
        self.tell(command)
        name = command.split()[0]
        end = time.time() + 60
        while time.time() < end:
            text = self.log.read_text()[before:]
            answer = re.search(rf"^(ok {name}|error: .*|unknown command)$", text, re.M)
            if answer:
                return answer[1], text[:answer.start()].splitlines()
            if self.process.poll() is not None:
                break
            time.sleep(0.05)
        raise TimeoutError(f"no answer to {command!r} in\n{self.log.read_text()[-3000:]}")

    def in_room(self, room, seconds=30):
        """Wait until the first sync has brought the room."""
        end = time.time() + seconds
        while not any(room in line for line in self.ask("rooms")[1]):
            assert time.time() < end, "the room is missing"
            time.sleep(0.1)

    def messages(self, room):
        """What is loaded of a room, and one more page: sender, text, state."""
        found = []
        for line in self.ask(f"show {room}")[1]:
            line = re.fullmatch(r'(@\S+:p4m\.test): (?:Text\("(.*)"\)|(\w+))( \w+)?', line)
            if line:
                found.append((line[1], line[2] or line[3], (line[4] or "").strip()))
        return found

    def reads(self, room, texts, seconds=40):
        """Wait until these texts are there, each once, and nothing is unreadable."""
        end = time.time() + seconds
        while True:
            messages = self.messages(room)
            bodies = [body for _, body, _ in messages]
            missing = [t for t in texts if t not in bodies]
            if not missing and "Undecryptable" not in bodies:
                break
            if time.time() > end:
                raise TimeoutError(f"missing: {missing}, unreadable: "
                                   f"{bodies.count('Undecryptable')} of {len(bodies)}")
            time.sleep(0.3)
        twice = {b for b in bodies if bodies.count(b) > 1}
        assert not twice, f"more than once: {twice}"
        return messages


def flash_log(path: Path):
    """Read the log like crates/core/src/kv.rs. Returns the entries, the generation
    and whether something unfinished follows after the last record."""
    data = path.read_bytes()
    half = len(data) // 2 // SECTOR * SECTOR

    def word(at):
        return int.from_bytes(data[at:at + 4], "little")
    headers = [(word(at + 4), at) for at in (0, half)
               if data[at:at + 4] == b"P4KV" and word(at + 8) == zlib.crc32(data[at:at + 8])]
    if not headers:
        return {}, 0, False
    generation, start = max(headers)
    at, entries = start + 12, {}
    while at + 8 <= start + half:
        length = word(at)
        content = data[at + 8:at + 8 + length]
        if not 0 < length <= start + half - at - 8 \
                or zlib.crc32(content, generation) != word(at + 4):
            break
        i = 0
        while i < length:
            key_length, value_length = (int.from_bytes(content[j:j + 4], "little")
                                        for j in (i, i + 4))
            key = content[i + 8:i + 8 + key_length].decode()
            i += 8 + key_length
            if value_length == 0xFFFFFFFF:
                entries.pop(key, None)
            else:
                entries[key] = content[i:i + value_length]
                i += value_length
        at += 8 + (length + 3) // 4 * 4
    rest = data[at:(at + SECTOR - 1) // SECTOR * SECTOR]
    return entries, generation, rest.strip(b"\xff") != b""
