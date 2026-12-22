#!/usr/bin/env bash
# Build, flash over J-Link and log the output until the run is done.
#
# Usage: ./run.sh LOG [TIMEOUT_S]
#
# The firmware is configured at build time through MODEM_* variables, see README.md.
set -euo pipefail

log=${1:?usage: ./run.sh LOG [TIMEOUT_S]}
timeout=${2:-300}
cd "$(dirname "${BASH_SOURCE[0]}")"
elf=target/thumbv7em-none-eabihf/release/modem-throughput

cargo build --release

work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
cp "$elf" "$work/firmware.elf"
printf '%s\n' "loadfile $work/firmware.elf" r g exit > "$work/flash.jlink"
JLinkExe -NoGui 1 -Device STM32L4R7ZI -If SWD -Speed 4000 -AutoConnect 1 -ExitOnError 1 \
  -CommandFile "$work/flash.jlink" > "$work/flash.log" || { cat "$work/flash.log"; exit 1; }

echo "wait DONE|PANIC $timeout" > "$work/script"
../../../factory-test/modem-test/scripts/at-bridge.py --script "$work/script" --log "$log"
