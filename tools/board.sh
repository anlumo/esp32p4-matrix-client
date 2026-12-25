#!/usr/bin/env bash
# There is one display and several worktrees. Whoever wants to use it reserves it:
#
#   board.sh take <minutes> <what for>   wait (up to 9 minutes) and reserve it
#   board.sh release                     put the user's firmware back, let others in
#   board.sh status                      who has it
#
# flash.sh, console.py and remote.py refuse to work without a reservation; each use
# extends it to at least 20 minutes. For them:
#
#   board.sh check                       fail unless this worktree has reserved it
#   board.sh write <app> <partitions>    write both images
#   board.sh save <app> <partitions>     what `release` puts back
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
dir=${XDG_CACHE_HOME:-$HOME/.cache}/p4matrix-board
lease=$dir/lease
PORT=${PORT:-/dev/ttyACM0}
BOARD_MAC=${BOARD_MAC:-e8:f6:0a:ee:9c:de}
mkdir -p "$dir"
exec 9> "$dir/lock"

# owner, end and purpose; the owner is empty when the board is free
read_lease() {
    owner='' until=0 purpose=''
    if [[ -f $lease ]]; then
        { read -r owner; read -r until; read -r purpose; } < "$lease" || true
        ((until > $(date +%s))) || owner=''
    fi
}

write_lease() { printf '%s\n%s\n%s\n' "$root" "$1" "$2" > "$lease"; }

check() {
    flock 9
    read_lease
    if [[ $owner != "$root" ]]; then
        echo "The board is not reserved for $root (${owner:-nobody} has it). Use tools/board.sh take." >&2
        exit 1
    fi
    local least=$(($(date +%s) + 1200))
    ((until >= least)) || write_lease "$least" "$purpose"
    flock -u 9
}

# Only our own recorder may be ended to get the port.
free_port() {
    local pid
    for pid in $(fuser "$PORT" 2> /dev/null); do
        if tr '\0' ' ' < "/proc/$pid/cmdline" | grep -q "tools/console.py"; then
            kill "$pid"
            sleep 1
        fi
    done
    if fuser "$PORT" 2> /dev/null; then
        echo "$PORT is in use" >&2
        exit 1
    fi
}

write() {
    . ~/esp/esp-idf-6.0.2/export.sh > /dev/null 2>&1
    free_port
    local id
    id=$(esptool.py --chip esp32p4 --port "$PORT" --after no-reset flash-id 2>&1) || { echo "$id"; exit 1; }
    [[ ${id,,} == *"${BOARD_MAC,,}"* ]] || { echo "another board is connected" >&2; exit 1; }
    esptool.py --chip esp32p4 --port "$PORT" --baud 2000000 write-flash \
        --flash-mode keep --flash-freq keep --flash-size keep \
        0x9000 "$2" 0x10000 "$1" | grep -aE "Hash|Wrote|rror"
}

case ${1:-} in
take)
    minutes=${2:?minutes} purpose_new=${3:?what for}
    end=$((SECONDS + 540))
    while :; do
        flock 9
        read_lease
        if [[ -z $owner || $owner == "$root" ]]; then
            write_lease $(($(date +%s) + minutes * 60)) "$purpose_new"
            echo "The board is reserved for $root, $minutes minutes."
            exit 0
        fi
        flock -u 9
        if ((SECONDS >= end)); then
            echo "Still used by $owner until $(date -d "@$until" +%H:%M): $purpose" >&2
            exit 1
        fi
        sleep 5
    done
    ;;
release)
    check
    write "$dir/user/app.bin" "$dir/user/partitions.bin"
    flock 9
    rm -f "$lease"
    echo "The user's firmware is back and the board is free."
    ;;
status)
    read_lease
    if [[ -n $owner ]]; then
        echo "$owner until $(date -d "@$until" +%H:%M): $purpose"
    else
        echo "free"
    fi
    ;;
check) check ;;
write)
    check
    write "${2:?app}" "${3:?partitions}"
    ;;
save)
    mkdir -p "$dir/user"
    cp "${2:?app}" "$dir/user/app.bin"
    cp "${3:?partitions}" "$dir/user/partitions.bin"
    ;;
*)
    sed -n '2,/^set /p' "$0" | sed '$d;s/^# \{0,1\}//'
    exit 2
    ;;
esac
