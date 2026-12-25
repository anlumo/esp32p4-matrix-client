"""Tokens for LiveKit, where the test server's lk-jwt-service cannot give them.

That service has to reach LiveKit at the address the clients use, which is this
computer's address in the local network. A firewall that does not let containers in
there (ufw) makes it wait forever. The tests ask the service first and use this only
if it does not answer. They say so, because then the service itself is not tested.
"""
import base64
import hashlib
import hmac
import json
import time
import urllib.request
from pathlib import Path

from element import HERE

SERVER_NAME = "p4m.test"
standing_in = False


def env(name):
    lines = Path(HERE / "data/env").read_text().splitlines()
    return next(line.split("=", 1)[1] for line in lines if line.startswith(name + "="))


def unpadded(data):
    return base64.b64encode(data).decode().rstrip("=")


def digest(*parts):
    """How the service makes names of rooms and participants."""
    text = json.dumps(parts, separators=(",", ":"), ensure_ascii=False)
    return unpadded(hashlib.sha256(text.encode()).digest())


def sign(video, identity=""):
    def part(value):
        return base64.urlsafe_b64encode(json.dumps(value).encode()).decode().rstrip("=")
    now = int(time.time())
    head = part({"alg": "HS256", "typ": "JWT"})
    body = part({"iss": "p4m", "sub": identity, "nbf": now - 10, "exp": now + 3600,
                 "video": video})
    mac = hmac.new(env("LIVEKIT_SECRET").encode(), f"{head}.{body}".encode(), hashlib.sha256)
    signature = base64.urlsafe_b64encode(mac.digest()).decode().rstrip("=")
    return f"{head}.{body}.{signature}"


def token(user, request):
    """The answer to `get_token` for this user."""
    slot = {"m.call#ROOM": "m.call#room"}.get(request["slot_id"], request["slot_id"])
    room = digest(request["room_id"], slot, SERVER_NAME)
    create = urllib.request.Request(
        f"http://{env('HOST_IP')}:17880/twirp/livekit.RoomService/CreateRoom",
        json.dumps({"name": room, "empty_timeout": 300, "departure_timeout": 20}).encode(),
        {"Content-Type": "application/json",
         "Authorization": "Bearer " + sign({"roomCreate": True})})
    urllib.request.urlopen(create, timeout=5).close()
    video = {"room": room, "roomJoin": True, "canPublish": True, "canSubscribe": True}
    return {"jwt": sign(video, digest(user, request["member_id"]))}


def answer(route, user):
    """For Playwright: pass a request for a token on, or answer it here."""
    global standing_in
    request = route.request
    if request.method == "OPTIONS":
        return route.continue_()
    if not standing_in:
        try:
            return route.fulfill(response=route.fetch(timeout=6_000))
        except Exception:  # noqa: BLE001 - no answer in time
            standing_in = True
            print("NOTE: lk-jwt-service does not answer. The tests make the LiveKit"
                  " tokens themselves, so the service is NOT tested.")
    headers = {"Access-Control-Allow-Origin": "*"}
    if request.url.endswith("delegate_delayed_leave"):
        # The service would wait for LiveKit there as well. Element Call then renews
        # the event for its leaving itself.
        return route.fulfill(status=404, headers=headers, json={"errcode": "M_UNRECOGNIZED"})
    return route.fulfill(headers=headers, json=token(user, request.post_data_json))
