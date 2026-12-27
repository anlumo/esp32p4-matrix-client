#!/usr/bin/env python3
"""Edited and deleted messages between real Element Web and our app.

  ./up.sh
  (cd ../crates && cargo build -p p4m-sim --example app)
  test_changes.py

The app runs in the simulator (crates/sim/examples/app.rs). Anna uses Element, and so does
the owner of the display on another device. Screenshots: target/shots/*changes*.
"""
import time

from element import SHOTS, new_account, playwright
from restart import Friend
from test_pictures import App, CREATE, JOINED, SEND, make

# What Element makes of the messages: text, edited, deleted. And what is on its screen.
MESSAGES = """
room => mxMatrixClientPeg.get().getRoom(room).getLiveTimeline().getEvents()
  .filter(e => e.getType() === 'm.room.message' || e.isRedacted() || e.isDecryptionFailure())
  .map(e => ({id: e.getId(), text: e.isDecryptionFailure() ? 'broken' : e.getContent().body,
              edited: !!e.replacingEventId(), deleted: e.isRedacted()}))
"""
TILES = """
() => [...document.querySelectorAll('.mx_RoomView_MessageList .mx_EventTile')]
  .map(t => t.innerText)
"""
EDIT = """
([room, id, body]) => mxMatrixClientPeg.get().sendMessage(room, {
  msgtype: 'm.text', body: '* ' + body, 'm.new_content': {msgtype: 'm.text', body},
  'm.relates_to': {rel_type: 'm.replace', event_id: id}}).then(() => {})
"""
DELETE = "([room, id]) => mxMatrixClientPeg.get().redactEvent(room, id).then(() => {})"
# Everything that the server has of a message and its edits.
STORED = """
async ([room, id]) => {
  const client = mxMatrixClientPeg.get(), url = client.getHomeserverUrl();
  const get = async path => (await fetch(`${url}/_matrix/client/${path}`,
    {headers: {Authorization: 'Bearer ' + client.getAccessToken()}})).json();
  const [r, e] = [room, id].map(encodeURIComponent);
  const edits = await get(`v1/rooms/${r}/relations/${e}/m.replace?limit=50`);
  return [(await get(`v3/rooms/${r}/event/${e}`)).content,
          (edits.chunk ?? []).map(e => e.content)];
}
"""
COMPOSER, HEADING, LAST = "800 680", "800 38", "1200 600"
# In the last message: "Bearbeiten" and then the red "Löschen", or the grey "Löschen".
LEFT, RIGHT = "1006 586", "1180 586"


class Chat:
    def __init__(self, anna, phone, app, user):
        self.anna, self.app = anna, app
        self.id = anna.run(CREATE, [f"@{user}:p4m.test", True])
        app.until("invitation", self.is_open)
        app.ask(f"join {self.id}")
        anna.until("our app in the room", lambda: anna.run(
            JOINED, [f"@{user}:p4m.test", self.id]))
        for element in anna, phone:
            element.page.goto(element.page.url.split("#")[0] + f"#/room/{self.id}")
            element.page.locator(".mx_MessageComposer").wait_for()

    def is_open(self):
        self.app.ask(f"open {self.id}")
        return any(line.startswith(f"room|{self.id}|") for line in self.app.ask("rows"))

    def shows(self, texts, note=""):
        """Our app, with this below the last one."""
        def found():
            rows = self.app.rows()
            return [r["text"] for r in rows] == texts and note in rows[-1]["note"]
        begin = time.time()
        self.app.until(f"{texts}, {note}", found)
        return f"after {time.time() - begin:.1f} s"

    def find(self, element, text):
        """The ID of the message with this text."""
        def found():
            messages = element.run(MESSAGES, self.id)
            assert not any(m["text"] == "broken" for m in messages), messages
            return next((m["id"] for m in messages if m["text"] == text), None)
        return element.until(repr(text), found)

    def message(self, element, id):
        return next((m for m in element.run(MESSAGES, self.id) if m["id"] == id), None)

    def edited(self, element, id, text):
        """Element has the new text and shows it, with "(edited)" behind the first line."""
        begin = time.time()
        element.until(f"new text {text!r}", lambda: (m := self.message(element, id))
                      and m["edited"] and m["text"] == text)
        element.until(f"{text!r} on the screen", lambda: any(
            all(part in tile for part in ["(edited)", *text.splitlines()])
            for tile in element.run(TILES)))
        return f"after {time.time() - begin:.1f} s"

    def deleted(self, element, id, text):
        begin = time.time()
        element.until("deleted message", lambda: self.message(element, id)["deleted"])
        element.until("screen without it", lambda: not any(
            text in tile for tile in element.run(TILES)))
        return f"after {time.time() - begin:.1f} s"

    def write(self, text):
        for command in f"tap {COMPOSER}", f"type {text}", "accept", f"tap {HEADING}":
            self.app.ask(command)

    def add(self, text):
        """Behind the last message, which is ours."""
        for command in f"tap {LAST}", f"tap {LEFT}", f"type {text}", "accept":
            self.app.ask(command)

    def delete(self):
        for command in f"tap {RIGHT}", f"tap {LEFT}":
            self.app.ask(command)


def main():
    SHOTS.mkdir(parents=True, exist_ok=True)
    with playwright() as p:
        anna, phone, app = Friend(p), Friend(p), None
        try:
            name, user = new_account("anna"), new_account("display")
            anna.login(name, name)
            app = App(user)
            app.until("start", lambda: any(
                "rooms loaded" in line for line in app.log.read_text().splitlines()))
            phone.login(user, user)
            chat = Chat(anna, phone, app, user)

            others = [("Anna", anna), ("our other device", phone)]

            chat.write("Um acht")
            message = chat.find(anna, "Um acht")
            chat.find(phone, "Um acht")
            chat.shows(["Um acht"], ":")
            chat.add(" oder neun")
            for who, element in others:
                print(f"edited here, seen by {who}",
                      chat.edited(element, message, "Um acht oder neun"), flush=True)
            chat.shows(["Um acht oder neun"], "bearbeitet")
            chat.add(", mal sehen")
            chat.edited(anna, message, "Um acht oder neun, mal sehen")
            anna.shot("changes-edited")
            app.ask("shoot changes-element-edited")

            content, edits = anna.run(STORED, [chat.id, message])
            assert content["ciphertext"] and len(edits) == 2, (content, edits)
            app.ask(f"tap {LAST}")
            chat.delete()
            for who, element in others:
                print(f"deleted here, seen by {who}",
                      chat.deleted(element, message, "Um acht"), flush=True)
            app.until("empty chat", lambda: not app.rows())
            content, edits = anna.run(STORED, [chat.id, message])
            print(f"left on the server: {content}, edits: {edits}", flush=True)
            assert content == {} and not any("ciphertext" in e for e in edits)
            anna.shot("changes-deleted")

            # Anna's: only she can change them.
            anna.run(SEND, [chat.id, {"msgtype": "m.text", "body": "Wo bist du?"}])
            chat.shows(["Wo bist du?"])
            message = chat.find(anna, "Wo bist du?")
            anna.run(EDIT, [chat.id, message, "Wo seid ihr?"])
            print("edited by Anna, here", chat.shows(["Wo seid ihr?"], "bearbeitet"), flush=True)
            anna.run(DELETE, [chat.id, message])
            app.until("empty chat", lambda: not app.rows())

            # Ours, from another device: with bold letters and two lines, as an answer.
            anna.run(SEND, [chat.id, {"msgtype": "m.text", "body": "Und?"}])
            chat.shows(["Und?"])
            phone.run(SEND, [chat.id, {
                "msgtype": "m.text", "body": "**Gleich** da\nBus 5",
                "format": "org.matrix.custom.html",
                "formatted_body": "<strong>Gleich</strong> da<br>Bus 5",
                "m.relates_to": {"m.in_reply_to": {"event_id": chat.find(phone, "Und?")}}}])
            chat.shows(["Und?", "**Gleich** da\\nBus 5"])
            message = chat.find(phone, "**Gleich** da\nBus 5")
            chat.add("0")
            for who, element in others:
                print(f"a message of our other device, edited here, seen by {who}",
                      chat.edited(element, message, "**Gleich** da\nBus 50"), flush=True)
            anna.shot("changes-other-device")

            # A picture: hold it.
            page = phone.page
            page.locator(".mx_RoomView_body > input[type=file]").set_input_files(
                make("change.jpg", (800, 600)))
            page.get_by_role("button", name="Upload", exact=True).click()
            app.until("picture", lambda: len(app.rows()) == 3
                      and app.rows()[-1]["state"] == "Ready")
            message = chat.find(anna, "change.jpg")
            app.ask("hold 1100 480")
            app.ask("shoot changes-element-picture")
            assert app.viewer()["shown"] == "false"
            chat.delete()
            print("a picture of our other device, deleted here, seen by Anna",
                  chat.deleted(anna, message, "change.jpg"), flush=True)
            chat.shows(["Und?", "**Gleich** da\\nBus 50"], "bearbeitet")
            print("ok")
        except BaseException:
            anna.shot("changes-fail")
            phone.shot("changes-fail-phone")
            if app and app.process.poll() is None:
                app.ask("shoot changes-element-fail")
            raise
        finally:
            if app:
                app.process.kill()
            anna.close()
            phone.close()


if __name__ == "__main__":
    main()
