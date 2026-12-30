// Minimal metadata for the parser, deliberately not a mountable filesystem.
use super::*;
fn u32le(b: &mut [u8], i: usize, x: u32) {
    b[i..i + 4].copy_from_slice(&x.to_le_bytes())
}
fn u64le(b: &mut [u8], i: usize, x: u64) {
    b[i..i + 8].copy_from_slice(&x.to_le_bytes())
}
fn seal(b: &mut [u8]) {
    u64le(b, 0, apfs::checksum(b))
}
fn block(p: u64, ty: u32) -> Vec<u8> {
    let mut b = vec![0; B];
    u64le(&mut b, 8, p);
    u64le(&mut b, 16, 2);
    u32le(&mut b, 24, ty);
    b
}
fn fixture() -> File {
    let path = std::env::temp_dir().join(format!(
        "jump-test-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap();
    std::fs::remove_file(&path).unwrap();
    f.set_len(36 * B as u64).unwrap();
    let mut sb = block(1, 1);
    sb[32..36].copy_from_slice(b"NXSB");
    u32le(&mut sb, 36, 4096);
    for (i, x) in [
        (40, 36),
        (72, 20),
        (112, 1),
        (120, 3),
        (152, 99),
        (1272, 18),
    ] {
        u64le(&mut sb, i, x)
    }
    u32le(&mut sb, 104, 2);
    u32le(&mut sb, 108, 2);
    u64le(&mut sb, 96, 3);
    u32le(&mut sb, 140, 2);
    let mut cm = block(1, 12);
    u32le(&mut cm, 32, 1);
    u32le(&mut cm, 36, 1);
    u32le(&mut cm, 48, 4096);
    u64le(&mut cm, 64, 99);
    u64le(&mut cm, 72, 3);
    let mut sm = block(99, 5);
    for (i, x) in [
        (32, 4096),
        (36, 32768),
        (40, 126),
        (64, 1),
        (80, 1024),
        (164, 1),
    ] {
        u32le(&mut sm, i, x)
    }
    for (i, x) in [
        (48, 36),
        (56, 1),
        (72, 33),
        (152, 2),
        (168, 5),
        (176, 6),
        (1024, 6),
    ] {
        u64le(&mut sm, i, x)
    }
    let mut ci = block(6, 7);
    u32le(&mut ci, 36, 1);
    u32le(&mut ci, 56, 36);
    u32le(&mut ci, 60, 33);
    u64le(&mut ci, 64, 7);
    let mut js = block(18, 0x40000014);
    js[32..36].copy_from_slice(b"JSDR");
    u32le(&mut js, 36, 1);
    u32le(&mut js, 40, 5000);
    u32le(&mut js, 44, 2);
    for (i, x) in [(176, 25), (184, 1), (192, 21), (200, 1)] {
        u64le(&mut js, i, x)
    }
    for (p, mut b) in [
        (0, sb.clone()),
        (1, cm),
        (2, sb),
        (3, sm),
        (6, ci),
        (18, js),
    ] {
        seal(&mut b);
        f.write_all_at(&b, p * B as u64).unwrap();
    }
    let mut map = vec![0; B];
    for k in [18, 25, 21] {
        map[k / 8] |= 1 << (k % 8)
    }
    f.write_all_at(&map, 7 * B as u64).unwrap();
    let mut pe = vec![0; B];
    pe[..2].copy_from_slice(b"MZ");
    u32le(&mut pe, 60, 128);
    pe[128..132].copy_from_slice(b"PE\0\0");
    u32le(&mut pe, 132, 0x8664);
    u32le(&mut pe, 152, 0x20b);
    u32le(&mut pe, 220, 11);
    pe[576..580].copy_from_slice(b"APFS");
    u64le(&mut pe, 584, 123);
    pe[592..602].copy_from_slice(b"2026/07/11");
    pe[608..616].copy_from_slice(b"15:03:25");
    f.write_all_at(&pe, 25 * B as u64).unwrap();
    f
}
fn scan(f: &File) -> Result<State> {
    apfs::scan(f, 36 * 4096, None)
}
#[test]
fn fragmented_and_rewrite() {
    let f = fixture();
    let s = scan(&f).unwrap();
    assert_eq!(s.eligible().unwrap().ranges, [(18, 1), (25, 1), (21, 1)]);
    rewrite(&f, &s).unwrap();
    let post = scan(&f).unwrap();
    assert!(post.driver.is_none());
    assert!(post.eligible().is_err());
    for (&p, b) in &s.saved {
        if p != 0 && p != 2 {
            assert_eq!(apfs::read(&f, p).unwrap(), *b)
        }
    }
}
#[test]
fn stale_data_cannot_be_written() {
    let f = fixture();
    let s = scan(&f).unwrap();
    f.write_all_at(&[42], 21 * 4096).unwrap();
    assert!(rewrite(&f, &s).is_err());
    assert_eq!(apfs::read(&f, 0).unwrap(), s.block());
}
#[test]
fn wrong_identity_or_geometry() {
    let f = fixture();
    assert!(apfs::scan(&f, 36 * 4096, Some("bad")).is_err());
    assert!(apfs::scan(&f, 4096, None).is_err());
}
#[test]
fn refuse_unknown_arch() {
    let f = fixture();
    f.write_all_at(&0xaa64u16.to_le_bytes(), 25 * 4096 + 132)
        .unwrap();
    assert!(scan(&f).unwrap().eligible().is_err());
}
#[test]
fn corrupt_metadata() {
    for p in [0, 1, 2, 3, 6, 7, 18] {
        let f = fixture();
        f.write_all_at(&[255], p * 4096).unwrap();
        assert!(scan(&f).is_err(), "block {p}");
    }
}
#[test]
fn reject_bad_ranges() {
    for (off, value) in [
        (176, 18),
        (176, 21),
        (176, u64::MAX),
        (176, 2),
        (184, 2),
        (192, 0),
        (200, 0),
    ] {
        let f = fixture();
        let mut b = apfs::read(&f, 18).unwrap();
        u64le(&mut b, off, value);
        seal(&mut b);
        f.write_all_at(&b, 18 * 4096).unwrap();
        assert!(scan(&f).is_err());
    }
}
#[test]
fn backup_is_exclusive() {
    let f = fixture();
    let s = scan(&f).unwrap();
    let path = std::env::temp_dir().join(format!("jump-{}.backup", std::process::id()));
    store_backup(&path, &s).unwrap();
    assert!(store_backup(&path, &s).is_err());
    let data = std::fs::read(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    let (bytes, digest) = data.split_at(data.len() - 64);
    assert_eq!(sha(bytes).as_bytes(), digest);
}
#[test]
fn repair_requires_exact_warnings() {
    let l = "warning: overallocation detected on Main device: (0x123+2) bitmap address (0x1)";
    let r = &[(0x123, 2)];
    assert!(check_diagnostics(l, r, false).is_ok());
    assert!(check_diagnostics(l, &[], false).is_err());
    assert!(check_diagnostics(l, &[(0x123, 1)], false).is_err());
    assert!(check_diagnostics(&format!("{l}\n{l}"), r, false).is_err());
    assert!(check_diagnostics(&format!("{l}\nwarning: other"), r, false).is_err());
    assert!(check_diagnostics("", r, false).is_err());
    let locked = format!(
        "{l}\nwarning: Volume X is encrypted and crypto I/O failed/was skipped, skipping the fsroot tree."
    );
    assert!(check_diagnostics(&locked, r, false).is_err());
    let split = "warning: overallocation detected on Main device: (0x124+1) x\nwarning: overallocation detected on Main device: (0x123+1) x";
    assert!(check_diagnostics(split, r, false).is_ok());
    assert!(check_diagnostics(l, &[(0x123, 1), (0x124, 1)], false).is_ok());
    assert!(
        check_diagnostics(
            "warning: overallocation detected on Main device: ?",
            r,
            false
        )
        .is_err()
    );
}
#[test]
fn sha256() {
    assert_eq!(
        sha(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn bad_checkpoint_span_blocks_removal() {
    let f = fixture();
    for p in [0, 2] {
        let mut b = apfs::read(&f, p).unwrap();
        u32le(&mut b, 136, 1);
        seal(&mut b);
        f.write_all_at(&b, p * B as u64).unwrap();
    }
    assert!(scan(&f).unwrap().eligible().is_err());
}

fn stage_of(f: &File, saved: &BTreeMap<u64, Vec<u8>>) -> Result<Stage> {
    let s = original(f, 36 * 4096, None, saved)?;
    stage(f, 36 * 4096, &s)
}
#[test]
fn resume_stages() {
    let f = fixture();
    let s = scan(&f).unwrap();
    assert_eq!(stage_of(&f, &s.saved).unwrap(), Stage::Untouched);
    clear(&f, &s, 2).unwrap();
    assert_eq!(stage_of(&f, &s.saved).unwrap(), Stage::CheckpointCleared);
    clear(&f, &s, 0).unwrap();
    assert_eq!(stage_of(&f, &s.saved).unwrap(), Stage::BothCleared);
    // Free the three blocks the way a repair does.
    let mut sm = apfs::read(&f, 3).unwrap();
    u64le(&mut sm, 72, 36);
    let mut ci = apfs::read(&f, 6).unwrap();
    u32le(&mut ci, 60, 36);
    for (p, b) in [(3, &mut sm), (6, &mut ci)] {
        seal(b);
        f.write_all_at(b, p * B as u64).unwrap();
        assert_eq!(stage_of(&f, &s.saved).unwrap(), Stage::PartlyRepaired);
    }
    f.write_all_at(&[0; B], 7 * B as u64).unwrap();
    assert_eq!(stage_of(&f, &s.saved).unwrap(), Stage::Repaired);
}
#[test]
fn resume_refuses_unexpected_states() {
    // Driver bytes changed: something else has used the space.
    let f = fixture();
    let s = scan(&f).unwrap();
    clear(&f, &s, 2).unwrap();
    clear(&f, &s, 0).unwrap();
    f.write_all_at(&[42], 21 * 4096).unwrap();
    assert!(stage_of(&f, &s.saved).is_err());
    // Block zero cleared first: not our write order.
    let f = fixture();
    let s = scan(&f).unwrap();
    clear(&f, &s, 0).unwrap();
    assert!(stage_of(&f, &s.saved).is_err());
    // A torn superblock write.
    let f = fixture();
    f.write_all_at(&[0; 8], 2 * B as u64 + 1272).unwrap();
    assert!(stage_of(&f, &s.saved).is_err());
    // A newer checkpoint, as after booting.
    let f = fixture();
    let mut nx = apfs::read(&f, 2).unwrap();
    u64le(&mut nx, 16, 3);
    seal(&mut nx);
    f.write_all_at(&nx, B as u64).unwrap();
    assert!(stage_of(&f, &s.saved).is_err());
}
#[test]
fn backup_alone_identifies_the_driver() {
    let s = scan(&fixture()).unwrap();
    let (id, xid, ranges) = apfs::recorded(&s.saved).unwrap();
    let d = s.driver.as_ref().unwrap();
    assert!(id == s.id && xid == s.xid && ranges == d.ranges);
    let mut short = s.saved.clone();
    let (p, n) = d.ranges[1];
    short.remove(&(p + n - 1));
    assert!(apfs::recorded(&short).is_err());
    let mut bad = s.saved.clone();
    bad.get_mut(&d.ranges[0].0).unwrap()[200] ^= 1;
    assert!(apfs::recorded(&bad).is_err());
}
#[test]
fn damaged_backup_is_refused() {
    let s = scan(&fixture()).unwrap();
    let path = std::env::temp_dir().join(format!("jump-load-{}.backup", std::process::id()));
    store_backup(&path, &s).unwrap();
    assert!(load_backup(&path).unwrap() == s.saved);
    let good = std::fs::read(&path).unwrap();
    let mut bad = good.clone();
    bad[5000] ^= 1;
    for b in [&bad[..], &good[..good.len() - 1], b"APFSJUMP1", b""] {
        std::fs::write(&path, b).unwrap();
        assert!(load_backup(&path).is_err());
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn mount_guard_covers_one_container() {
    for (name, yes) in [
        ("disk4s1", true),
        ("disk4s1s1", true),
        ("disk4", false),
        ("disk40s1", false),
        ("disk5s1", false),
    ] {
        assert_eq!(guard::covers("disk4s", name), yes, "{name}");
    }
}
