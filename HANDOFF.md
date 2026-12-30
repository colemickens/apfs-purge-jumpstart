# Investigation handoff

12–15 December 2026 • Apple M5 (Mac17,2) • macOS 27.2.1 (26B131) • APFS 3288.41.1

**The embedded EFI driver accounts for every block left behind in the observed 700 GB shrink.** A prototype reproduced the failure and completed a 600 GB shrink on a disposable image. The packaged Rust tool completed removal on a smaller image. The startup container was inspected read-only during this investigation. Removal later succeeded on that container and macOS booted afterwards (see the last section). The 700 GB shrink that originally failed then succeeded. Statements in the sections between describe what was known at the time.

See the [README](README.md) for the CLI, build, safeguards and backup format. This document records the evidence behind the design and the limits of the tests.

## How the failure was identified

The original 814,302,814,208-byte store had seven volumes, including a separate Nix Store, and one sealed system snapshot. The user had already retried after a reboot and from Recovery. The 700 GB request aligned to 699,999,997,952 bytes. Preflight verification returned zero. The resize then failed with kernel error 35 (`EAGAIN`), StorageKit error 49187 (`0xc023`) and `diskutil` error `-69606`. Other causes can produce the same outer errors.

For a recent failure, this read-only query retrieves the relevant kernel messages from the last 30 minutes.

```sh
/usr/bin/log show --last 30m --style compact --predicate 'process == "kernel" AND (eventMessage CONTAINS "block-out prange" OR eventMessage CONTAINS "Free count in blocked-out range" OR eventMessage CONTAINS "allocated after eviction" OR eventMessage CONTAINS "Searching for phys_ext" OR eventMessage CONTAINS "nx_resize failed")'
```

The decisive line was `Range 197711958:182 is allocated after eviction!`. The numbers are start and length in 4,096-byte blocks relative to the physical store. APFS had to clear 27,949,747 blocks starting at 170,854,651, including 43,786 blocks below the requested boundary for metadata. It counted 27,949,565 free. That leaves exactly 182.

The following `Searching for phys_ext` line recorded a search for an owner. The kernel never attributed this run to Nix. A busy Nix sync ran on another thread. A 61-second directory iteration occurred on Data before the shrink. Neither message establishes a relocation timeout. There was no evidence to justify deleting a volume or snapshot.

At checkpoint 10,952,485 the bitmap showed precisely that isolated run in use. The main free queue, seven live extent-reference trees and sealed snapshot had no overlapping records. The missing piece was **container metadata**. Following `nx_efi_jumpstart` at superblock offset `0x4f8` led to a checksummed `JSDR` v1 header. Its sole extent matched the kernel range exactly.

| Object | Historical APFS blocks, inclusive | Implication |
| --- | ---: | --- |
| Header | 114,864,353 | Below both intended boundaries |
| Driver | 197,711,958–197,712,139 | 744,568 bytes plus 904 padding bytes, all in the evacuation region |

This explains why 182 blocks blocked resize while removal freed 183. Treat all addresses here as observations. Device numbers, checkpoints and allocations can change. On the mounted Mac, block zero once had transaction ID (XID) 10,920,896 while the latest observed checkpoint had XID 10,955,853. That difference alone did not establish corruption.

## Why an x86 driver was present

The [Apple File System Reference](https://developer.apple.com/support/downloads/Apple-File-System-Reference.pdf) describes how EFI firmware can locate an APFS driver in the container (pp. 22–25, 33). Boot setup can embed it independently of whether the current machine executes it. [Apple’s bless source](https://github.com/apple-oss-distributions/bless/blob/main/handleFolder.c#L235-L271) shows that `--noapfsdriver` skips embedding and leaves existing contents alone. The investigation found no published Apple procedure for in-place removal or relocation.

Two reads of the unpadded payload produced SHA-256 `7661b4c800109003c717063df0990a39ee5df3d6996c2d0d78af26da70faafd2`. This identifies the observed bytes. The signature was never verified. The PE machine was `0x8664` (x86-64). The [APFS driver record](https://github.com/acidanthera/OpenCorePkg/blob/master/Include/Apple/IndustryStandard/Apfs.h#L86-L112) at `0x240` gave build `2811.160.7.0.4` and `2026/07/11 15:03:25` with no time zone. The PE timestamp was zero.

The header XID 7,218,915 falls between two dated volume writer records from 2026.

| UTC | XID | Writer |
| --- | ---: | --- |
| July 30 18:36:54 | 7,180,857 | `apfs_kext` 2811.121.1 |
| August 18 14:49:25 | 7,669,004 | `apfs_sealvolume` 2811.160.7.0.4 |

Local receipts show Tahoe 26.6 on July 30, 26.6.1 on August 10 and 26.6.2 on August 18. An update in that period is plausible. The records cannot identify the installer, pinpoint the write time or tell whether it replaced an older driver.

## What the experiments isolated

All write tests used disposable images and inert payloads. The following results came from **prototype experiments** on this APFS build.

| Placement in the region APFS needed to clear | Blocks left after eviction | 340 MB shrink of a 536,829,952-byte store |
| --- | ---: | --- |
| Header only | 1 | Failed with 49187 / -69606 |
| Payload only | 182 | Failed with 49187 / -69606 |
| Both | 183 | Failed with 49187 / -69606 |
| Neither | 0 | Passed |

All four passed filesystem verification. Moving the payload within a chunk or across chunks also worked. On a separate full-size, nearly empty image, relocation across two chunk information blocks preserved the bytes through a 600 GB shrink. Evacuation began 41,525 blocks **below** the nominal new end. A destination just inside the target size could still block resize. No destination was reserved on the Mac.

Removal avoided implementing destination allocation and updating the allocator by hand. The tradeoff is an inconsistent interval between clearing references and completing general filesystem repair.

- Repair left a valid, referenced Jumpstart allocation intact.
- Clearing the references and correcting checksums alone left two overallocations. Verification printed warnings **and exited zero**. The same shrink still failed.
- On detached copies, `fsck_apfs -y` and `-y -o` reclaimed both ranges and produced byte-identical results. The special overallocation option was unnecessary on this build. The repaired copy shrank successfully.

## Full-size deletion rehearsal with the prototype

The sparse GPT image matched the original store size and Jumpstart addresses. It exposed 512-byte sectors and 4 KiB APFS blocks. Three lightly populated volumes covered plain, passphrase-encrypted and case-sensitive APFS. Each received three generations of deterministic 4 MiB files.

Normal snapshot creation hit a missing entitlement. The fixture used offline-built snapshot records at XIDs 13 and 14, following the [Linux APFS snapshot implementation](https://github.com/linux-apfs/linux-apfs-rw/blob/master/snapshot.c) and Apple’s format reference. Two trial layouts failed table-size or allocation-count checks and were discarded. macOS verified, enumerated and mounted both corrected snapshots read-only.

1. With Jumpstart intact, the 600 GB shrink failed at the original `197711958:182` range.
2. At XID 33 there were 33 checksum-valid container superblocks in the descriptor area. After clearing the active references, verification reported just the expected one-block and 182-block leaks.
3. With the encrypted volume unlocked, `diskutil repairVolume` ran `fsck_apfs -y -x`. Free blocks rose from 198,752,674 to 198,752,857. Seven blocks changed through repair, comprising two superblocks, the space manager, two chunk information blocks and two bitmaps.
4. The shrink succeeded. GPT and APFS both reported 600,000,000,000 bytes (146,484,375 blocks). After reattachment, lock and unlock, all three live files and both snapshot files matched their expected hashes. Verification was clean.

**The old checkpoints matter.** Immediately after repair, 31 older checksummed records still pointed to the freed header. After shrinking, the new descriptor area held XIDs 35–46, all with the new size and a zero reference. The old records survived elsewhere as stale bytes. Even the free header still contained `JSDR`. Searching for magic bytes can give a false impression of reinstallation. No test forced checkpoint fallback or power loss during that interval.

## What the packaged Rust tool actually passed

The Nix-built arm64 binary was tested separately on a detached 536,829,952-byte raw store with a synthetic x86-64 PE payload. Dry run and wrong-hash rejection left the image byte-identical. Apply backed up 189 blocks, reclaimed exactly 183 through Apple’s checker and passed follow-up verification. A second removal refused the absent record. The disposable images and test credential were discarded.

The full-size test did **not** exercise this binary. Neither test covered hardware-bound startup FileVault, a signed system volume, or the contents of the original seven-volume store. A different obstruction could still surface between 700 and 600 GB.

## Packaged tool at full size, with interruptions (29 December 2026)

macOS 27.3.1 (26C91), APFS 3288.60.11. An 815,166,799,872-byte store in a sparse GPT image held two unencrypted volumes and a fake driver at the real disk's block addresses.

- With the driver present, the 600 GB shrink failed with 49187 / -69606 and the kernel reported `197711958:182`.
- Removal was stopped after the checkpoint write, after the block-zero write and after repair. `resume` finished each one with an image identical to an uninterrupted run. So did all 30 partial subsets of the five blocks Apple's repair changes.
- After an interrupted and resumed removal, the 600 GB shrink succeeded and all file hashes matched.
- After mounting the store between interruption and `resume`, `resume` refused. `fsck_apfs -y` then reclaimed exactly the two ranges.

The real driver was still present at the same addresses with the same SHA-256. This test did not cover encrypted volumes, snapshots, a physical device or Recovery.

## First Recovery attempt and the device path (30 December 2026)

The first Recovery dry run stopped in the helper script, before the tool ran. Unmounting a mounted FileVault volume locks it again. The script now unmounts first, then unlocks without mounting.

Testing the device path on an attached image with three passphrase-encrypted volumes then found three more faults, none visible with raw image files:

- `fsck_apfs -F` failed on unlocked encrypted volumes. The tool no longer passes it. A skipped volume still produces a warning, which is refused.
- `File::sync_all` fails with ENOTTY on a raw device. The tool would have stopped after its first write. It now uses `DKIOCSYNCHRONIZECACHE`, and proves it works before each write.
- The helper printed `DRY RUN PASSED` after a failure, because bash ignores `set -e` in an `||` list.

After the fixes, removal, resume from each interruption point and a shrink across the driver's location all passed on that image. Builds with `--features failpoints` accept disk-image devices for this purpose. Normal builds refuse them. Internal storage, hardware-bound FileVault, a sealed system snapshot and booting afterwards remain untested.

## Remounting after a device write (30 December 2026)

The third Recovery run had a completely clean `fsck_apfs` report, then stopped in the write-access check because the System volume had been mounted again. This reproduces on an image attached without `-nomount`: closing a partition that was open for writing makes macOS probe it again and mount its volumes. During a real removal that would have followed the first writes. Images attached with `-nomount` hide it.

`src/guard.rs` now registers a Disk Arbitration mount-approval callback that refuses mounts in the target container for the life of the process. `hold diskNsM` does the same as a separate process, so the volumes stay offline if the tool dies. Run it alongside any real removal and keep it running through `resume`. In the test, an interruption without `hold` let two volumes mount and `resume` refused. With `hold`, all three interruption points resumed cleanly.

An earlier run also stopped on five broken Spotlight cache files in the Data volume. They were deleted, with indexing turned off temporarily, instead of relaxing the check.

## Boot and reinstallation remain open questions

[Apple’s boot description](https://support.apple.com/en-qa/guide/security/secac71d5623/web) and the local chosen boot objects point to LLB and iBoot. The local iBoot tags matched the Preboot image. There is little reason to expect native execution of this x86-64 payload. That leaves open whether any startup or recovery component requires the metadata to be present.

On this Mac, the arm64e `fsck_apfs` instruction at `0x10004e738` loads the field at `0x4f8`. The next branch skips Jumpstart validation when it is zero. Repair, resize, mounts and unlock left it zero in the rehearsal. A dangling nonzero pointer is a different case.

The installed `storagekitd` contains an explicit `ensureRecoveryBooter` path that looks for `/usr/standalone/i386/apfs.efi` and can call `APFSContainerEFIEmbed`. The file was absent locally and the installed native framework’s embed and version functions immediately returned `0xc02d`. This does not establish what paired Recovery or a future installer will do. An installer could supply its own implementation and embed a fresh driver within the resized container.

## Next validation work

1. Reproduce the full-size test with the packaged CLI and retain a repeatable fixture builder. Include split or merged checker warnings and interruptions after each write. A warning mismatch can halt the tool after the pointers change.
2. Validate Recovery’s tools, raw-device checks and unmount behavior on sacrificial hardware. Check every volume, including Preboot and Recovery. The advisory lock ends before repair. The highest checksummed superblock alone cannot prove that a complete checkpoint is recoverable. Never assume selected backup blocks are safe to replay after allocation reuse.
3. Look for a normally booting Apple silicon startup container with a zero reference and compare it before and after a cold boot. Then test removal, native boot, FileVault unlock, Recovery and an OS update on a disposable system. The CLI intentionally refuses external physical storage. An attached SSD cannot exercise that path as shipped.

## Original evidence

The separate investigation’s `outputs` directory contains `APFS-resize-trace.txt`, `classify_apfs_range.py`, `Jumpstart-relocation-tests.txt`, `APFS-600GB-test.txt`, `Jumpstart-600GB-deletion-logs.txt`, `Jumpstart-origin-and-removal.md` and `Jumpstart-reinstallation.md`. Keep raw logs outside the flake source. They include machine identifiers and temporary device names.

## 30 December 2026: ready for the real removal

- The full dry run passed in Recovery on the real disk (XID 11681560): seven volumes clean, write access and flush OK, 191-block backup saved. A separate script confirmed the backup's digest, checksums and driver hash. A copy is in `backups/`. It is stale for `resume` now.
- Closing the device after writing makes macOS re-create the synthesized container with the lowest free disk number. Running several attached test images at once therefore swaps their numbers. Run those tests one at a time. The tool detects the change and stops.
- Locking or remounting after a partial removal wrote a newer checkpoint and `resume` refused. It now finishes from there if Apple's check reports exactly the driver's blocks.
- `recovery/remove.sh` passed on attached encrypted images: full removal with Ctrl-C pressed during it, stop after each write with immediate resume or decline, and resume after a simulated Recovery restart from both states. Files stayed intact.
- A second model reviewed `remove.sh`. It found that stopping between the backup and the first write, then resuming, printed a false `REMOVAL COMPLETE`. `resume --apply` now fails on an untouched disk, and the script claims success or safety only after re-reading the disk. Its second review found no blockers and asked for a hard stop when sleep cannot be prevented; that was added afterwards.
- An independent read-only review of the write path found no blockers. It predates the newer-checkpoint path and the settle delays.
- Still untested: real writes to the internal SSD, repair on hardware FileVault and a sealed system, and booting afterwards.

## 30 December 2026: removal on the real disk succeeded

- `recovery/remove.sh` completed in Recovery on the first attempt, in about two and a half minutes, starting at XID 11689189. No resume was needed.
- After the pointers were cleared, Apple's check reported exactly two overallocations, `0x6d8b0e1+1` and `0xbc8d856+182`: the header and driver. Repair reclaimed exactly 183 blocks. The final check passed all seven volumes and the container without warnings.
- macOS booted with FileVault and the sealed system volume in place. The newer checkpoint written since then still has no Jumpstart reference.
- The original request, `resizeContainer` to 700 GB, then succeeded from normal macOS. It cleared the same range that failed before, `170854651+27949747`, and the kernel logged `block out range eviction succeeded!`. That took about four and a half minutes. The container is now 699,999,997,952 bytes. This confirms the diagnosis.
- `recovery/` was then made generic: `setup.sh` writes `target.conf`, and the other scripts find the encrypted volumes themselves. Setup, dry run, removal, refusals and stops at three points passed on encrypted disk images with a Data volume and an extra encrypted volume. This version has not run in Recovery.
- Still untested: shrinking to 600 GB, a macOS update, and whether an update embeds a new driver.
