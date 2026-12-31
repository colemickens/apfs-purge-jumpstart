use crate::{LAYOUT, TEST_LAYOUT as L, engine::*};
use std::collections::BTreeMap;

/// A disk whose power can fail: writes since the last sync then survive or
/// vanish block by block, at random.
struct Sim {
    disk: Vec<u8>,
    pending: BTreeMap<u64, Vec<u8>>,
    left: usize,
    seed: u64,
    /// A block that cannot be read, until it is written.
    bad: Option<u64>,
    /// Lost power also damages blocks that were being written.
    tear: bool,
}
fn rng(s: &mut u64) -> u64 {
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    *s
}
impl Sim {
    fn power_loss(&mut self) {
        // Sometimes keep everything or nothing.
        let mode = rng(&mut self.seed) % 4;
        for (lba, b) in std::mem::take(&mut self.pending) {
            if mode == 0 || (mode > 1 && rng(&mut self.seed).is_multiple_of(2)) {
                self.disk[lba as usize * BS..][..BS].copy_from_slice(&b);
            } else if self.tear {
                let old = L.parts[3].first;
                let kind = rng(&mut self.seed) % 4;
                let disk = &mut self.disk[lba as usize * BS..][..BS];
                match kind {
                    0 => disk[512..].copy_from_slice(&b[512..]),
                    1 => disk.fill(0xA5),
                    2 if lba == old || lba == old + 4 => {
                        disk.fill(0xA5);
                        self.bad = Some(lba);
                    }
                    _ => {}
                }
            }
        }
    }
    fn tick(&mut self) -> Result<()> {
        if self.left == 0 {
            return Err("POWER".into());
        }
        self.left -= 1;
        Ok(())
    }
    fn block(&self, lba: u64) -> &[u8] {
        &self.disk[lba as usize * BS..][..BS]
    }
}
impl Dev for Sim {
    fn blocks(&self) -> u64 {
        (self.disk.len() / BS) as u64
    }
    fn read(&mut self, lba: u64, b: &mut [u8]) -> Result<()> {
        for (i, out) in b.chunks_mut(BS).enumerate() {
            let at = lba + i as u64;
            if self.bad == Some(at) {
                return Err("unreadable".into());
            }
            out.copy_from_slice(self.pending.get(&at).map_or(self.block(at), |v| v));
        }
        Ok(())
    }
    fn write(&mut self, lba: u64, b: &[u8]) -> Result<()> {
        assert!(L.may_write(lba, (b.len() / BS) as u64), "write at {lba}");
        for (i, x) in b.chunks(BS).enumerate() {
            self.pending.insert(lba + i as u64, x.to_vec());
            if self.bad == Some(lba + i as u64) {
                self.bad = None;
            }
        }
        self.tick()
    }
    fn sync(&mut self) -> Result<()> {
        self.tick()?;
        for (lba, b) in std::mem::take(&mut self.pending) {
            self.disk[lba as usize * BS..][..BS].copy_from_slice(&b);
        }
        Ok(())
    }
}
fn le(b: &mut [u8], i: usize, v: &[u8]) {
    b[i..i + v.len()].copy_from_slice(v);
}
fn raw_guid(s: &str) -> Vec<u8> {
    let h: Vec<u8> = s.replace('-', "").as_bytes().chunks(2)
        .map(|c| u8::from_str_radix(std::str::from_utf8(c).unwrap(), 16).unwrap()).collect();
    [3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15].map(|i: usize| h[i]).to_vec()
}
/// Both LUKS2 headers, 16 KiB each. `n` stands for a change to them.
fn luks(d: &mut [u8], start: usize, n: u8) {
    for (at, magic) in [(0, b"LUKS\xba\xbe"), (4, b"SKUL\xba\xbe")] {
        let h = &mut d[(start + at) * BS..][..4 * BS];
        h.fill(0);
        le(h, 0, magic);
        h[7] = 2;
        le(h, 8, &0x4000u64.to_be_bytes());
        h[23] = n;
        le(h, 72, b"sha256");
        le(h, 256, &(at as u64 * BS as u64).to_be_bytes());
        le(h, BS, b"{\"size\":\"dynamic\"}");
        let mut s = crate::Sha::new();
        s.update(h);
        le(h, 448, &s.finish());
    }
}
/// Can cryptsetup open it? It also finds the second header alone.
fn opens(d: &[u8], start: usize) -> bool {
    [(0, b"LUKS\xba\xbe"), (4, b"SKUL\xba\xbe")].into_iter().any(|(at, magic)| {
        let mut h = d[(start + at) * BS..][..4 * BS].to_vec();
        let sum = h[448..480].to_vec();
        h[448..512].fill(0);
        let mut s = crate::Sha::new();
        s.update(&h);
        &h[..6] == magic && s.finish()[..] == sum
    })
}
pub fn image() -> Vec<u8> {
    let n = L.disk_blocks;
    let mut d = vec![0u8; n as usize * BS];
    let mut seed = 99;
    for p in L.parts {
        for b in p.first..p.first + p.blocks {
            let v = rng(&mut seed);
            d[b as usize * BS..][..BS].chunks_mut(8).enumerate().for_each(|(i, c)| c.copy_from_slice(&(v ^ i as u64).to_le_bytes()));
        }
    }
    for (i, m, o) in [(0, &b"NXSB"[..], 32), (1, &[0x55, 0xAA], 510), (2, &[0x53, 0xEF], 1080), (3, b"LUKS\xba\xbe", 0)] {
        le(&mut d, L.parts[i].first as usize * BS + o, m);
    }
    luks(&mut d, L.parts[3].first as usize, 1);
    let mut e = vec![0u8; 4 * BS];
    let mut all: Vec<(String, u64, u64)> = vec![
        ("00000000-0000-4000-8000-000000000001".into(), 6, 99),
        ("00000000-0000-4000-8000-000000000002".into(), 100, 500),
    ];
    all.extend(L.parts.iter().map(|p| (p.guid.into(), p.first, p.first + p.blocks - 1)));
    all.push(("00000000-0000-4000-8000-000000000007".into(), 3360, 3900));
    for (i, (g, a, b)) in all.iter().enumerate() {
        e[i * 128..][..16].fill(7);
        le(&mut e, i * 128 + 16, &raw_guid(g));
        le(&mut e, i * 128 + 32, &a.to_le_bytes());
        le(&mut e, i * 128 + 40, &b.to_le_bytes());
    }
    for (me, other, at) in [(1, n - 1, 2), (n - 1, 1, n - 5)] {
        let mut h = vec![0u8; BS];
        le(&mut h, 0, b"EFI PART\0\0\x01\0");
        for (o, v) in [(12, 92u32), (80, 128), (84, 128), (88, crc32(&e))] {
            le(&mut h, o, &v.to_le_bytes());
        }
        for (o, v) in [(24, me), (32, other), (40, 6), (48, n - 6), (72, at)] {
            le(&mut h, o, &v.to_le_bytes());
        }
        let c = crc32(&h[..92]);
        le(&mut h, 16, &c.to_le_bytes());
        le(&mut d, me as usize * BS, &h);
        le(&mut d, at as usize * BS, &e);
    }
    d
}
fn sim(disk: Vec<u8>, seed: u64) -> Sim {
    Sim { disk, pending: BTreeMap::new(), left: usize::MAX, seed: seed * 2 + 1, bad: None, tear: false }
}
fn with<T>(s: &mut Sim, f: impl FnOnce(&mut Mover) -> Result<T>) -> Result<T> {
    f(&mut Mover { d: s, l: &L, say: &mut |_| {}, progress: &mut |_, _| {}, touched_table: false })
}
fn part(d: &[u8], place: Place, i: usize) -> Vec<u8> {
    let first = L.at(place)[i].0 as usize;
    d[first * BS..][..L.parts[i].blocks as usize * BS].to_vec()
}
fn same(a: &[u8], pa: Place, b: &[u8], pb: Place) {
    for i in 0..4 {
        assert!(part(a, pa, i) == part(b, pb, i), "{} differs", L.parts[i].name);
    }
}
fn cost(start: &[u8], op: &dyn Fn(&mut Mover) -> Result<()>) -> (usize, Vec<u8>) {
    let mut s = sim(start.to_vec(), 1);
    with(&mut s, |m| op(m)).unwrap();
    assert!(s.pending.is_empty());
    (usize::MAX - s.left, s.disk)
}
const SEEDS: u64 = 6;

#[test]
fn real_layout_is_consistent() {
    LAYOUT.check().unwrap();
    assert_eq!(LAYOUT.at(Place::Final)[3], (172_897_536, 242_965_427));
    const { assert!(LAYOUT.journal >= 171_039_243) }; // after macOS
}
#[test]
fn whole_move() {
    let a = image();
    let (_, b) = cost(&a, &|m| m.front(false));
    same(&a, Place::Original, &b, Place::Front);
    let (_, undone) = cost(&b, &|m| m.front(true));
    assert!(undone[..6 * BS] == a[..6 * BS] && undone[1500 * BS..] == a[1500 * BS..]);
    let (_, c) = cost(&b, &|m| m.root());
    same(&a, Place::Original, &c, Place::Final);
    let mut s = sim(c, 1);
    let st = with(&mut s, |m| m.state()).unwrap();
    assert!(st.place == Place::Final && st.healthy && st.journal.is_none());
    assert!(with(&mut s, |m| m.front(true)).is_err());
    // Nothing outside the moved area and the table changed.
    assert!(s.disk[100 * BS..505 * BS] == a[100 * BS..505 * BS] && s.disk[3350 * BS..3995 * BS] == a[3350 * BS..3995 * BS]);
}
#[test]
fn front_power_loss_everywhere() {
    let a = image();
    for undo in [false, true] {
        let start = if undo { cost(&a, &|m| m.front(false)).1 } else { a.clone() };
        let goal = if undo { Place::Original } else { Place::Front };
        let (n, _) = cost(&start, &|m| m.front(undo));
        for cut in 0..n {
            for seed in 0..SEEDS {
                let mut s = sim(start.clone(), seed);
                s.left = cut;
                assert!(with(&mut s, |m| m.front(undo)).is_err());
                s.power_loss();
                s.left = usize::MAX;
                // Whatever table is in force, the partitions are intact there.
                let st = with(&mut s, |m| m.state()).unwrap();
                same(&a, Place::Original, &s.disk, st.place);
                with(&mut s, |m| m.front(undo)).unwrap();
                let st = with(&mut s, |m| m.state()).unwrap();
                assert!(st.place == goal && st.healthy);
                same(&a, Place::Original, &s.disk, goal);
            }
        }
    }
}
/// If the old root still opens, Aurora restores its headers and changes data.
/// Always starts it when it can, although the user is told not to.
fn aurora_runs(s: &mut Sim, want: &mut [u8], n: u8) -> usize {
    s.left = usize::MAX;
    let st = with(s, |m| m.state()).unwrap();
    let old = L.parts[3].first as usize;
    if st.place != Place::Front || !opens(&s.disk, old) {
        return 0;
    }
    assert!(st.journal.is_none_or(|j| j.state == 1), "opens although B has started");
    for d in [&mut s.disk[..], want] {
        luks(d, old, n);
        for b in [old + 9, old + 900, old + 1500] {
            d[b * BS..][..BS].fill(0xE0 + n);
        }
    }
    1
}
#[test]
fn root_power_loss_everywhere_twice() {
    let mut boots = 0;
    let a = image();
    let (_, start) = cost(&a, &|m| m.front(false));
    let (n, _) = cost(&start, &|m| m.root());
    for cut in 0..n {
        for seed in 0..SEEDS {
            let mut want = start.clone();
            let mut s = sim(start.clone(), seed);
            s.left = cut;
            assert!(with(&mut s, |m| m.root()).is_err());
            s.power_loss();
            boots += aurora_runs(&mut s, &mut want, 2);
            s.left = (rng(&mut s.seed) % (n as u64 + 9)) as usize;
            let _ = with(&mut s, |m| m.root());
            s.power_loss();
            boots += aurora_runs(&mut s, &mut want, 3);
            s.left = usize::MAX;
            with(&mut s, |m| m.root()).unwrap_or_else(|e| panic!("cut {cut} seed {seed}: {e}"));
            let st = with(&mut s, |m| m.state()).unwrap();
            assert!(st.place == Place::Final && st.healthy && st.journal.is_none());
            same(&want, Place::Front, &s.disk, Place::Final);
        }
    }
    assert!(boots > 100, "{boots}");
}
#[test]
fn torn_first_header_block_is_survived() {
    let (_, start) = cost(&image(), &|m| m.front(false));
    let (n, _) = cost(&start, &|m| m.root());
    let old = L.parts[3].first as usize;
    let mut torn = 0;
    for (cut, kind) in (0..n).flat_map(|c| [(c, 0), (c, 1), (c, 2), (c, 3)]) {
        let mut s = sim(start.clone(), 1);
        s.left = cut;
        let _ = with(&mut s, |m| m.root());
        // Exactly the first header block is on its way to the disk.
        let hit = s.pending.len() == 1 && s.pending.contains_key(&(old as u64));
        if !hit {
            continue;
        }
        torn += 1;
        let b = s.pending.remove(&(old as u64)).unwrap();
        let block = &mut s.disk[old * BS..][..BS];
        match kind {
            0 => block[512..].copy_from_slice(&b[512..]), // old and new sectors
            1 => block[100..].copy_from_slice(&b[100..]), // torn inside a sector
            _ => block.fill(0xA5),                        // garbage
        }
        s.left = usize::MAX;
        if kind == 3 {
            // Garbage, and the old root was changed as well: ambiguous, so stop.
            s.disk[(old + 700) * BS] ^= 1;
            let before = s.disk.clone();
            let e = with(&mut s, |m| m.root()).unwrap_err();
            assert!(e.contains("GET HELP") && s.disk == before && s.pending.is_empty());
            continue;
        }
        with(&mut s, |m| m.root()).unwrap();
        same(&start, Place::Front, &s.disk, Place::Final);
    }
    assert!(torn >= 4);
}
/// Interrupted up to five times, mostly around the header writes, with damage
/// to whatever was being written. Aurora starts in between, or does not.
#[test]
fn repeated_damage_is_survived() {
    let (_, start) = cost(&image(), &|m| m.front(false));
    let (n, _) = cost(&start, &|m| m.root());
    let old = L.parts[3].first;
    // The run up to its first header write: from there on it is a short way.
    let first = (0..n).find(|c| {
        let mut s = sim(start.clone(), 1);
        s.left = *c;
        let _ = with(&mut s, |m| m.root());
        s.pending.contains_key(&old)
    }).unwrap();
    let run = &|worker: u64| {
        let (mut damaged, mut unreadable, mut boots) = (0, 0, 0);
        for seed in (worker..3000).step_by(6) {
            let mut want = start.clone();
            let mut s = sim(start.clone(), seed);
            s.tear = true;
            s.left = first - 1 + (rng(&mut s.seed) % 6) as usize;
            for _ in 0..1 + rng(&mut s.seed) % 5 {
                let _ = with(&mut s, |m| m.root());
                s.power_loss();
                unreadable += s.bad.is_some() as usize;
                damaged += (s.block(old)[600] == 0xA5 && s.block(old)[601] == 0xA5) as usize;
                if s.bad.is_none() && rng(&mut s.seed).is_multiple_of(4) {
                    boots += aurora_runs(&mut s, &mut want, 2);
                }
                s.left = (rng(&mut s.seed) % 8) as usize;
            }
            s.left = usize::MAX;
            with(&mut s, |m| m.root()).unwrap_or_else(|e| panic!("seed {seed}: {e}"));
            let st = with(&mut s, |m| m.state()).unwrap();
            assert!(st.place == Place::Final && st.healthy && st.journal.is_none());
            same(&want, Place::Front, &s.disk, Place::Final);
        }
        [damaged, unreadable, boots]
    };
    let all: Vec<_> = std::thread::scope(|t| {
        let workers: Vec<_> = (0..6).map(|w| t.spawn(move || run(w))).collect();
        workers.into_iter().map(|w| w.join().unwrap()).collect()
    });
    for i in 0..3 {
        assert!(all.iter().map(|x| x[i]).sum::<usize>() > 50, "{all:?}");
    }
}
#[test]
fn unreadable_part_b_stops_before_anything_is_overwritten() {
    let (_, start) = cost(&image(), &|m| m.front(false));
    let mut s = sim(start.clone(), 1);
    s.bad = Some(3000);
    assert!(with(&mut s, |m| m.root()).is_err());
    let (a, b) = (1650 * BS, 3350 * BS);
    assert!(s.disk[a..b] == start[a..b]);
    assert!(with(&mut s, |m| m.state()).unwrap().journal.is_none());
}
#[test]
fn front_is_refused_while_root_moves() {
    let (_, start) = cost(&image(), &|m| m.front(false));
    let (n, _) = cost(&start, &|m| m.root());
    let mut s = sim(start, 1);
    s.left = n * 2 / 3;
    let _ = with(&mut s, |m| m.root());
    s.left = usize::MAX;
    s.sync().unwrap();
    assert!(with(&mut s, |m| m.state()).unwrap().journal.is_some());
    let before = s.disk.clone();
    assert!(with(&mut s, |m| m.front(true)).is_err() && with(&mut s, |m| m.front(false)).is_err());
    assert!(s.disk == before);
}
#[test]
fn unexpected_disks_are_refused() {
    let a = image();
    let refused = |d: Vec<u8>| {
        let mut s = sim(d.clone(), 1);
        assert!(with(&mut s, |m| m.front(false)).is_err());
        assert!(s.disk == d && s.pending.is_empty());
    };
    refused(a[..a.len() - BS].to_vec()); // size
    let mut d = a.clone();
    d[1650 * BS] = 0; // front does check root's header too
    refused(d);
    let mut d = a.clone();
    d[BS + 20] = 1;
    d[(L.disk_blocks as usize - 1) * BS + 20] = 1; // both headers
    refused(d);
    // Root cannot go first.
    let mut s = sim(a.clone(), 1);
    assert!(with(&mut s, |m| m.root()).is_err() && s.disk == a);
    // A partition in the free space.
    let mut d = a;
    for (h, e) in [(1usize, 2usize), (3999, 3995)] {
        let o = e * BS + 7 * 128;
        d[o..o + 32].fill(9);
        le(&mut d, o + 32, &600u64.to_le_bytes());
        le(&mut d, o + 40, &700u64.to_le_bytes());
        let c = crc32(&d[e * BS..][..4 * BS]);
        le(&mut d, h * BS + 88, &c.to_le_bytes());
        d[h * BS + 16..h * BS + 20].fill(0);
        let c = crc32(&d[h * BS..][..92]);
        le(&mut d, h * BS + 16, &c.to_le_bytes());
    }
    refused(d);
}
#[test]
#[ignore = "writes an image for the device test"]
fn write_image() {
    std::fs::write(std::env::var("OUT").unwrap(), image()).unwrap();
}
#[test]
fn recovery_is_not_mistaken_for_macos() {
    let macos = "/dev/disk4s1s1 on / (apfs, sealed, local, read-only, journaled)\n\
        /dev/disk4s5 on /System/Volumes/Data (apfs, local, journaled, nobrowse, protect, root data)\n";
    let recovery = "/dev/disk5s1 on / (apfs, sealed, local, read-only, journaled)\n\
        /dev/disk7 on /System/Volumes/Data (hfs, local, union, nobrowse)\n\
        /dev/disk4s5 on /Volumes/Data (apfs, local, journaled)\n\
        /dev/disk41s5 on /System/Volumes/Data (apfs, local)\n";
    assert!(crate::running_from(macos, "disk4").is_some());
    assert!(crate::running_from(recovery, "disk4").is_none());
}
#[test]
#[ignore = "asks this Mac; run in normal macOS with MACOS_UUID set to its APFS partition"]
fn normal_macos_is_refused() {
    let e = crate::prepare(&std::env::var("MACOS_UUID").unwrap()).unwrap_err();
    assert!(e.contains("only works in macOS Recovery"), "{e}");
}
/// Both headers and entry arrays, edited and sealed again.
fn edit(d: &mut [u8], which: &[usize], f: &dyn Fn(&mut [u8], &mut [u8])) {
    for h in which {
        let e = if *h == 1 { 2 } else { h - 4 };
        let mut header = d[h * BS..][..BS].to_vec();
        let mut entries = d[e * BS..][..4 * BS].to_vec();
        f(&mut header, &mut entries);
        le(&mut header, 88, &crc32(&entries).to_le_bytes());
        header[16..20].fill(0);
        let c = crc32(&header[..92]);
        le(&mut header, 16, &c.to_le_bytes());
        le(d, h * BS, &header);
        le(d, e * BS, &entries);
    }
}
#[test]
fn foreign_table_differences_are_refused() {
    let a = image();
    let try_all = |d: Vec<u8>| {
        let mut s = sim(d.clone(), 1);
        assert!(with(&mut s, |m| m.state()).is_err());
        assert!(with(&mut s, |m| m.front(false)).is_err());
        assert!(s.disk == d && s.pending.is_empty());
    };
    for h in [1, 3999] {
        // The macOS entry differs in one copy; a reserved byte does; the disk UUID does.
        let mut d = a.clone();
        edit(&mut d, &[h], &|_, e| e[128 + 40] ^= 1);
        try_all(d);
        let mut d = a.clone();
        edit(&mut d, &[h], &|_, e| e[100 * 128 + 60] ^= 1);
        try_all(d);
        let mut d = a.clone();
        edit(&mut d, &[h], &|h, _| h[56] ^= 1);
        try_all(d);
    }
    let mut d = a.clone();
    edit(&mut d, &[1, 3999], &|h, _| le(h, 80, &1024u32.to_le_bytes()));
    try_all(d);
}
#[test]
fn either_damaged_copy_is_repaired_from_the_other() {
    let a = image();
    for h in [1usize, 3999] {
        let mut d = a.clone();
        d[h * BS + 30] ^= 1;
        let mut s = sim(d, 1);
        assert!(!with(&mut s, |m| m.state()).unwrap().healthy);
        with(&mut s, |m| m.front(false)).unwrap();
        with(&mut s, |m| m.front(true)).unwrap();
        assert!(s.disk[..6 * BS] == a[..6 * BS] && s.disk[3995 * BS..] == a[3995 * BS..]);
    }
}
#[test]
fn real_write_limits_exclude_macos() {
    let l = &LAYOUT;
    // (first, end) of block 0, disk0s1, disk0s2 and disk0s7.
    for (a, b) in [(0, 1), (6, 140_806), (140_806, 171_039_243), (242_965_551, 244_276_260)] {
        for x in [a, a + 1, (a + b) / 2, b - 1] {
            assert!((x < a || x >= b) || (!l.may_write(x, 1) && !l.may_write(x, 2048)));
        }
        assert!(!l.may_write(a.saturating_sub(1), 2) || a == 0);
        assert!(!l.may_write(b - 1, 2));
    }
    assert!(l.may_write(1, 5) && !l.may_write(1, 6) && !l.may_write(0, 2));
    assert!(l.may_write(244_276_260, 5) && !l.may_write(244_276_259, 6) && !l.may_write(244_276_264, 2));
    assert!(!l.may_write(u64::MAX, 1) && !l.may_write(u64::MAX - 1, 4) && !l.may_write(1, 0));
}
#[test]
fn a_restored_header_does_not_restart_the_copy() {
    let (_, start) = cost(&image(), &|m| m.front(false));
    let (n, _) = cost(&start, &|m| m.root());
    let old = L.parts[3].first as usize;
    let mut late = 0;
    for cut in 0..n {
        let mut s = sim(start.clone(), 1);
        s.left = cut;
        let _ = with(&mut s, |m| m.root());
        s.left = usize::MAX;
        s.sync().unwrap();
        // Once part B is under way, something puts a LUKS header back.
        if with(&mut s, |m| m.state()).unwrap().journal.is_some_and(|j| j.state == 2) {
            late += 1;
            s.disk[old * BS..][..BS].copy_from_slice(&start[old * BS..][..BS]);
        }
        with(&mut s, |m| m.root()).unwrap();
        same(&start, Place::Front, &s.disk, Place::Final);
    }
    assert!(late > 5);
}
