# aurora-move

Moves Aurora's partitions left into the free space after macOS and gives root the
freed space. Everything inside them stays the same: partition UUIDs, types, names,
the stub, the LUKS header and the filesystems. The layout of one Mac is built in,
and any other is refused. The partition UUIDs in `src/main.rs` are placeholders, so
as published it refuses that Mac too.

    aurora-move status
    aurora-move front         stub, EFI, boot    can be undone with undo-front
    aurora-move root          root, extended     no undo
    aurora-move undo-front

Without `--write` nothing is changed. `--write` works only in macOS Recovery.

Both steps have been run on that Mac, and Aurora and macOS booted afterwards. Root
grew from 172.7 GB to 287.0 GB. `btrfs filesystem resize max /` in Aurora then gave
the space to the filesystem.

[GUIDE.txt](GUIDE.txt) has the steps for `root`, as they were followed, and what to
do after an interruption. Run the tool from `/tmp`: it unmounts the stub and EFI.

## Interruptions

Root overlaps its new place, so it moves in two parts. The first part goes into the
free space. The second then overwrites the first part's old blocks. A small journal
between macOS and the stub records the progress, and running the same command again
continues. The partition table is switched only after both parts are compared.

The tests cut the power at every write of a simulated disk, also repeatedly and with
damaged blocks. They can't show how a real SSD behaves when power fails.

    nix develop .. -c cargo test --release
