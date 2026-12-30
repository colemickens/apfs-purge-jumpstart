#!/bin/bash
# Run in Recovery's Terminal. REALLY removes the Jumpstart driver.
#   remove.sh            check everything, ask, then remove
#   remove.sh resume     finish a removal that stopped partway
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
. "$HERE/prepare.sh"
name="$HERE/remove-$(date +%Y%m%d-%H%M%S)"
mode=${1-}
case "$mode" in
  '') backup="$name.backup" ;;
  resume)
    backup=$(ls -t "$HERE"/remove-*.backup 2>/dev/null | head -1) || true
    [ -n "$backup" ] || die "no remove-*.backup here; no removal got as far as writing" ;;
  *) die "use: remove.sh [resume]" ;;
esac

# Every ending goes through one of these three. Only "finished" claims success,
# and only "untouched" says restarting is safe. Both follow what is on the disk.
finished() {
  report=$(state) || unfinished
  echo "$report"
  case "$report" in *"No driver referenced"*) ;; *) unfinished ;; esac
  case "$report" in *WARNING*) unfinished ;; esac
  echo "REMOVAL COMPLETE. Restart into macOS."
  exit 0
}
untouched() {
  echo "NOT REMOVED. Nothing was changed. It is safe to restart."
  exit 1
}
unfinished() {
  # The checkpoint pointer is cleared first, so if the latest checkpoint still has
  # the driver and block zero agrees, nothing was changed.
  report=$(state) || report=
  case "$report" in
    *WARNING*) ;;
    *"SHA-256 "*) untouched ;;
  esac
  trap - EXIT # keep blocking mounts
  echo "NOT FINISHED. Do NOT start macOS. Leave this Mac on, keep the backup, and run: remove.sh resume"
  exit 1
}
continue_removal() {
  report=$("$TOOL" resume "$store" --backup "$backup" 2>&1) || { echo "$report"; unfinished; }
  echo "$report"
  case "$report" in
    *"Nothing was cleared"*) untouched ;;
    *"Nothing left to do"*) finished ;;
  esac
  confirm RESUME "This finishes the removal that stopped partway." || unfinished
  "$TOOL" resume "$store" --backup "$backup" --apply "$CONTAINER" || unfinished
  finished
}
main() {
power
prepare
awake
# Ctrl-C and a closed window are ignored while writing, because stopping between
# writes is the main hazard.
if [ "$mode" = resume ]; then trap '' INT TERM HUP; continue_removal; fi
confirm REMOVE "This changes the real disk. It repeats every check first, then writes." ||
  { echo "Stopped. This run changed nothing."; exit 1; }
trap '' INT TERM HUP
if "$TOOL" remove "$store" --apply "$CONTAINER" --sha256 "$SHA" --backup "$backup"; then finished; fi
if [ -e "$backup" ]; then
  echo "It stopped after creating the backup. Checking how far it got."
  continue_removal
fi
# This run stopped before writing, but an earlier one may have written.
unfinished
}
logged "$name"
