# apfs-purge-jumpstart

**A fix for one cause of `diskutil apfs resizeContainer` failing with error 49187 / -69606 when you shrink a Mac's APFS container**, for example to make room for Linux.

```text
Shrinking APFS data structures
APFS Container Resize error code is 49187
Error: -69606: A problem occurred while resizing APFS Container structures
```

Disk Utility shows the same failure as `A problem occurred while resizing APFS Container structures. : (-69606)`.

The cause fixed here is an old Intel EFI driver (`apfs.efi`) embedded in the container, which APFS calls the *EFI Jumpstart*. APFS can't move it out of the space being removed, so the shrink fails even though First Aid finds nothing wrong and the size is within the limits `diskutil` reports. This tool finds the driver and can remove it. It never resizes anything itself.

> [!WARNING]
> **Removal is experimental and can cause data loss or leave a Mac unbootable.** It edits two APFS superblocks in place, then relies on Apple's `fsck_apfs` to free the space. It has completed on one physical Mac, which then booted and shrank normally. Have a tested, independent backup and be prepared to erase and reinstall. Diagnosis is read-only.

## Is this your problem?

The two error codes aren't enough, because other causes produce them too. Check the kernel log soon after a failed shrink:

```sh
/usr/bin/log show --last 30m --style compact --predicate 'process == "kernel" AND (eventMessage CONTAINS "nx_resize" OR eventMessage CONTAINS "block-out prange" OR eventMessage CONTAINS "blocked-out range" OR eventMessage CONTAINS "after eviction")'
```

Look for a line like this:

```text
nx_debug_unfree_blocked_out_range_single_range:3149: disk7 Range 197711958:182 is allocated after eviction!
```

`197711958:182` means 182 blocks of 4,096 bytes, starting at block 197,711,958, were still in use after APFS tried to clear the area. Then compare that with the driver's location:

```sh
sudo ./result/bin/apfs-purge-jumpstart inspect
```

```text
  Header 114864353..114864353 (1 blocks)
  Payload 197711958..197712139 (182 blocks)
```

**It's this problem if the kernel's range matches the `Payload` or `Header` range.** The driver's size can vary by version, so match the location rather than looking for 182. If the ranges don't match, something else is also in the way and removing the driver won't be enough.

| Message | Meaning |
| --- | --- |
| `-69606` | `diskutil`'s general error for a failed APFS container resize |
| `49187` (`0xc023`) | StorageKit's code for this failure. The kernel error underneath is 35, `EAGAIN` |
| `Blocked out range is not free after eviction` | APFS couldn't empty the space being removed |
| `Range START:COUNT is allocated after eviction!` | The exact blocks still in use |
| `49153`, `49212` and other codes with `-69606` | A different underlying error, not the one investigated here |
| `-69521`, `-69850` | The requested size was rejected, which is a different problem |

## Try a smaller shrink first

If you can live with a larger macOS partition, you don't need to remove anything. Keep the new container size above the end of the driver:

```text
minimum size in bytes = (last Payload block + 1) x 4096, plus about 1 GB of margin
```

Use the header block instead if it is higher. The margin is needed because APFS also clears some space below the new end, up to about 180 MB in the cases seen so far. For the example above, that means about 811 GB.

## What has been tested

| | Result |
| --- | --- |
| Removal on a real Mac (M5, macOS 27.3.1, FileVault, sealed system volume) from Recovery | Worked. Exactly 183 blocks freed, all seven volumes passed Apple's check, and macOS booted afterwards |
| Shrinking that Mac's container from 814 GB to 700 GB afterwards | **Worked.** The same request had failed with 49187 / -69606 before. APFS cleared the same block range, this time with `eviction succeeded!` |
| Shrinking a full-size disk image with a stand-in driver at the same blocks | Failed with 49187 / -69606 before removal, worked after |
| Interrupted removal, then `resume` | Worked on disk images |
| The generic `recovery/` scripts | Tested on encrypted disk images. The real removal used an earlier version written for that Mac |
| Other Macs, a macOS update after removal, whether macOS puts the driver back | Not tested |

The [investigation handoff](HANDOFF.md) has the full diagnosis, experiments and boot evidence.

## Similar reports

| Report | What it shows |
| --- | --- |
| [omarchy-mac-installer #337](https://github.com/omacom/omarchy-mac-installer/issues/337) (M4 Air, macOS 27.2.1) | **Probably the same cause.** `Range 80078335:182 is allocated after eviction!` is the same length as the driver here. A clean repair in Recovery didn't help, but a smaller shrink that stayed above that block worked |
| [asahi-installer #448](https://github.com/AsahiLinux/asahi-installer/issues/448) (M1 Pro, macOS 27.0.1) | Same codes, and First Aid didn't help. No kernel log, so the cause is unknown |
| [asahi-installer #115](https://github.com/AsahiLinux/asahi-installer/issues/115) (2022) | Same codes after a clean check. Cause unknown |
| [asahi-installer #43](https://github.com/AsahiLinux/asahi-installer/issues/43) (2022) | Same codes, but a repair fixed it, so probably a different cause |

If yours matches, please open an issue with the kernel's `Range` line, the `inspect` output, your Mac model and macOS version. Remove the container UUID first.

## Build using Nix

The flake pins nixpkgs. The devShell supplies Rust, Cargo, Clippy and rustfmt. The Rust code uses the standard library and macOS CommonCrypto, with no crates to download.

```sh
nix develop
cargo fmt --check
cargo clippy --offline --all-targets -- -D warnings
cargo test --offline
exit
nix flake check
nix build
./result/bin/apfs-purge-jumpstart --help
```

The default package is built for the host architecture. Copy the executable itself if transporting it. The result link points to the build machine's Nix store. Runtime operations rely on the macOS tools diskutil, plutil, mount, fsck_apfs and, for image removal, hdiutil. Missing tools or different output formats may stop the operation. The default devShell and package are defined for aarch64-darwin and x86_64-darwin. Only aarch64-darwin has been tested.

## Read-only inspection

```sh
sudo ./result/bin/apfs-purge-jumpstart inspect
./result/bin/apfs-purge-jumpstart inspect --image /path/to/detached-store.apfs
./result/bin/apfs-purge-jumpstart verify --image /path/to/detached-store.apfs
```

With no explicit target, inspect and verify discover the physical store backing the running root. In Recovery that may be the Recovery environment itself. A positional disk identifier must identify a physical APFS partition such as diskNsM. Raw reads require appropriate macOS permissions, usually root and a terminal with Full Disk Access. Verify also invokes Disk Utility or the filesystem checker. Disk Utility may temporarily unmount volumes during verification.

Image input must be a raw APFS physical store starting at byte zero. A GPT disk, a sparsebundle directory or a compressed DMG cannot be passed directly. Keep images, logs containing identifiers, and backup files outside the flake source directory to prevent Nix from importing them.

## Removal protocol

Running remove with just an explicit target performs a dry run. Try it on a disposable copy first if you can.

```sh
./result/bin/apfs-purge-jumpstart remove --image /path/to/detached-copy.apfs
```

The dry run also opens the target for writing, locks it and flushes it without writing data, so missing write access shows up before a removal. It does not prove that a write succeeds.

Add `--backup NEW_FILE` alone to save the metadata backup during the dry run. It describes that exact checkpoint, so it goes stale once the target is mounted or booted. A later removal always takes its own.

To request a write, the CLI requires the three additional arguments `--apply UUID --sha256 HASH --backup NEW_FILE` in that order. The UUID is the APFS **container** UUID. The hash covers the driver bytes without allocation padding. These arguments constitute confirmation. There is no interactive prompt. The program refuses to overwrite an existing backup. Use a trusted directory on independent storage that remains available after reboot.

- The parser checks 4 KiB APFS superblocks, a contiguous checkpoint descriptor ring, the latest observed checkpoint map and space manager, Jumpstart header, bounded non-overlapping extents, and allocation bits. It supports multiple driver extents and limits payload size to 16 MiB. It does not verify an Apple signature or implement a full filesystem consistency checker.
- Removal requires matching offline superblock state, a native Apple silicon build and an x86-64 EFI driver with a matching APFS version record. Physical devices must be internal Apple Fabric solid-state storage with System and Data roles. Locked, migrating or mounted volumes and the active root container are refused. The utility never unlocks or unmounts a target.
- The program verifies the filesystem, saves and reads back selected original blocks, rechecks the target and obtains an advisory lock before writing. It clears the reference and updates checksums in the current checkpoint and block zero. Older checkpoint records can retain stale references.
- A second read-only check must report exactly the anticipated overallocations. The program then invokes fsck_apfs in affirmative repair mode. This is a general repair operation and could change other metadata. Verification checks for a zero reference, a clean filesystem report, the exact free-count increase and every retired block being free. Split or merged fsck ranges are accepted if they cover exactly the expected blocks.
- Keep the target offline throughout. Avoid concurrent disk changes. If an operation stops after the first write, preserve the output and backup, and use `resume` as described below. Replaying old blocks after repair, remounting or resizing could corrupt unrelated data.

The backup contains the ASCII magic APFSJUMP1, a little-endian u64 record count, then ordered pairs of a little-endian u64 physical block number and 4096 original bytes. The final 64 ASCII characters are a SHA-256 hex digest of the preceding bytes. It includes selected metadata and the driver. It is insufficient to undo arbitrary filesystem repairs or serve as a full disk backup.

## Finishing an interrupted removal

```sh
apfs-purge-jumpstart resume diskNsM --backup FILE                # report only
apfs-purge-jumpstart resume diskNsM --backup FILE --apply UUID   # continue
```

`resume` overlays the backup on the disk to reconstruct the starting state, then classifies what is there now. It only moves forward and never writes old blocks back.

| On disk | Action |
| --- | --- |
| Nothing cleared | None. Start again with `remove` |
| Checkpoint cleared, block zero not | Clear block zero, repair, verify |
| Both cleared, blocks still allocated | Repair, verify |
| Both cleared, allocation records partly changed | Repair again, verify |
| Both cleared, blocks free | Verify |
| Newer checkpoint, both cleared | Repair only if `fsck_apfs -n` reports exactly the driver's blocks, then verify |
| Anything else | Refuse |

Keep `apfs-purge-jumpstart hold diskNsM` running in the background during a device removal and any `resume`. Closing the device after a write otherwise makes macOS remount its volumes. The tool blocks this itself, but only while it is running.

Mounting, locking or booting the target can write a newer checkpoint. The backup then no longer describes the disk, so `resume` relies on the exact-match check above. Still try to finish before leaving Recovery.

## Removing the driver from a Mac's own container

The running macOS can't be changed while it is in use, so this happens in Recovery. The scripts in `recovery/` support Apple silicon Macs with one macOS installation in the container. You need a drive that Recovery can read without a password and that is outside that container, such as a USB drive formatted as APFS.

1. Back up, and build the tool.
2. In macOS, run `sudo ./recovery/setup.sh /Volumes/YOUR_DRIVE`. It finds the driver, records exactly which container and driver may be touched, and copies everything to a `jumpstart` folder on the drive.
3. Copy the `GUIDE.txt` it creates to your phone. It covers the steps, every possible ending, and what to do if something stops.
4. In Recovery, open Terminal and run `dry-run.sh` from that folder. Continue only if it ends with `DRY RUN PASSED`.
5. Run `remove.sh`. On the Mac tested, it took about two and a half minutes.
6. Restart into macOS and run the shrink again.

If the container has other encrypted volumes, such as a Nix Store, setup looks for their passphrases in the System keychain and saves them root-only on the FileVault Data volume. You type any it can't find. Delete the saved copies afterwards.

`recovery/remove.sh` runs the whole removal (checks, typed confirmation, backup, removal, and an offer to resume if it stops). `recovery/remove.sh resume` continues one later. Both write a log beside the script. Logs contain volume UUIDs.

## After the shrink: moving Linux into the free space

Shrinking macOS leaves the free space between macOS and any Linux partitions behind it, where Linux can't simply grow into it. [`aurora-move/`](aurora-move/) is the separate tool that solved this on the Mac above. It moved an Aurora NixOS install's four partitions (Asahi stub, EFI, boot and LUKS root) left and gave root the freed 114 GB, keeping the partition UUIDs and contents. It ran from Recovery, and Linux and macOS both booted afterwards.

**It is not a general tool.** That Mac's disk layout is built in and any other is refused. The published partition UUIDs are placeholders, so it won't run anywhere unchanged. It edits the partition table that macOS also depends on, and moving root has no undo. Treat it as a reference.

## Validation

`tests/image` holds the disposable-image tests. `fixture.py` embeds an inert fake driver in a detached raw store. `interrupt.py` stops removal after each write using a binary built with `--features failpoints`, resumes with the release binary, and requires a result identical to an uninterrupted run. The `failpoints` feature is for tests only.

The automated tests use synthetic metadata and require no physical disk. A separate test with the arm64 Nix package used a 536,829,952-byte detached APFS store, an inert 744,568-byte synthetic PE payload, and Apple's fsck_apfs. The dry run and wrong-hash rejection preserved the file byte-for-byte. Removal reclaimed the header and 182 payload blocks, and a subsequent verification passed. The earlier full-size rehearsal used separate prototype code.

Format references include the [Apple File System Reference](https://developer.apple.com/support/downloads/Apple-File-System-Reference.pdf) and [OpenCore's APFS driver version record](https://github.com/acidanthera/OpenCorePkg/blob/master/Include/Apple/IndustryStandard/Apfs.h).

## License

[MIT](LICENSE)
