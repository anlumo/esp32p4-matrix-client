#!/usr/bin/env python3
"""Reset the board and record its console: console.py <seconds> <logfile> [fifo]

Lines written to the fifo go to the board (`tap X Y`, see src/remote.rs). Opening
the port resets the board, so keep one recorder running for a whole test. Needs
pyserial; the Python of ESP-IDF has it.
"""
import os
import subprocess
import sys
import time
from pathlib import Path

import serial

# Only with a reservation, because opening the port restarts the board.
if subprocess.run([Path(__file__).with_name("board.sh"), "check"]).returncode:
    sys.exit(1)

seconds, logfile = float(sys.argv[1]), sys.argv[2]
fifo = None
if len(sys.argv) > 3:
    if not os.path.exists(sys.argv[3]):
        os.mkfifo(sys.argv[3], 0o600)
    # Opened for both directions, so that it does not end with its first writer.
    fifo = os.open(sys.argv[3], os.O_RDWR | os.O_NONBLOCK)

port = serial.Serial()
port.port = os.environ.get("PORT", "/dev/ttyACM0")
port.baudrate = 115200
port.timeout = 0.05
port.dtr = False
port.rts = False
port.open()
port.rts = True  # reset
time.sleep(0.2)
port.rts = False
end = time.time() + seconds
with open(logfile, "wb") as log:
    while time.time() < end:
        data = port.read(4096)
        if data:
            log.write(data)
            log.flush()
        if fifo is not None:
            try:
                port.write(os.read(fifo, 256))
            except BlockingIOError:
                pass
