"""Element Call inside of Element Web, for the tests of calls."""
import base64
import hashlib
import re
import time

import tokens
from element import Element

# Runs in every frame before the page's own scripts. Keeps the WebRTC connections and
# the media keys that Element Call hands to LiveKit, so that a test can look at them.
SPY = """
(() => {
  const connections = window.p4mConnections = [];
  const Real = window.RTCPeerConnection;
  if (Real) window.RTCPeerConnection = class extends Real {
    constructor(...args) { super(...args); connections.push(this); }
  };
  const keys = window.p4mKeys = [];
  const subtle = window.crypto && window.crypto.subtle;
  if (!subtle) return;
  const importKey = subtle.importKey.bind(subtle);
  subtle.importKey = (format, data, algorithm, ...rest) => {
    if (format === 'raw' && (algorithm.name || algorithm) === 'HKDF') {
      const bytes = new Uint8Array(data.buffer || data, data.byteOffset || 0, data.byteLength);
      keys.push(btoa(String.fromCharCode(...bytes)).replace(/=+$/, ''));
    }
    return importKey(format, data, algorithm, ...rest);
  };
})();
"""

AUDIO = """
async () => {
  const found = [];
  for (const connection of window.p4mConnections || []) {
    if (connection.connectionState === 'closed') continue;
    for (const s of (await connection.getStats()).values())
      if (s.type === 'inbound-rtp' && s.kind === 'audio')
        found.push({packets: s.packetsReceived, energy: s.totalAudioEnergy || 0,
                    samples: s.totalSamplesReceived || 0,
                    concealed: s.concealedSamples || 0});
  }
  return found;
}
"""


class Caller(Element):
    """Element Web that can hold calls."""

    def __init__(self, playwright, name, *more):
        super().__init__(playwright, *more)
        self.name = name
        self.context.add_init_script(SPY)

    def login(self, user, password):
        super().login(user, password)
        self.user = f"@{user}:p4m.test"
        self.context.route("**/rtc/livekit/*", lambda route: tokens.answer(route, self.user))
        # The client answers only after its encryption started.
        self.page.wait_for_function("() => window.mxMatrixClientPeg?.get()?.getCrypto()")

    def js(self, code, argument=None):
        """Run `code` with the Matrix client `client` of Element Web."""
        return self.page.evaluate(
            f"async (arg) => {{ const client = window.mxMatrixClientPeg.get(); {code} }}", argument)

    def start_chat(self, user):
        """A new encrypted direct chat. Returns its ID."""
        room = self.js("""
            const {room_id} = await client.createRoom({
              preset: 'trusted_private_chat', is_direct: true, invite: [arg],
              initial_state: [{type: 'm.room.encryption', state_key: '',
                               content: {algorithm: 'm.megolm.v1.aes-sha2'}}]});
            const direct = client.getAccountData('m.direct')?.getContent() ?? {};
            await client.setAccountData('m.direct', {...direct, [arg]: [room_id]});
            return room_id;""", user)
        return room

    def start_group(self, *users):
        """A new encrypted room in which everybody may take part in calls."""
        return self.js("""
            const {room_id} = await client.createRoom({
              preset: 'private_chat', name: 'Gruppe', invite: arg,
              power_level_content_override: {events: {'org.matrix.msc3401.call.member': 0}},
              initial_state: [{type: 'm.room.encryption', state_key: '',
                               content: {algorithm: 'm.megolm.v1.aes-sha2'}}]});
            return room_id;""", list(users))

    def join(self, room):
        self.js("await client.joinRoom(arg)", room)

    def open(self, room):
        self.page.evaluate("(room) => { window.location.hash = '#/room/' + room }", room)
        self.page.get_by_role("button", name=re.compile("^(Voice|Video) call$")).first.wait_for(
            timeout=30_000)
        self.dismiss_toasts()

    def dismiss_toasts(self):
        """They lie on top of what a test wants to click."""
        for _ in range(8):
            toast = self.page.locator(".mx_Toast_toast")
            button = toast.get_by_role("button", name=re.compile("^(Later|Not now|Dismiss|OK)$"))
            try:
                button.first.click(timeout=1_500)
            except Exception:  # noqa: BLE001 - there is none
                return
            confirm = self.page.get_by_role("button", name="Yes, dismiss")
            if confirm.count():
                confirm.click()

    @property
    def call(self):
        """The page of Element Call."""
        return self.page.locator('iframe[title="Element Call"]').content_frame

    @property
    def call_frame(self):
        for frame in self.page.frames:
            if "element-call" in frame.url:
                return frame
        raise LookupError("no call is open")

    def start_call(self, kind="Voice"):
        self.page.get_by_role("button", name=f"{kind} call", exact=True).first.click(timeout=10_000)
        item = self.page.get_by_role("menuitem", name="Element Call")
        try:
            item.click(timeout=3_000)
        except Exception:  # noqa: BLE001 - without a choice the call starts right away
            pass

    def leave_lobby(self):
        """In rooms with more people a call starts with a look at the own picture."""
        self.call.get_by_test_id("lobby_joinCall").click(timeout=20_000)

    def accept(self):
        """Take the call that rings here."""
        self.page.get_by_role("alert").get_by_role("button", name="Join").click(timeout=30_000)

    def decline(self):
        self.page.get_by_role("button", name="Decline").first.click(timeout=30_000)

    def in_call(self):
        return any("element-call" in frame.url for frame in self.page.frames)

    def hang_up(self):
        self.call.get_by_role("button", name="End call").click(timeout=10_000)

    def members(self, room):
        """Who is in the call, as Element sees it: `user:device`."""
        return self.js("""
            const session = client.matrixRTC.getRoomSession(client.getRoom(arg));
            await session.ensureRecalculateSessionMembers();
            return session.memberships.map((m) => m.userId + ':' + m.deviceId).sort();""", room)

    def shows(self, user):
        """Whether Element Call shows this user as a participant, not as one it calls."""
        name = user[1:].split(":")[0]
        tiles = self.call.get_by_test_id("videoTile")
        pages = [tiles.nth(i).evaluate("(tile) => tile.outerHTML") for i in range(tiles.count())]
        return any(name in page and "Calling" not in page for page in pages)

    def audio(self):
        return self.call_frame.evaluate(AUDIO)

    def keys(self):
        """The media keys that Element Call uses, its own and those of the others."""
        return self.call_frame.evaluate("() => window.p4mKeys")

    def key_hashes(self):
        """The same as our shell prints them."""
        keys = [base64.b64decode(key + "=" * (-len(key) % 4)) for key in self.keys()]
        return {hashlib.sha256(key).hexdigest()[:16] for key in keys}

    def report(self):
        """What the pages wrote that can explain a failure."""
        lines = [line.splitlines()[0][:300] for line in self.console if line.strip()]
        words = ("MatrixRTC", "RTCSlot", "Encryption", "rror")
        print(self.name, *[line for line in lines if any(w in line for w in words)][-25:],
              sep="\n  ")

    def until(self, what, check, seconds=30):
        """Wait until `check` gives something true, and return that."""
        end = time.time() + seconds
        last = None
        while time.time() < end:
            try:
                last = check()
            except LookupError as e:
                last = repr(e)
            else:
                if last:
                    return last
            # Not time.sleep: requests of the pages are answered in the meantime.
            self.page.wait_for_timeout(300)
        raise TimeoutError(f"{self.name}: {what}: still {last!r} after {seconds} s")
