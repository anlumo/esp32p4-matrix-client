#!/usr/bin/env python3
"""Two Element Web hold an encrypted call. Proves the test server, without our code.

  ./up.sh
  test_call.py
"""
from calls import Caller
from element import new_account, playwright


def main():
    with playwright() as p:
        anna, ben = Caller(p, "anna"), Caller(p, "ben")
        try:
            for caller in (anna, ben):
                name = new_account(caller.name)
                caller.login(name, name)
            room = anna.start_chat(ben.user)
            ben.until("invitation", lambda: ben.js("return !!client.getRoom(arg)", room))
            ben.join(room)
            anna.open(room)
            ben.open(room)

            anna.start_call()
            ben.accept()
            for caller, other in ((anna, ben), (ben, anna)):
                caller.until("both in the call", lambda: len(caller.members(room)) == 2)
                caller.until("the other on the screen", lambda: caller.shows(other.user))
            print("both in the call: ok")

            for caller in (anna, ben):
                # Both use two keys: their own and the one of the other.
                caller.until("keys", lambda: len(set(caller.keys())) >= 2)
            assert len(set(anna.keys()) & set(ben.keys())) >= 2, "different keys"
            print("same media keys on both sides: ok")

            for caller in (anna, ben):
                before = caller.until("audio", lambda: heard(caller))
                caller.page.wait_for_timeout(3_000)
                after = heard(caller)
                assert after["packets"] > before["packets"] + 50, (before, after)
                # Without the right key there are packets, but only silence comes out.
                assert after["energy"] > before["energy"], (before, after)
                print(f"{caller.name} hears the other: {after['packets'] - before['packets']}"
                      f" packets in 3 s, energy +{after['energy'] - before['energy']:.4f}: ok")
            for caller in (anna, ben):
                caller.shot(f"call-{caller.name}")

            anna.hang_up()
            ben.until("end of the call", lambda: len(ben.members(room)) < 2)
            print("left the call: ok")
        except Exception:
            for caller in (anna, ben):
                caller.shot(f"call-fail-{caller.name}")
                caller.report()
            raise
        finally:
            anna.close()
            ben.close()


def heard(caller):
    """The audio stream that has the most packets, if there is one with sound."""
    streams = [s for s in caller.audio() if s["packets"] and s["energy"]]
    return max(streams, key=lambda s: s["packets"], default=None)


if __name__ == "__main__":
    main()
