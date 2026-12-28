# Matrix client for the Waveshare ESP32-P4-WIFI6-Touch-LCD-7

Firmware in Rust that turns this 7 inch display into a Matrix client: encrypted chats, and voice and
video calls with people who use Element. The texts on the screen are in German.

| Chat | Call |
|---|---|
| ![A chat with the list of rooms](docs/chat.png) | ![A call with three people](docs/call.png) |

The pictures come from the simulator and show made-up people.

## What it does

- **WiFi setup** on the screen: pick a network and type the password, or hold up the QR code with which
  a phone shares its network. The camera is only on while the page for that is open, for two minutes at
  most. Without a stored login there is also a setup network with a web page for a phone, until 5 minutes
  after its last use. It is open and the page is plain HTTP, so somebody nearby could read the WiFi
  password while you send it.
- **Login** with user name and password.
- **Chats** with and without end-to-end encryption: read, write, find people, accept invitations. A
  text is stored when you press "Senden". If it could not be sent, it stays in the chat with the
  buttons "Erneut senden" and "Löschen".
- **Edit and delete** your own messages, also those from your other devices: touch the message. A picture
  can be deleted; hold it, because a short touch shows it large. Deleting asks first, and is for
  everybody in the chat.
- **Verification** by comparing pictures with another device, or with the recovery key.
- **Key backup**: uses the one of your account, so that older messages become readable.
- **Pictures** in chats: JPEG, PNG and WebP, small in the chat and large when touched.
- **Voice and video calls** with Element Call (MatrixRTC through LiveKit), encrypted. The camera only
  goes on after you chose it, and a red icon shows that it is on.
- **Do not disturb** ("Nicht stören"), brightness, volumes of loudspeaker and microphone.
- **Charge of the battery** in the corner at the top right, in steps of 5 %. It is guessed from the voltage.
- **Sleep**: after 5 minutes without a touch or a call the display goes dark. The menu has other times
  ("Ruhezustand"), and "Nie" for never. A short press of the button "BOOT" next to the USB sockets does it
  at once, but not in a call.
- **Waking up**: a touch, which then presses nothing on the screen, the button again, or a message or a
  call from somebody else. With "Nicht stören" or from a muted room these two do not wake it.

It does not send pictures or files, play videos or voice messages, create group rooms, or make a sound
for new messages. Accounts and their encryption are set up in Element. The old 1:1 calls of Matrix,
without LiveKit, are not supported.

## The board

| Part | Used for |
|---|---|
| ESP32-P4, 32 MB flash, 32 MB PSRAM | everything except the radio |
| ESP32-C6 | WiFi, with the ESP-Hosted firmware from the factory, which stays as it is |
| Panel 720x1280 (ILI9881C), touch (GT9271) | the screens, in landscape |
| Camera (OV5647), H.264 encoder and PPA of the chip | our video, scaling and turning of videos |
| ES8311 with loudspeaker, ES7210 with microphones | sound of calls, ringing |

Bluetooth and the JPEG decoder of the chip are not used.

**Charging** needs a proper USB charger, better 2 A than 1 A: the charging chip is set to 1.3 A for the
battery alone. A laptop is enough for flashing and tests, but with the screen on, the battery slowly ran
down on it. By the schematic both USB sockets charge; the one for flashing was only tried with the laptop.

For calls, the homeserver needs:

- LiveKit with lk-jwt-service, announced by MSC4143 or in `/.well-known/matrix/client` under
  `org.matrix.msc4143.rtc_foci`.
- UDP from the display to LiveKit. The firmware uses neither LiveKit's TCP port nor TURN.
- Delayed events (MSC4140). Without them, others see the display in the call for up to 4 hours after
  it lost its power.
- Element Call in its mode `compatibility`, not `matrix_2_0` (sticky events, MSC4354).

## Build and flash

On Linux, with the packages that ESP-IDF needs, [rustup](https://rustup.rs), libclang and `fuser`. The
scripts look for ESP-IDF in `~/esp/esp-idf-6.0.2`. `rust-toolchain.toml` selects the right nightly.

```sh
git clone -b v6.0.2 --recursive https://github.com/espressif/esp-idf ~/esp/esp-idf-6.0.2
~/esp/esp-idf-6.0.2/install.sh esp32p4
cargo install ldproxy
# In the directory of the project; its path must not contain spaces:
. ~/esp/esp-idf-6.0.2/export.sh
cargo build --release    # always --release, debug builds are far too slow
```

`export.sh` is needed in every shell, because `IDF_PATH` in `.cargo/config.toml` only fits the author's
computer. If libclang is not in `/usr/lib`, set `LIBCLANG_PATH`.

**Copy the whole flash before you write to it the first time.** It is the only way back. Keep the copy
private: it can contain WiFi passwords and keys. The tools only write to the board with the MAC address
in `BOARD_MAC`; the default is that of the author's board. `PORT` changes the serial port.

```sh
esptool.py --chip esp32p4 --port /dev/ttyACM0 flash-id    # shows the MAC address, too
esptool.py --chip esp32p4 --port /dev/ttyACM0 read-flash 0 0x2000000 backup.bin
export BOARD_MAC=aa:bb:cc:dd:ee:ff
tools/board.sh take 30 "first installation"
tools/flash.sh
```

`tools/flash.sh` builds, checks name and size of the image, and writes the partition table and the app.
It never writes the bootloader. The one from the factory stays, and looks for the partition table at
0x9000 instead of 0x8000.

`tools/board.sh` exists because several worktrees share one display. `take` reserves it, `status` says
who has it, `release` puts the last normal build back and lets others in. Without a reservation the
other tools refuse to work.

| | Normal: `tools/flash.sh` | Test: `tools/flash.sh --features remote` |
|---|---|---|
| Login and keys are in | `store` | `store_test` |
| TCP port 4211 | closed | open: touches, screenshots, camera, measurements |
| May be installed from | the main checkout | every worktree |
| Size, of 15360 KB | 14665 KB | 14959 KB |

Never use the test build with a real account: everybody in the network can operate it and switch on the
camera.

After changing the version of an ESP-IDF component in `Cargo.toml`, run `touch sdkconfig.defaults`.
Otherwise the old version is built.

## Flash layout

| Part (`partitions.csv`) | Offset | Size | Holds |
|---|---|---|---|
| bootloader | 0x2000 | | from the factory, never written |
| partition table | 0x9000 | 4 KB | |
| `nvs` | 0xA000 | 20 KB | WiFi login, brightness, volumes, do not disturb, time until the sleep; for both builds |
| `app` | 0x10000 | 15 MB | the firmware |
| `store` | 0x1000000 | 8 MB | Matrix login, encryption keys, unsent texts |
| `store_test` | 0x1800000 | 8 MB | the same for test builds |

An update writes the partition table and `app`. It does not touch the others.

## Going back

**To the firmware that was on the board before: NOT TESTED. Nobody has done this yet.** It comes from
comparing two copies of the whole flash of one board, one with the factory firmware and one with another
display firmware. Both have the same bootloader and their partition table at 0x9000, and are empty from
0x1000000 on. So it should be enough to write back 0x9000 to 0xFFFFFF, without the bootloader.

1. Log out in the menu ("Abmelden"). This erases the login, the keys and the chats on the display.
   Messages whose keys are on no other device and in no backup are lost.
2. Write the old content from a copy **of the same board**. This replaces the app and the settings:

```sh
tail -c +36865 backup.bin | head -c 16740352 > old.bin
esptool.py --chip esp32p4 --port /dev/ttyACM0 write-flash \
    --flash-mode keep --flash-freq keep --flash-size keep 0x9000 old.bin
```

Step 2 does **not** erase `store` and `store_test`. Without step 1, login and keys stay readable in the
flash. If you cannot log out, erase both parts, for good:

```sh
esptool.py --chip esp32p4 --port /dev/ttyACM0 erase-region 0x1000000 0x1000000
```

**To an older version of this firmware:** since commit `f0ae742` the store packs its values, and older
versions cannot read them. Going back to one of those means a new login: log out first, then flash it.
Not tested either.

## How it works

| Crate | Contents |
|---|---|
| `src/` | the firmware: drivers (`src/board/`), WiFi, HTTP, tasks |
| `crates/core` | logic without hardware or network: store, picture decoders, do not disturb |
| `crates/client` | Matrix client on `matrix-sdk-crypto` and `ruma`; HTTP and flash behind traits |
| `crates/rtc` | who is in a call, ringing, exchange of the media keys |
| `crates/livekit` | WebRTC connections to LiveKit, encryption of sound and video |
| `crates/sound`, `crates/video` | echo canceller, Opus, jitter buffer, tones; VP8 decoder |
| `crates/ui`, `crates/app` | screens in Slint; what connects them with client and calls |
| `crates/sim` | the same screens on the PC, and tests through them |

A call, from Matrix to loudspeaker and screen:

```text
homeserver <-- HTTPS --> client (sync) --> rtc: members, ringing, media keys
                                            | address and token of LiveKit
                                            v
LiveKit <-- websocket, UDP --> livekit: WebRTC, encrypts and decrypts each frame
                                 |            |                    ^
                               Opus      VP8 320x180          Opus, H.264
                                 v            v                    |
               jitter buffer, Opus      VP8 decoder                +-- Opus <-- echo canceller
                                 |            |                    |                  ^
                                 v            v                    |             microphones
                       loudspeaker      PPA: 960x540 on screen     +-- H.264 <-- PPA <-- camera
```

Tasks during a call (`src/tasks.rs`, `src/board/player.rs`, `src/board/video.rs`):

| Priority | Core 0 | Core 1 |
|---|---|---|
| 18 | Opus | echo canceller, loudspeaker, microphones |
| 10 | | WebRTC with encryption, UDP |
| 5 to 6 | VP8 decoder | camera |
| 1 | drawing | Matrix, websocket |

When the picture of the others comes too late because core 0 has no time left, our own video goes down
from 15 to 10 pictures per second. Only gaps in the sound bring it down to 5.

**Keys.** The login, the keys of the device and the messages, and the key of the backup are in `store`,
a log in raw flash (`crates/core/src/kv.rs`). After a power cut a change is there completely or not at
all. The media keys of calls are only in memory.

**Sleep.** What decides about it is in `crates/core/src/sleep.rs`, what it does in `src/sleep.rs` and
`src/nap.rs`. The time until it sleeps by itself starts again with whatever could wake it, and while a
call, the camera for QR codes or the setup network is on, it does not run (`keeps_awake` in
`src/setup.rs`). Panel and codecs are off, and the WiFi saves power (`MAX_MODEM`).

The ESP32-P4 stands still (light sleep) for 2 s at a time, then looks for packets for at least 150 ms,
longer when there are any. The request for news stays open at the server all the time, so a message is
there after the next look. A question every 3 s instead kept the processor busy five times as long. The
button and the touch controller end such a nap at once. The controller goes on and pulls GPIO33 low when
there is a finger; Waveshare's own software says that this pin is not connected, but it is.

| | Awake, nothing to do | Asleep |
|---|---|---|
| Clock | 400 MHz | 100 MHz, and stopped for 71 % of the time |
| WiFi | always on | the radio sleeps between beacons |
| Load of the cores, measured without naps | 1 % and 0 % | 1 % and 2 % |

Nobody has measured the current; the board has no part for that.

**Battery.** The board can only measure the voltage at the connector for the battery (GPIO20), and
`crates/core/src/battery.rs` guesses the charge from it. The backlight pulls the voltage down, which it
takes into account. The signal of the charger (ETA6003) only leads to the small board with the USB
sockets, so the display cannot know that it is being charged. `call power` of the test build shows the
voltage.

## Patched crates and components

`vendor/` replaces published crates through `[patch.crates-io]`, which must be the same in `Cargo.toml`
and `crates/Cargo.toml`.

| Crate | Change | Reason |
|---|---|---|
| `eyeball` 0.8.8, `matrix-sdk-common` 0.21.0, `matrix-sdk-crypto` 0.21.0 | `AtomicU64` from `portable-atomic` | the processor has no 64-bit atomics |
| `str0m-rust-crypto` 0.7.0 | without `rcgen`, makes no certificates | `crates/livekit/src/cert.rs` makes them |
| `quircs` 0.10.3 | does not look for the fourth corner of a code any more | that could take more than a minute; `crates/core/src/qr.rs` does it, also for codes out of focus |
| `sonora-simd` 0.3.0 | loops with four numbers at a time and multiply-add | faster echo canceller |
| `vp8-decoder` 0.1.3 | assembler for the vector unit (`vendor/vp8-decoder/src/pie.S`), aligned buffers, output for the PPA | 9 instead of 24 ms per picture |

To update one, look at what was changed and do the same in the new version:

```sh
curl -sSL https://static.crates.io/crates/eyeball/eyeball-0.8.8.crate | tar xz -C /tmp
diff -ru /tmp/eyeball-0.8.8 vendor/eyeball
```

Then run the tests and build the firmware, because a missing `AtomicU64` only shows there. If Cargo
warns about an unused patch, the versions do not fit and it builds the original.

`vendor/esp-h264-endless` is one file of the ESP-IDF component `esp_h264` 1.5.2, changed so that the
encoder makes key frames only on request, not after 255 pictures at the latest. It needs exactly this
version of the component.

The ESP-IDF components themselves are unchanged, but pinned in `Cargo.toml`, because only these versions
were tried with the firmware on the ESP32-C6: `esp_hosted` 2.11.7, `esp_wifi_remote` 1.3.1 (1.2.5 could
restart the board) and `esp_h264` 1.5.2. `build.rs` wraps a function of ESP-IDF that lost memory with every
thread; the reason is in `src/tasks.rs`.

## Tests

On the PC, with stable Rust and ffmpeg:

```sh
cd crates
cargo test -q --workspace
cargo run -p p4m-sim -- /tmp/screens    # the screens for WiFi, chats and calls as PNGs
```

With the test server in Docker (Synapse, LiveKit, lk-jwt-service, Element Web). `HOST_IP` is an address
of this computer, here Docker's own; without it, `up.sh` takes the one in the local network, which the
display needs. `testserver/data` holds passwords and secrets and is not committed.

```sh
HOST_IP=172.17.0.1 testserver/up.sh     # see: ip -4 addr show docker0
cd crates
cargo test -q -p p4m-client --features pc --test synapse -- --ignored
cargo test -q -p p4m-sim -- --ignored
# Against real Element Web, with Python, Playwright and its Chromium:
cargo build -p p4m-client --features pc --example shell
python ../testserver/test_verification.py
```

The other `testserver/test_*.py` cover calls, pictures, edited and deleted messages, restarts and power
cuts, and say at the top what they need. `test_board*.py` and `test_video.py` need the display with a
test build. `tools/remote.py` operates it, `tools/console.py` records its console.

## Known limits

"Display": tested on the board with Element Web and the test server. "PC": only there.

| Limit | Tested |
|---|---|
| WiFi only on 2.4 GHz; no Bluetooth headsets, because the ESP32-C6 only has Bluetooth LE, and its firmware no audio | not tried |
| One video of somebody else at a time, of whoever speaks: 320x180, shown as 960x540 | display, up to three people |
| Our video: 352x640, at most 15 pictures per second, 14 on average in a long call | display, 10 minutes, test picture |
| Our video can stand still for up to 2 s when somebody joins or asks for a key frame: with little bandwidth it takes that long to send | display, test picture |
| Not shown: files over 6 MB, in a call over 2 MB without a smaller version | PC; display: one JPEG of 5.2 MB |
| Not shown: pictures over 50 megapixels, WebP over 1.5 | PC |
| GIFs only in rooms without encryption, where the server converts them | PC |
| QR codes need 11 MB of free memory, and their squares 3 to 4 of the camera's 1280x720 pixels. The focus is fixed: the blur may be 1.5 squares wide | display: one code of a phone, read 0.7 s after it was in view; blur: PC |
| Asleep, a message or a call comes up to some seconds later: 1.4 s for a message (at most 3.1), 2.9 s for a call from the click in Element (at most 4.6); 20 times each, and once after 2 hours. It has not been watched for a whole night | display |
| No QR codes of networks where everybody has a user name | PC |
| The charge of the battery is a guess, and too high while it is being charged. The curve is that of common lithium cells, not of a certain one | display, only at one charge |
| An edited text is not stored before the server has it: if the power goes first, the old one stays. Without network the display keeps it and offers to send it again | PC |
| Bold letters, links and the like get lost when a message from another device is edited here | PC, with Element Web |
| A deleted message takes its edits along, which contain the text, too. Element counts each of them as a removed message | PC, with Element Web |

**Full store.** Message keys get at most 75 % of the space, so login and sending go on. From 60 % on,
the oldest keys that are in the key backup are deleted, down to 45 %, and loaded again when needed.
Without a backup nothing is deleted: new keys are only in memory, and after a restart their messages are
unreadable. The display says so once. Tested on the PC.

**The flash is not encrypted.** Whoever has the board can read the login, the keys and the WiFi password.
Logging out erases login and keys, but not the WiFi password.

**Not tested:** Element X, the real camera in a long call, and a power
cut while the real flash is written (only simulated on the PC). PNG, WebP and pictures in rooms without
encryption were only tested on the PC. TURN is not implemented.

**Tried by a person on the display:** voice and video calls, the setup network with a phone, the sleep, and
waking up by touch. The rest of what is marked "display" was done by programs.

## Licences

Copyright (C) 2026 Andreas Monitzer. This program is free software under the GNU Affero General Public
License, version 3 only: see `LICENSE`. It comes without any warranty.

Whoever gives the firmware to others has to offer them its whole source under that licence. These parts
have their own, which allow that. Their notices have to go along; nobody has made a complete list of them
yet, `cargo metadata` names the licence of each crate.

- **Slint**: used under the GPLv3 (version 3 only), which allows to combine it with the AGPLv3 (section 13
  of both). Its other licences do not fit here.
- **`vp8-decoder`**: (MIT OR Apache-2.0) AND BSD-3-Clause. `vendor/vp8-decoder/NOTICE` has to go with
  every firmware.
- **`sonora`** with `sonora-simd`, and **`ropus`** (Opus): BSD-3-Clause, their notices have to go along,
  too. See `vendor/sonora-simd/LICENSE`.
- **`quircs`** (QR codes): MIT.
- **`eyeball`**: MPL-2.0, the source of our changed copy has to be available.
- **`matrix-sdk-common`, `matrix-sdk-crypto`**, and `vendor/esp-h264-endless` from Espressif: Apache-2.0.
- **`str0m-rust-crypto`**: MIT OR Apache-2.0.
- **Setup of the panel** (`src/board/panel_init.rs`), from Waveshare's board package, and **ESP-IDF** with
  its components: Apache-2.0. The precompiled libraries in `esp_h264` are not in the firmware.
- **Font**, made from Noto Sans and Noto Emoji: SIL Open Font License 1.1, `crates/ui/fonts/OFL.txt`.
- **Sounds**: the tones are calculated (`crates/sound/src/tones.rs`). The two voices in
  `crates/sound/speech` come from espeak-ng and are only in the test build.
