#!/usr/bin/env python3
"""Where a core of the board spends its time (src/remote/profile.rs). Test builds only.

  profile.py <ip> <core 0|1> <seconds> [elf]
  profile.py <file with an answer of the board> [elf]
"""
import bisect
import collections
import pathlib
import subprocess
import sys

ROOT = pathlib.Path(__file__).parent.parent
ELF = ROOT / "target/riscv32imafc-esp-espidf/release/esp32p4-matrix"


def symbols(elf):
    """Start, end and name of all functions, sorted."""
    nm = max(pathlib.Path.home().glob(".espressif/tools/riscv32-esp-elf/*/*/bin/riscv32-esp-elf-nm"))
    out = subprocess.run([nm, "-nSC", elf], capture_output=True, text=True, check=True).stdout
    for line in out.splitlines():
        parts = line.split(" ", 3)
        if len(parts) == 4 and parts[0] and parts[2] in "tTwW":
            yield int(parts[0], 16), int(parts[0], 16) + int(parts[1], 16), parts[3]


def main():
    source, *rest = sys.argv[1:]
    if pathlib.Path(source).exists():
        answer = pathlib.Path(source).read_text()
    else:
        core, seconds, *rest = rest
        sys.path.insert(0, str(ROOT / "testserver"))
        from test_board import Display

        display = Display(source)
        display.board.s.settimeout(int(seconds) + 20)
        answer = display.call(f"profile {core} {seconds}")
    known = list(symbols(rest[0] if rest else ELF))
    starts = [start for start, _, _ in known]

    def name_of(address):
        i = bisect.bisect(starts, address) - 1
        if i >= 0 and address < known[i][1]:
            return known[i][2]
        # The ROM has no names here: memset, memcpy and what the compiler needs.
        return f"ROM {address & ~0xff:x}" if address >> 20 == 0x4FC else f"{address:x}"

    tasks, functions, total = collections.Counter(), collections.Counter(), 0
    callers = collections.Counter()
    for item in answer.split():
        try:
            task, address, caller, count = item.rsplit(":", 3)
            address, caller, count = int(address, 16), int(caller, 16), int(count)
        except ValueError:
            sys.exit(answer)
        name = name_of(address)
        total += count
        tasks[task] += count
        functions[task, name] += count
        if address >> 20 in (0x4FC, 0x4FF):
            callers[task, name, name_of(caller)] += count
    print(f"{total} samples")
    for task, count in tasks.most_common(9):
        print(f"\n{task}: {count / total:.1%}")
        mine = [(c, n) for (t, n), c in functions.items() if t == task]
        for c, name in sorted(mine, reverse=True)[:16]:
            if c / total >= 0.003:
                print(f"  {c / total:6.1%} {name[:110]}")
    print("\nWho calls what is in the ROM and in the internal memory:")
    for (task, name, caller), c in callers.most_common(40):
        print(f"  {c / total:6.1%} {task}: {name[:40]} from {caller[:100]}")


if __name__ == "__main__":
    main()
