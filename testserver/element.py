#!/usr/bin/env python3
"""Element Web in a browser without a window, as the other side in tests.

Needs `pip install playwright` and Chromium. See the scripts test_*.py for the use.
"""
import os
import subprocess
import time
from pathlib import Path

from playwright.sync_api import sync_playwright

HERE = Path(__file__).resolve().parent
SHOTS = HERE.parent / "target/shots"
# Another one for a second test server on this computer.
URL = os.environ.get("ELEMENT_URL", "http://localhost:18081")


def new_account(name):
    """A new account; the name is the password too."""
    name = f"{name}{time.time_ns() // 1_000_000}"
    subprocess.run(
        ["docker", "compose", "--env-file", "data/env", "exec", "-T", "synapse",
         "register_new_matrix_user", "-u", name, "-p", name, "--no-admin",
         "-c", "/data/homeserver.yaml", "http://localhost:8008"],
        cwd=HERE, check=True, stdout=subprocess.DEVNULL)
    return name


class Element:
    """One browser with one login. Camera and microphone are made up."""

    def __init__(self, playwright, *more):
        self.browser = playwright.chromium.launch(
            executable_path="/usr/bin/chromium",
            args=["--use-fake-device-for-media-stream", "--use-fake-ui-for-media-stream",
                  "--autoplay-policy=no-user-gesture-required", *more])
        self.context = self.browser.new_context(
            viewport={"width": 1280, "height": 900}, locale="en-GB",
            permissions=["camera", "microphone", "notifications"])
        self.page = self.context.new_page()
        self.console = []
        self.page.on("console", lambda m: self.console.append(m.text))

    def shot(self, name):
        SHOTS.mkdir(parents=True, exist_ok=True)
        self.page.screenshot(path=SHOTS / f"element-{name}.png")

    def login(self, user, password):
        page = self.page
        page.goto(f"{URL}/#/login")
        page.get_by_label("Username").fill(user)
        page.get_by_label("Password", exact=True).fill(password)
        page.get_by_role("button", name="Sign in", exact=True).click()
        page.locator(".mx_MatrixChat").wait_for(timeout=60_000)

    def close(self):
        self.browser.close()


class Shell:
    """Our own client (crates/client/examples/shell.rs)."""

    count = 0
    # Tests that answer requests of the pages wait with Playwright instead.
    pause = staticmethod(time.sleep)

    def __init__(self, user, password):
        program = HERE.parent / "crates/target/x86_64-unknown-linux-gnu/debug/examples/shell"
        if not program.exists():
            program = HERE.parent / "crates/target/debug/examples/shell"
        Shell.count += 1
        self.log = SHOTS / f"shell-{Shell.count}.log"
        SHOTS.mkdir(parents=True, exist_ok=True)
        self.out = open(self.log, "w")
        self.process = subprocess.Popen([program, user, password], stdin=subprocess.PIPE,
                                        stdout=self.out, stderr=self.out, text=True)
        self.seen = 0

    def tell(self, line):
        self.process.stdin.write(line + "\n")
        self.process.stdin.flush()

    def expect(self, text, seconds=30):
        """Wait for a line with this text after the last one that was found."""
        end = time.time() + seconds
        while time.time() < end:
            lines = self.log.read_text().splitlines()
            for i in range(self.seen, len(lines)):
                if text in lines[i]:
                    self.seen = i + 1
                    return lines[i]
            self.pause(0.1)
        raise TimeoutError(f"no {text!r} in\n{self.log.read_text()}")


def playwright():
    return sync_playwright()
