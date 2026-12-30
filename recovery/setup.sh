#!/bin/bash
# Run in normal macOS, before going to Recovery:
#   sudo ./recovery/setup.sh FOLDER [DISK]
# FOLDER is on a volume Recovery can read without a password and that is outside
# the container being changed, such as a USB drive formatted as APFS.
# DISK is the APFS container to work on. The default is the running macOS.
#
# Creates FOLDER/jumpstart with the tool, the Recovery scripts, a guide and
# target.conf, which pins the container and driver the scripts may touch.
# Passphrases of extra encrypted volumes (such as a Nix Store) that are in the
# System keychain are saved root-only on the FileVault Data volume.
set -euo pipefail
die() { echo "Stopped: $*" >&2; exit 1; }
HERE=$(cd "$(dirname "$0")" && pwd)
[ $# -ge 1 ] && [ $# -le 2 ] || die "use: sudo $0 FOLDER [DISK]"
DEST=$(cd "$1" && pwd) || die "no folder $1"
SAVE=private/var/root/.apfs-purge-jumpstart
for TOOL in "$HERE/../result/bin/apfs-purge-jumpstart" "$HERE/../target/release/apfs-purge-jumpstart" ''; do
  if [ -x "$TOOL" ]; then break; fi
done
[ -n "$TOOL" ] || die "build the tool first (nix build, or cargo build --release)"

info() { diskutil info -plist "$1" | plutil -extract "$2" raw -o - -; }
disk=${2:-$(info / APFSContainerReference)}
disk=${disk#/dev/}
plist=$(diskutil apfs list -plist "$disk") || die "$disk is not an APFS container"
field() { printf %s "$plist" | plutil -extract "Containers.0.$1" raw -o - - 2>/dev/null; }
CONTAINER=$(field APFSContainerUUID)
store=$(field PhysicalStores.0.DeviceIdentifier)
[ -r "/dev/r$store" ] || die "cannot read $store; run with sudo from a terminal with Full Disk Access"

dev=$(df "$DEST" | awk 'NR==2 {print $1}')
[ "$(info "$dev" APFSContainerReference 2>/dev/null)" != "$disk" ] || die "$DEST is in the container being changed; use another drive"
[ "$(info "$dev" FileVault 2>/dev/null)" != true ] || die "$DEST is on a FileVault volume; Recovery could not read it"

report=$("$TOOL" inspect "$store") || die "could not inspect $store"
echo "$report"
SHA=$(printf '%s\n' "$report" | awk '/^SHA-256 / {print $2}')
[ -n "$SHA" ] || die "no driver found, so there is nothing to remove"

# Extra encrypted volumes have no role. System and Data use the login password.
DATA= vault= extra=
i=0
while uuid=$(field "Volumes.$i.APFSVolumeUUID"); do
  role=$(field "Volumes.$i.Roles.0") || role=
  encrypted=$(field "Volumes.$i.FileVault")
  if [ "$role" = Data ]; then
    [ -z "$DATA" ] || die "more than one Data volume in $disk; these scripts support one macOS per container"
    DATA=$uuid vault=$encrypted
  elif [ -z "$role" ] && [ "$encrypted" = true ]; then extra="$extra $uuid"
  fi
  i=$((i + 1))
done
[ -n "$DATA" ] || die "no Data volume in $disk"

SAVED=
for uuid in $extra; do
  name=$(info "$uuid" VolumeName)
  keychain=/Library/Keychains/System.keychain
  pass=$(security find-generic-password -a "$name" -w "$keychain" 2>/dev/null) ||
    pass=$(security find-generic-password -s "$name" -w "$keychain" 2>/dev/null) || pass=
  mp=$(info "$DATA" MountPoint)
  if [ -n "$pass" ] && [ "$vault" = true ] && [ -n "$mp" ] &&
    printf %s "$pass" | diskutil apfs unlockVolume "$uuid" -user "$uuid" -verify -stdinpassphrase > /dev/null; then
    ( umask 077; mkdir -p "$mp/$SAVE"; rm -f "$mp/$SAVE/$uuid"; printf %s "$pass" > "$mp/$SAVE/$uuid" )
    SAVED="$SAVED $uuid"
    echo "Saved the passphrase for \"$name\". Delete $mp/$SAVE when finished."
  else
    echo "You will have to type the passphrase for \"$name\" in Recovery. Have it ready."
  fi
  unset pass
done

out="$DEST/jumpstart"
mkdir -p "$out"
cp -L "$TOOL" "$out/tool.new"
mv -f "$out/tool.new" "$out/apfs-purge-jumpstart"
cp "$HERE/prepare.sh" "$HERE/dry-run.sh" "$HERE/remove.sh" "$out/"
guide=$(cat "$HERE/GUIDE.txt")
printf '%s\n' "${guide//@DIR@/$out}" > "$out/GUIDE.txt"
printf '%s\n' "CONTAINER=$CONTAINER" "DATA=$DATA" "SHA=$SHA" "SAVED=\"$SAVED\"" > "$out/target.conf"
chmod 755 "$out/apfs-purge-jumpstart" "$out/dry-run.sh" "$out/remove.sh"
sync
echo "Ready. Copy $out/GUIDE.txt to your phone, then follow it in Recovery."
