# Sourced by dry-run.sh and remove.sh in Recovery. Unlocks the FileVault volumes,
# unmounts the main container (never forced) and blocks remounting.
# target.conf comes from setup.sh and says which container and driver to work on.
SAVE=private/var/root/.apfs-purge-jumpstart
TOOL="$HERE/apfs-purge-jumpstart"
die() { echo "Stopped: $*" >&2; exit 1; }
info() { diskutil info -plist "$1" | plutil -extract "$2" raw -o - -; }
locked() { [ "$(info "$1" Locked)" = true ]; }
unlock() { printf %s "$2" | diskutil apfs unlockVolume "$1" ${3:+-user "$3"} -nomount -stdinpassphrase; }
CONTAINER= DATA= SHA= SAVED=
[ -f "$HERE/target.conf" ] || die "no target.conf; run setup.sh in macOS first"
. "$HERE/target.conf"
[ -n "$CONTAINER" ] && [ -n "$DATA" ] && [ -n "$SHA" ] || die "target.conf is incomplete; run setup.sh again"

# encrypted: list the UUIDs of all FileVault volumes in $disk.
encrypted() {
  plist=$(diskutil apfs list -plist "$disk")
  i=0
  while uuid=$(printf %s "$plist" | plutil -extract "Containers.0.Volumes.$i.APFSVolumeUUID" raw -o - - 2>/dev/null); do
    on=$(printf %s "$plist" | plutil -extract "Containers.0.Volumes.$i.FileVault" raw -o - -)
    if [ "$on" = true ]; then echo "$uuid"; fi
    i=$((i + 1))
  done
  [ "$i" -gt 0 ]
}
typed=
savedpass=()
# Unlock with the saved passphrase if there is one, then the last one typed, then ask.
unlock_volume() {
  locked "$1" || return 0
  n=0
  for v in $SAVED; do
    if [ "$v" = "$1" ] && [ -n "${savedpass[$n]-}" ] && unlock "$1" "${savedpass[$n]}" "$1"; then return 0; fi
    n=$((n + 1))
  done
  if [ -n "$typed" ] && unlock "$1" "$typed"; then return 0; fi
  for try in 1 2 3; do
    printf 'Password for "%s" (for macOS volumes, your login password): ' "$(info "$1" VolumeName)" > /dev/tty
    IFS= read -rs typed < /dev/tty
    echo > /dev/tty
    if unlock "$1" "$typed"; then return 0; fi
  done
  die "could not unlock $1"
}

# confirm WORD TEXT: succeed only if WORD is typed.
confirm() {
  printf '\n%s\nType %s to go ahead, or anything else to stop: ' "$2" "$1" > /dev/tty
  IFS= read -r answer < /dev/tty
  [ "$answer" = "$1" ]
}
# Needs external power. Asks if this Recovery cannot tell.
power() {
  source=$(pmset -g batt 2>/dev/null) || source=
  case "$source" in
    *"'AC Power'"*) echo "On external power" ;;
    *"'Battery Power'"*) die "plug in the charger first" ;;
    *) confirm POWER "Cannot read the power source. Is the charger plugged in and charging?" || die "plug in the charger first" ;;
  esac
}
# Prevent sleep while the blocker runs. Call after prepare.
awake() {
  caffeinate -dims -w "$holder" > /dev/null 2>&1 &
  waker=$!
  sleep 1
  if kill -0 "$waker" 2>/dev/null; then echo "Sleep is prevented"
  else
    confirm AWAKE "Cannot prevent sleep. Will you stay here and press Shift every minute until it ends?" ||
      die "could not prevent sleep"
  fi
}
# state: report what is on the disk now. Reads only.
state() { "$TOOL" inspect "$store"; }

# Sets disk, store and holder.
prepare() {
disk=$(info "$DATA" APFSContainerReference)
store=$(info "$DATA" APFSPhysicalStores.0.APFSPhysicalStore)
[ "$(diskutil apfs list -plist "$disk" | plutil -extract Containers.0.APFSContainerUUID raw -o - -)" = "$CONTAINER" ] ||
  die "unexpected container"
# Stop before touching anything if this is the running macOS.
if mount | grep -q "^/dev/${disk}s[0-9s]* on / "; then die "this is the running macOS; use Recovery"; fi
if mount | grep -q "^/dev/${disk}s[0-9s]* on /System/Volumes/Data "; then die "Data is in use by the running macOS"; fi
echo "Container $disk on $store"
vaults=$(encrypted) || die "could not list the volumes in $disk"
busy=
for v in $vaults; do if locked "$v"; then busy=1; fi; done
if mount | grep -q "^/dev/${disk}s"; then busy=1; fi
# Mount nothing if everything is already unlocked and unmounted, as it is when
# continuing right after a stopped removal.
if [ -n "$busy" ]; then
  # A blocker left by a stopped removal would prevent reading saved passphrases.
  ps -axo pid=,command= | awk -v t="$TOOL hold " 'index($0, t) && !/awk/ {print $1}' |
    while read -r pid; do kill "$pid" || true; done
  if [ -n "$SAVED" ]; then
    unlock_volume "$DATA"
    mp=$(info "$DATA" MountPoint)
    if [ -z "$mp" ]; then
      diskutil mount readOnly "$DATA"
      mp=$(info "$DATA" MountPoint)
    fi
    for v in $SAVED; do savedpass+=("$(cat "$mp/$SAVE/$v" 2>/dev/null || true)"); done
  fi
  # Unmounting a mounted FileVault volume locks it again, so unmount first and
  # then unlock whatever is locked, without mounting.
  cd /
  diskutil unmountDisk "$disk" || die "a volume is in use; not forcing it"
  for v in $vaults; do unlock_volume "$v"; done
fi
unset typed savedpass
for v in $vaults; do
  if locked "$v"; then die "$v is still locked"; fi
done
if mount | grep "^/dev/${disk}s"; then die "a volume is still mounted"; fi
echo "All FileVault volumes unlocked and unmounted"
# Keep macOS from remounting the volumes, even if the tool stops early.
( trap '' INT HUP; exec "$TOOL" hold "$store" > /dev/null 2>&1 ) &
holder=$!
trap 'kill "$holder" 2>/dev/null || true' EXIT
sleep 2
kill -0 "$holder" 2>/dev/null || die "could not block mounts"
}

# logged NAME: run main, keeping a log next to the scripts to read after rebooting.
logged() {
log="$1.log"
( : > "$log" ) 2>/dev/null || die "cannot write $log"
# Not in an || or if: bash ignores set -e inside those.
set +e
# tee outlives Ctrl-C and a closed window, so the tool never loses its output.
( set -e; date; sw_vers; main ) 2>&1 | ( trap '' INT TERM HUP; exec tee "$log" )
status=${PIPESTATUS[0]}
echo "exit $status" >> "$log"
sync
echo "Log saved to $log"
exit "$status"
}
