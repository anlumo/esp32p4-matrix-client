#!/usr/bin/env bash
# Build the firmware and write it to the board: ./tools/flash.sh [cargo options]
#
# Writes the partition table (0x9000) and the app (0x10000), nothing else. The
# bootloader from the factory stays, and so do the settings in NVS. Reserve the board
# first: ./tools/board.sh take 30 "what for".
#
# Without the feature `remote` this is the user's firmware, with their login. Only the
# main checkout may install that.
set -euo pipefail
cd "$(dirname "$0")/.."
APP_MAX=$((0xF00000))

test_build=false
[[ " $* " == *remote* ]] && test_build=true
if ! $test_build && [[ $(git rev-parse --absolute-git-dir) != $(git rev-parse --path-format=absolute --git-common-dir) ]]; then
    echo "a worktree may only install test builds: --features remote" >&2
    exit 1
fi
tools/board.sh check

. ~/esp/esp-idf-6.0.2/export.sh > /dev/null 2>&1
cargo build --release "$@"
out=target/flash
mkdir -p $out
elf=target/riscv32imafc-esp-espidf/release/esp32p4-matrix
esptool.py --chip esp32p4 elf2image --flash-mode dio --flash-freq 80m --flash-size 32MB \
    $elf --output $out/app.bin > /dev/null
python "$IDF_PATH/components/partition_table/gen_esp32part.py" -q --offset 0x9000 \
    --flash-size 32MB partitions.csv $out/partitions.bin
size=$(stat -c %s $out/app.bin)
name=$(dd if=$out/app.bin bs=1 skip=80 count=32 2>/dev/null | tr -d '\0')
echo "image $name, $((size / 1024)) KB"
[[ $name == esp32p4-matrix ]] || { echo "this is not our image"; exit 1; }
((size <= APP_MAX)) || { echo "the image does not fit its partition"; exit 1; }

tools/board.sh write $out/app.bin $out/partitions.bin
$test_build || tools/board.sh save $out/app.bin $out/partitions.bin
