#!/usr/bin/env python3
"""What takes the space in a store: store_content.py <flash file>. Prints no secrets."""
import sys
from collections import defaultdict
from pathlib import Path

from restart import flash_log

entries, generation, _ = flash_log(Path(sys.argv[1]))
count, size = defaultdict(int), defaultdict(int)
for key, value in entries.items():
    table = key.split("\0")[0]
    count[table] += 1
    size[table] += len(key.encode()) + len(value) + 8
for table in sorted(size, key=size.get, reverse=True):
    print(f"{table:14} {count[table]:5} entries {size[table]:9} bytes, {size[table] // count[table]} each")
print(f"{sum(size.values())} bytes, generation {generation}")
