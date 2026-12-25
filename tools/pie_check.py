#!/usr/bin/env python3
"""Runs the vector kernels of vendor/vp8-decoder/src/pie.S on a PC, instruction by
instruction, and compares them with simple versions of the same functions.

  . ~/esp/esp-idf-6.0.2/export.sh; tools/pie_check.py [rounds]

The rules of the instructions are from the technical reference manual of the ESP32-P4,
chapter 4. The board itself is tested with `tools/remote.py <ip> decode`.
"""
import random
import re
import subprocess
import sys
import tempfile
from pathlib import Path

SOURCE = Path(__file__).resolve().parent.parent / "vendor/vp8-decoder/src/pie.S"
ARCH = "-march=rv32imafc_zicsr_zifencei_xespv -mabi=ilp32f".split()
MASK = 0xFFFFFFFF


def s8(v):
    return (v & 255) - 256 if v & 128 else v & 255


def s32(v):
    return (v & MASK) - (1 << 32) if v & 0x80000000 else v & MASK


def clamp(v, low, high):
    return max(low, min(high, v))


class Machine:
    def __init__(self):
        with tempfile.TemporaryDirectory() as folder:
            object_file = Path(folder) / "pie.o"
            subprocess.run(["riscv32-esp-elf-gcc", *ARCH, "-c", SOURCE, "-o", object_file], check=True)
            text = subprocess.run(
                ["riscv32-esp-elf-objdump", "-d", "-M", "no-aliases", object_file],
                capture_output=True, text=True, check=True).stdout
        self.functions, code = {}, None
        for line in text.splitlines():
            if line.startswith("Disassembly"):
                code = {}
            elif start := re.match(r"[0-9a-f]+ <(vp8_\w+)>:", line):
                code = self.functions[start[1]] = {}
            elif found := re.match(r"\s+([0-9a-f]+):\t([0-9a-f ]+?)\s*\t(\S+)\s*([^<#]*)", line):
                size = len(found[2].replace(" ", "")) // 2
                words = [w.strip() for w in found[4].split(",") if w.strip()]
                op = found[3]
                if op.startswith("c."):
                    op = op[2:]
                    if op in ("add", "sub", "addi", "slli"):
                        words.insert(1, words[0])
                    elif op in ("mv", "li"):
                        op = "add" if op == "mv" else "addi"
                        words.insert(1, "zero")
                code[int(found[1], 16)] = (size, op, words)
        self.memory = bytearray(1 << 16)

    def call(self, name, *arguments):
        """Returns the number of instructions."""
        x = {r: random.getrandbits(32) for r in
             "t0 t1 t2 t3 t4 t5 t6 a0 a1 a2 a3 a4 a5 a6 a7".split()}
        x["zero"] = 0
        for i, argument in enumerate(arguments):
            x[f"a{i}"] = argument & MASK
        q = [bytearray(random.randbytes(16)) for _ in range(8)]
        acc = [0] * 16
        sar, sar_byte = random.randrange(32), random.randrange(16)
        memory, code = self.memory, self.functions[name]
        at, count = min(code), 0

        def number(word):
            return x[word] if word in x else int(word, 0)

        def move(register, step):
            x[register] = (x[register] + number(step)) & MASK

        def aligned(register, size=16):
            address = x[register] & -size
            assert 64 <= address < len(memory) - 64, (name, hex(address))
            return address

        def each(f, a, b):
            return bytearray(f(m, n) & 255 for m, n in zip(a, b))

        while True:
            size, op, w = code[at]
            at += size
            count += 1
            assert count < 100_000, name
            if op == "ret" or (op == "jr" and w == ["ra"]) or (op == "jalr" and w[0] == "zero"):
                return count
            r = [int(v[1]) if re.fullmatch(r"q\d", v) else None for v in w]
            if op.startswith("esp."):
                op = op[4:]
                if op in ("vld.128.ip", "vld.128.xp"):
                    a = aligned(w[1])
                    q[r[0]] = memory[a:a + 16]
                    move(w[1], w[2])
                elif op == "ld.128.usar.ip":
                    sar_byte = x[w[1]] & 15
                    a = aligned(w[1])
                    q[r[0]] = memory[a:a + 16]
                    move(w[1], w[2])
                elif op in ("vst.128.ip", "vst.128.xp"):
                    a = aligned(w[1])
                    memory[a:a + 16] = q[r[0]]
                    move(w[1], w[2])
                elif m := re.fullmatch(r"v(ld|st)\.([lh])\.64\.[ix]p", op):
                    a, half = aligned(w[1], 8), 8 * (m[2] == "h")
                    if m[1] == "ld":
                        q[r[0]][half:half + 8] = memory[a:a + 8]
                    else:
                        memory[a:a + 8] = q[r[0]][half:half + 8]
                    move(w[1], w[2])
                elif op == "vldbc.8.ip":
                    q[r[0]] = bytearray([memory[x[w[1]]]] * 16)
                    move(w[1], w[2])
                elif op == "src.q":
                    q[r[0]] = (q[r[1]] + q[r[2]])[sar_byte:sar_byte + 16]
                elif op == "srci.2q":
                    both = (q[r[1]] + q[r[0]])[int(w[2]) + 1:]
                    both += bytes(32 - len(both))
                    q[r[1]], q[r[0]] = both[:16], both[16:]
                elif op == "xorq":
                    q[r[0]] = each(lambda a, b: a ^ b, q[r[1]], q[r[2]])
                elif op == "andq":
                    q[r[0]] = each(lambda a, b: a & b, q[r[1]], q[r[2]])
                elif op == "orq":
                    q[r[0]] = each(lambda a, b: a | b, q[r[1]], q[r[2]])
                elif op == "notq":
                    q[r[0]] = bytearray(255 - v for v in q[r[1]])
                elif op == "vsub.u8":
                    q[r[0]] = each(lambda a, b: max(a - b, 0), q[r[1]], q[r[2]])
                elif op == "vadd.u8":
                    q[r[0]] = each(lambda a, b: min(a + b, 255), q[r[1]], q[r[2]])
                elif op == "vsub.s8":
                    q[r[0]] = each(lambda a, b: clamp(s8(a) - s8(b), -128, 127), q[r[1]], q[r[2]])
                elif op == "vadd.s8":
                    q[r[0]] = each(lambda a, b: clamp(s8(a) + s8(b), -128, 127), q[r[1]], q[r[2]])
                elif op == "vmax.u8":
                    q[r[0]] = each(max, q[r[1]], q[r[2]])
                elif op == "vcmp.gt.u8":
                    q[r[0]] = each(lambda a, b: 255 * (a > b), q[r[1]], q[r[2]])
                elif op == "vmul.u8":
                    q[r[0]] = each(lambda a, b: min(a * b >> sar, 255), q[r[1]], q[r[2]])
                elif op == "vsrd.8":
                    assert all(v < 8 for v in q[r[2]])
                    q[r[0]] = each(lambda a, b: s8(a) >> b, q[r[1]], q[r[2]])
                elif op == "vsadds.s8":
                    q[r[0]] = bytearray(clamp(s8(v) + s8(x[w[2]]), -128, 127) & 255 for v in q[r[1]])
                elif op == "vsadds.u8":
                    q[r[0]] = bytearray(min(v + (x[w[2]] & 255), 255) for v in q[r[1]])
                elif op == "vssubs.u8":
                    q[r[0]] = bytearray(max(v - (x[w[2]] & 255), 0) for v in q[r[1]])
                elif op == "max.u32.a":
                    x[w[1]] = max(int.from_bytes(q[r[0]][i:i + 4], "little") for i in (0, 4, 8, 12))
                elif op == "mov.s8.qacc":
                    acc = [s8(v) for v in q[r[0]]]
                elif op == "vsmulas.s8.qacc":
                    acc = [a + s8(v) * s8(q[r[1]][int(w[2])]) for a, v in zip(acc, q[r[0]])]
                elif op == "vsmulas.s8.qacc.ld.incp":
                    acc = [a + s8(v) * s8(q[r[3]][int(w[4])]) for a, v in zip(acc, q[r[2]])]
                    a = aligned(w[1])
                    q[r[0]] = memory[a:a + 16]
                    move(w[1], "16")
                elif op == "srcmb.s8.qacc":
                    assert "trunc" not in w, "without saturation"
                    acc = [a >> (x[w[1]] & 31) for a in acc]
                    q[r[0]] = bytearray(clamp(a, -128, 127) & 255 for a in acc)
                elif op == "vzip.8":
                    a, b = q[r[0]], q[r[1]]
                    both = bytearray(v for pair in zip(a, b) for v in pair)
                    q[r[0]], q[r[1]] = both[:16], both[16:]
                elif op == "vunzip.8":
                    both = q[r[0]] + q[r[1]]
                    q[r[0]], q[r[1]] = both[0::2], both[1::2]
                elif op == "vzipt.8":
                    all3 = bytearray(v for three in zip(*(q[i] for i in r)) for v in three)
                    for k, i in enumerate(r):
                        q[i] = all3[16 * k:16 * k + 16]
                elif op == "movi.32.q":
                    k = 4 * int(w[2])
                    q[r[0]][k:k + 4] = x[w[1]].to_bytes(4, "little")
                elif op == "movi.32.a":
                    k = 4 * int(w[2])
                    x[w[1]] = int.from_bytes(q[r[0]][k:k + 4], "little")
                elif op == "movx.w.sar":
                    sar = x[w[0]] & 63
                else:
                    sys.exit(f"no rule for esp.{op} {w}")
            elif op in ("add", "sub"):
                x[w[0]] = (x[w[1]] + x[w[2]] * (1 if op == "add" else -1)) & MASK
            elif op == "addi":
                x[w[0]] = (x[w[1]] + int(w[2], 0)) & MASK
            elif op == "slli":
                x[w[0]] = x[w[1]] << int(w[2], 0) & MASK
            elif op in ("lw", "sw"):
                offset, register = re.fullmatch(r"(-?\d+)\((\w+)\)", w[1]).groups()
                a = x[register] + int(offset)
                assert a % 4 == 0 and 64 <= a < len(memory) - 64, (name, hex(a))
                if op == "lw":
                    x[w[0]] = int.from_bytes(memory[a:a + 4], "little")
                else:
                    memory[a:a + 4] = x[w[0]].to_bytes(4, "little")
            elif op in ("beq", "bne", "blt", "beqz", "bnez"):
                if op.endswith("z"):
                    op, w = op[:-1], [w[0], "zero", w[1]]
                a, b = s32(x[w[0]]), s32(x[w[1]])
                if {"beq": a == b, "bne": a != b, "blt": a < b}[op]:
                    at = int(w[2], 16)
            else:
                sys.exit(f"no rule for {op} {w}")


def picture(size):
    """Smooth places, edges and noise, as each branch of the filters needs."""
    value, out = 128, bytearray()
    for _ in range(size):
        kind = random.randrange(8)
        step = random.randint(-20, 20) if kind < 2 else random.randint(-3, 3)
        value = random.randrange(256) if kind == 7 and random.random() < 0.3 else clamp(value + step, 0, 255)
        out.append(value)
    return out


FILTERS = [[0, 0, 128, 0, 0, 0], [0, -6, 123, 12, -1, 0], [2, -11, 108, 36, -8, 1], [0, -9, 93, 50, -6, 0],
           [3, -16, 77, 77, -16, 3], [0, -6, 50, 93, -9, 0], [1, -8, 36, 108, -11, 2], [0, -1, 12, 123, -6, 0]]
FROM, TO, SMALL, TABLE = 0x1000, 0x4000, 0x7000, 0x8000


def check_prediction(m):
    fx, fy, width = random.randrange(8), random.randrange(8), random.choice((4, 8, 16))
    stride, height = random.choice((48, 64, 336)), random.choice((4, 8, 16))
    m.memory[FROM:FROM + 0x2800] = random.randbytes(0x2800) if random.random() < 0.5 else picture(0x2800)
    source = FROM + 2 * stride + 16 + random.randrange(64)
    to = TO + random.randrange(0, 16, width if width < 16 else 16)
    pixel = lambda x, y: m.memory[source + y * stride + x]

    def one(values, f):
        return clamp(sum(a * b for a, b in zip(values, f)) + 64 >> 7, 0, 255)

    rows = {y: [one([pixel(x + k, y) for k in range(-2, 4)], FILTERS[fx]) if fx else pixel(x, y)
                for x in range(width)] for y in range(-2, height + 3)}
    want = [[one([rows[y + k][x] for k in range(-2, 4)], FILTERS[fy]) if fy else rows[y][x]
             for x in range(width)] for y in range(height)]

    def table(f):
        m.memory[TABLE:TABLE + 48] = bytes(v & 255 for v in f) + bytes(10) + b"\x40" * 16 + b"\x80" * 16
        return TABLE

    guard = bytes(m.memory[TO - 64:TO + stride * 17])
    if fx or fy:
        above, more = (2, 5) if fy else (0, 0)
        first = source - above * stride
        if fx:
            name = f"vp8_pie_horizontal{16 if width == 16 else 8}"
            count = m.call(name, SMALL, first - 2, stride, height + more, table(FILTERS[fx]))
        else:
            count = m.call("vp8_pie_load", SMALL, first, stride, height + more, table(FILTERS[fx]))
        name = f"vp8_pie_{'vertical' if fy else 'store'}{width}"
        count += m.call(name, to, SMALL, stride, height, table(FILTERS[fy]))
    else:
        name = f"vp8_pie_copy{width}"
        count = m.call(name, to, stride, source, stride, height)
    got = [list(m.memory[to + y * stride:to + y * stride + width]) for y in range(height)]
    assert got == want, (name, fx, fy, width, height)
    for y in range(height):
        m.memory[to + y * stride:to + y * stride + width] = \
            guard[64 + to - TO + y * stride:][:width]
    assert m.memory[TO - 64:TO + stride * 17] == guard, f"{name} writes next to the block"
    return f"predict {width}x{height} {'xy' if fx and fy else 'x' if fx else 'y' if fy else 'copy'}", count


def filtered(px, macroblock, edge, inside, high):
    """One segment, as in the RFC 6386, section 15."""
    p3, p2, p1, p0, q0, q1, q2, q3 = px
    near = [(p3, p2), (p2, p1), (p1, p0), (q0, q1), (q1, q2), (q2, q3)]
    if abs(p0 - q0) * 2 + abs(p1 - q1) // 2 > edge or any(abs(a - b) > inside for a, b in near):
        return px
    hev = abs(p1 - p0) > high or abs(q1 - q0) > high
    c = lambda v: clamp(v, -128, 127)
    p2, p1, p0, q0, q1, q2 = (v - 128 for v in (p2, p1, p0, q0, q1, q2))
    a = c((c(p1 - q1) if macroblock or hev else 0) + 3 * (q0 - p0))
    if macroblock and not hev:
        for factor in (27, 18, 9):
            u = c(factor * a + 63 >> 7)
            if factor == 27:
                q0, p0 = c(q0 - u), c(p0 + u)
            elif factor == 18:
                q1, p1 = c(q1 - u), c(p1 + u)
            else:
                q2, p2 = c(q2 - u), c(p2 + u)
    else:
        f1, f2 = c(a + 4) >> 3, c(a + 3) >> 3
        q0, p0 = c(q0 - f1), c(p0 + f2)
        if not macroblock and not hev:
            a = f1 + 1 >> 1
            q1, p1 = c(q1 - a), c(p1 + a)
    return [p3, *(v + 128 for v in (p2, p1, p0, q0, q1, q2)), q3]


def check_edge(m):
    macroblock, stride = random.random() < 0.5, random.choice((16, 48, 320))
    edge, inside, high = random.randrange(194), random.randrange(64), random.randrange(4)
    m.memory[TO:TO + 8 * stride + 64] = bytes(8 * stride + 64)
    segments = [list(picture(8)) for _ in range(16)]
    for i, px in enumerate(segments):
        for k in range(8):
            m.memory[TO + k * stride + i] = px[k]
    m.memory[TABLE:TABLE + 32] = bytes([1, edge, inside, high, 128, 3, 63]) + bytes(9) + bytes([27, 18, 9]) + bytes(13)
    name = f"vp8_pie_{'macroblock' if macroblock else 'subblock'}_edge"
    count = m.call(name, TO + 4 * stride, stride, TABLE)
    for i, px in enumerate(segments):
        got = [m.memory[TO + k * stride + i] for k in range(8)]
        assert got == filtered(px, macroblock, edge, inside, high), (name, px, got, edge, inside, high)
    return name, count


def check_moving(m):
    stride = random.choice((32, 48, 320))
    m.memory[FROM:FROM + 0x3000] = random.randbytes(0x3000)
    before = bytes(m.memory)
    m.call("vp8_pie_transpose16", FROM, stride, SMALL, 16)
    for y in range(16):
        for x in range(16):
            assert m.memory[SMALL + 16 * x + y] == before[FROM + stride * y + x], (x, y)
    count = m.call("vp8_pie_transpose16", SMALL, 16, FROM, stride)
    assert m.memory[FROM:FROM + 0x3000] == before[FROM:FROM + 0x3000]

    first, second = FROM + 4, FROM + 0x1800 - 4
    m.call("vp8_pie_columns_in", first, second, stride, SMALL)
    for y in range(8):
        for x in range(4):
            assert m.memory[SMALL + 16 * x + y] == before[first + stride * y + x]
            assert m.memory[SMALL + 16 * x + y + 8] == before[second + stride * y + x]
    m.call("vp8_pie_columns_out", first, second, stride, SMALL)
    assert m.memory[FROM:FROM + 0x3000] == before[FROM:FROM + 0x3000]

    first, second = FROM + 8, FROM + 0x1800
    m.call("vp8_pie_pairs_in", first, second, stride, SMALL, 12)
    for y in range(12):
        assert m.memory[SMALL + 16 * y:][:8] == before[first + stride * y:][:8]
        assert m.memory[SMALL + 16 * y + 8:][:8] == before[second + stride * y:][:8]
    m.call("vp8_pie_pairs_out", first, second, stride, SMALL, 12)
    assert m.memory[FROM:FROM + 0x3000] == before[FROM:FROM + 0x3000]
    return "vp8_pie_transpose16", count


def check_dc(m):
    stride, dc = random.choice((16, 48)), random.randint(-255, 255)
    m.memory[TO:TO + 256] = random.randbytes(256)
    want = bytearray(m.memory[TO:TO + 256])
    for y in range(4):
        for x in range(4):
            want[4 + stride * y + x] = clamp(want[4 + stride * y + x] + dc, 0, 255)
    count = m.call("vp8_pie_add_dc", TO + 4, stride, dc)
    assert m.memory[TO:TO + 256] == want, dc
    return "vp8_pie_add_dc", count


def check_pack(m):
    m.memory[FROM:FROM + 0x200] = random.randbytes(0x200)
    y, u = m.memory[FROM:FROM + 96], m.memory[FROM + 256:FROM + 304]
    count = m.call("vp8_pie_pack", FROM, FROM + 256, TO, 3)
    want = bytearray(v for i in range(48) for v in (u[i], y[2 * i], y[2 * i + 1]))
    assert m.memory[TO:TO + 144] == want
    return "vp8_pie_pack, 96 pixels", count


def main():
    rounds = int(sys.argv[1]) if len(sys.argv) > 1 else 300
    machine, counts = Machine(), {}
    for _ in range(rounds):
        for check in (check_prediction, check_edge, check_moving, check_dc, check_pack):
            name, count = check(machine)
            counts[name] = max(counts.get(name, 0), count)
    for name, count in sorted(counts.items()):
        print(f"{name}: ok, {count} instructions")


if __name__ == "__main__":
    main()
