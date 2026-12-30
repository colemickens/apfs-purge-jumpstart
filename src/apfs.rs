// Apple File System Reference (2020), physical objects and container checkpoints.
// Decode little-endian bytes explicitly. Never cast disk data to native structs.
use crate::{Result, sha};
use std::{collections::BTreeMap, fs::File, os::unix::fs::FileExt};

pub const B: usize = 4096;
const J: usize = 1272;
const MOD: u64 = 0xffff_ffff;
pub fn checksum(b: &[u8]) -> u64 {
    let (mut a, mut c) = (0u64, 0u64);
    for word in b[8..].as_chunks::<4>().0 {
        a = (a + u32at(word, 0) as u64) % MOD;
        c = (c + a) % MOD;
    }
    let x = MOD - (a + c) % MOD;
    x | ((MOD - (a + x) % MOD) << 32)
}
fn u32at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}
fn q(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().unwrap())
}
fn checked(b: &[u8]) -> bool {
    q(b, 0) == checksum(b)
}
fn kind(b: &[u8]) -> u32 {
    u32at(b, 24) & 0xffff
}
fn fits(p: u64, n: u64, total: u64) -> bool {
    p > 0 && n > 0 && p < total && n <= total - p
}
pub fn cleared(b: &[u8]) -> Vec<u8> {
    let mut out = b.to_vec();
    out[J..J + 8].fill(0);
    let sum = checksum(&out);
    out[..8].copy_from_slice(&sum.to_le_bytes());
    out
}
pub trait Blocks {
    fn fill(&self, buf: &mut [u8], p: u64) -> Result<()>;
}
impl Blocks for File {
    fn fill(&self, buf: &mut [u8], p: u64) -> Result<()> {
        Ok(self.read_exact_at(buf, p.checked_mul(B as u64).ok_or("offset overflow")?)?)
    }
}
/// The disk as it was when `saved` was taken, wherever `saved` has a block.
pub struct Overlay<'a> {
    pub disk: &'a File,
    pub saved: &'a BTreeMap<u64, Vec<u8>>,
}
impl Blocks for Overlay<'_> {
    fn fill(&self, buf: &mut [u8], p: u64) -> Result<()> {
        self.disk.fill(buf, p)?;
        for (i, out) in buf.as_chunks_mut::<B>().0.iter_mut().enumerate() {
            if let Some(b) = self.saved.get(&(p + i as u64)) {
                out.copy_from_slice(b)
            }
        }
        Ok(())
    }
}
pub fn read(f: &dyn Blocks, p: u64) -> Result<Vec<u8>> {
    let mut b = vec![0; B];
    f.fill(&mut b, p)?;
    Ok(b)
}
fn uuid(b: &[u8]) -> String {
    let mut id = String::new();
    for (i, v) in b.iter().enumerate() {
        if [4, 6, 8, 10].contains(&i) {
            id.push('-')
        }
        id.push_str(&format!("{v:02x}"))
    }
    id
}

#[derive(Debug, PartialEq)]
pub struct Driver {
    pub ranges: Vec<(u64, u64)>, // header first, then physical extents in logical order
    pub bytes: usize,
    pub hash: String,
    pub machine: Option<u16>,
    pub version: Option<u64>,
    pub efi: bool,
}
impl Driver {
    fn new(ranges: Vec<(u64, u64)>, payload: &[u8]) -> Self {
        let pe = u32at(payload, 60) as usize;
        let valid = payload.starts_with(b"MZ")
            && pe >= 64
            && pe + 96 <= payload.len()
            && &payload[pe..pe + 4] == b"PE\0\0";
        let machine = valid.then(|| u32at(payload, pe + 4) as u16);
        let efi = valid
            && u32at(payload, pe + 24) as u16 == 0x20b
            && matches!(u32at(payload, pe + 92) as u16, 11 | 12);
        let version = if valid {
            payload
                .windows(48)
                .find(|v| {
                    v.starts_with(b"APFS")
                        && u32at(v, 4) == (u32at(payload, pe + 68)).rotate_left(16)
                        && v[20] == b'/'
                        && v[23] == b'/'
                        && v[34] == b':'
                })
                .map(|v| q(v, 8))
        } else {
            None
        };
        Self {
            ranges,
            bytes: payload.len(),
            hash: sha(payload),
            machine,
            version,
            efi,
        }
    }
}
#[derive(PartialEq)]
pub struct State {
    pub id: String,
    pub blocks: u64,
    pub xid: u64,
    pub cp: u64,
    pub driver: Option<Driver>,
    pub saved: BTreeMap<u64, Vec<u8>>,
    pub descriptors: usize,
    pub free_blocks: u64,
    space_manager: Vec<u8>,
}
impl State {
    pub fn block(&self) -> &[u8] {
        &self.saved[&0]
    }
    pub fn latest(&self) -> &[u8] {
        &self.saved[&self.cp]
    }
    pub fn show(&self) {
        println!(
            "Container {}  ·  {} bytes  ·  {B}-byte blocks",
            self.id,
            self.blocks * B as u64
        );
        println!(
            "Block zero XID {}   Jumpstart {}",
            q(self.block(), 16),
            q(self.block(), J)
        );
        println!(
            "Checkpoint {} at block {}   Jumpstart {}   ({} checksummed descriptors)",
            self.xid,
            self.cp,
            q(self.latest(), J),
            self.descriptors
        );
        if let Some(d) = &self.driver {
            println!(
                "Driver {} bytes   PE machine {}   APFS build {}",
                d.bytes,
                d.machine.map_or("unknown".into(), |m| format!("0x{m:04x}")),
                d.version.map_or("unknown".into(), |v| v.to_string())
            );
            println!("SHA-256 {}", d.hash);
            for (i, &(start, n)) in d.ranges.iter().enumerate() {
                println!(
                    "  {} {start}..{} ({n} blocks)",
                    if i == 0 { "Header" } else { "Payload" },
                    start + n - 1
                )
            }
        } else {
            println!("No driver referenced by this checkpoint.")
        }
        if q(self.block(), J) != q(self.latest(), J) {
            println!("WARNING: block zero and checkpoint disagree.")
        }
    }
    pub fn eligible(&self) -> Result<&Driver> {
        let d = self.driver.as_ref().ok_or("Jumpstart is absent")?;
        ensure!(
            q(self.block(), 16) == self.xid
                && self.block()[8..984] == self.latest()[8..984]
                && q(self.block(), J) == q(self.latest(), J),
            "block zero and checkpoint differ; require a clean offline store"
        );
        ensure!(
            d.machine == Some(0x8664) && d.efi && d.version.is_some(),
            "expected an x86-64 EFI driver with an APFS version record"
        );
        ensure!(
            q(self.latest(), 1248) == 0 && q(self.latest(), 64) & !3 == 0,
            "busy or unsupported container features"
        );
        // Removal must agree with the checkpoint's own circular descriptor span.
        let nx = self.latest();
        let base = q(nx, 112);
        let count = u64::from(u32at(nx, 104));
        let first = u64::from(u32at(nx, 136));
        let len = u64::from(u32at(nx, 140));
        ensure!(
            first < count
                && (2..=count).contains(&len)
                && (first + len) % count == u64::from(u32at(nx, 128))
                && base + (first + len - 1) % count == self.cp
                && q(nx, 96) == self.xid.checked_add(1).ok_or("transaction overflow")?,
            "checkpoint location or next XID does not agree with the ring"
        );
        for i in 0..len - 1 {
            let p = base + (first + i) % count;
            let map = self.saved.get(&p).ok_or("missing checkpoint map")?;
            ensure!(
                kind(map) == 12
                    && q(map, 8) == p
                    && q(map, 16) == self.xid
                    && (u32at(map, 32) & 1 != 0) == (i == len - 2),
                "unexpected checkpoint map sequence"
            );
        }
        Ok(d)
    }
    pub fn recheck(&self, f: &dyn Blocks) -> Result<()> {
        for (&p, b) in &self.saved {
            ensure!(
                read(f, p)? == *b,
                "metadata changed during inspection; retry offline"
            );
        }
        Ok(())
    }
}
pub type Recorded = (String, u64, Vec<(u64, u64)>);
/// Container UUID, checkpoint XID and driver ranges recorded in a backup, without
/// needing the disk to still be at that checkpoint.
pub fn recorded(saved: &BTreeMap<u64, Vec<u8>>) -> Result<Recorded> {
    let sb = saved.get(&0).ok_or("backup has no superblock")?;
    ensure!(superblock(sb), "backup has an invalid superblock");
    let jump = q(sb, J);
    let h = saved.get(&jump).ok_or("backup has no driver header")?;
    ensure!(
        jump != 0 && checked(h) && q(h, 8) == jump && &h[32..36] == b"JSDR",
        "backup has an invalid driver header"
    );
    let count = u32at(h, 44) as usize;
    ensure!((1..=(B - 176) / 16).contains(&count), "bad extent count");
    let mut ranges = vec![(jump, 1)];
    ranges.extend((0..count).map(|i| (q(h, 176 + i * 16), q(h, 184 + i * 16))));
    ensure!(
        ranges.iter().all(|&(p, n)| n > 0
            && n <= saved.len() as u64
            && fits(p, n, q(sb, 40))
            && (p..p + n).all(|b| saved.contains_key(&b))),
        "backup does not hold the whole driver"
    );
    Ok((uuid(&sb[72..88]), q(sb, 16), ranges))
}
fn superblock(b: &[u8]) -> bool {
    &b[32..36] == b"NXSB" && kind(b) == 1 && u32at(b, 36) == B as u32 && checked(b)
}
pub fn scan(f: &dyn Blocks, bytes: u64, expected: Option<&str>) -> Result<State> {
    let sb = read(f, 0)?;
    ensure!(
        superblock(&sb),
        "invalid APFS superblock, checksum or unsupported block size (requires 4096)"
    );
    let blocks = q(&sb, 40);
    let id = uuid(&sb[72..88]);
    ensure!(
        expected.is_none_or(|e| e.eq_ignore_ascii_case(&id)) && sb[72..88] != [0; 16],
        "container UUID mismatch"
    );
    ensure!(
        blocks.checked_mul(B as u64) == Some(bytes) && q(&sb, 64) & 0x100 == 0,
        "size mismatch or Fusion container"
    );
    let base = q(&sb, 112);
    let n = u32at(&sb, 104) as u64;
    ensure!(
        (2..=4096).contains(&n) && fits(base, n, blocks),
        "unsupported descriptor ring"
    );
    let db = q(&sb, 120);
    let dn = u64::from(u32at(&sb, 108));
    ensure!(
        fits(db, dn, blocks) && (db + dn <= base || base + n <= db),
        "invalid checkpoint data range"
    );
    let mut ring = vec![0; n as usize * B];
    f.fill(&mut ring, base)?;
    let mut candidates = BTreeMap::new();
    for (i, b) in ring.as_chunks::<B>().0.iter().enumerate() {
        if b[32..36] == *b"NXSB" && b[72..88] == sb[72..88] {
            ensure!(superblock(b), "bad checkpoint superblock in ring");
            ensure!(
                candidates.insert(q(b, 16), (base + i as u64, b)).is_none(),
                "duplicate checkpoint XID"
            );
        }
    }
    let (&xid, &(cp, nx)) = candidates.last_key_value().ok_or("no checkpoint")?;
    ensure!(
        xid >= q(&sb, 16)
            && xid > 0
            && q(nx, 40) == blocks
            && q(nx, 112) == base
            && q(nx, 120) == db
            && u64::from(u32at(nx, 108)) == dn
            && u32at(nx, 104) as u64 == n,
        "stale or mismatched descriptor ring"
    );
    let mut s = State {
        id,
        blocks,
        xid,
        cp,
        driver: None,
        saved: BTreeMap::from([(0, sb), (cp, nx.to_vec())]),
        descriptors: candidates.len(),
        free_blocks: 0,
        space_manager: Vec::new(),
    };
    let jump = q(nx, J);
    if jump != 0 {
        ensure!(fits(jump, 1, blocks), "header out of range");
        let h = read(f, jump)?;
        ensure!(
            checked(&h)
                && q(&h, 8) == jump
                && q(&h, 16) <= xid
                && u32at(&h, 24) == 0x40000014
                && u32at(&h, 28) == 0
                && &h[32..36] == b"JSDR"
                && u32at(&h, 36) == 1,
            "invalid Jumpstart header"
        );
        let len = u32at(&h, 40) as usize;
        let count = u32at(&h, 44) as usize;
        ensure!(
            (64..=16 * 1024 * 1024).contains(&len)
                && (1..=(B - 176) / 16).contains(&count)
                && h[48..176].iter().all(|x| *x == 0),
            "unsupported length, extent count or reserved fields"
        );
        let mut ranges = vec![(jump, 1)];
        let mut remaining = len.div_ceil(B) as u64;
        for i in 0..count {
            let p = q(&h, 176 + i * 16);
            let k = q(&h, 184 + i * 16);
            ensure!(
                fits(p, k, blocks) && k <= remaining,
                "invalid payload extent"
            );
            ranges.push((p, k));
            remaining -= k;
        }
        ensure!(remaining == 0, "payload length does not match extents");
        let mut reserved = vec![
            (base, n),
            (q(nx, 120), u32at(nx, 108) as u64),
            (q(nx, 1240), q(nx, 1248)),
            (q(nx, 1296), q(nx, 1304)),
            (q(nx, 1392), q(nx, 1400)),
        ];
        for &(p, k) in &ranges {
            for &(a, m) in &reserved {
                ensure!(
                    m == 0 || (fits(a, m, blocks) && (a + m <= p || p + k <= a)),
                    "overlap with reserved area or another extent"
                );
            }
            reserved.push((p, k));
        }
        s.saved.insert(jump, h);
        let mut data = Vec::with_capacity(len.div_ceil(B) * B);
        for &(start, num) in &ranges[1..] {
            for p in start..start + num {
                let b = read(f, p)?;
                data.extend_from_slice(&b);
                s.saved.insert(p, b);
            }
        }
        s.driver = Some(Driver::new(ranges, &data[..len]));
    }
    allocations(f, &mut s, nx, &ring)?;
    let mut current = vec![0; ring.len()];
    f.fill(&mut current, base)?;
    ensure!(ring == current, "checkpoint ring changed during read");
    s.recheck(f)?;
    Ok(s)
}

fn object<'a>(f: &dyn Blocks, s: &'a mut State, p: u64, t: u32) -> Result<&'a [u8]> {
    ensure!(
        p > 0 && p < s.blocks,
        "allocation metadata address out of range"
    );
    let b = s.saved.entry(p).or_insert(read(f, p)?);
    ensure!(
        kind(b) == t && checked(b) && q(b, 16) <= s.xid && q(b, 8) == p,
        "invalid allocation metadata object"
    );
    Ok(b)
}
fn allocations(f: &dyn Blocks, s: &mut State, nx: &[u8], ring: &[u8]) -> Result<()> {
    let base = q(nx, 120);
    let count = u32at(nx, 108) as u64;
    ensure!(fits(base, count, s.blocks), "bad checkpoint data area");
    let mut sm = Vec::new();
    for (i, b) in ring.as_chunks::<B>().0.iter().enumerate() {
        if kind(b) != 12 || q(b, 16) != s.xid {
            continue;
        }
        ensure!(
            checked(b) && u32at(b, 36) as usize <= (B - 40) / 40,
            "invalid checkpoint map"
        );
        s.saved.insert(q(nx, 112) + i as u64, b.to_vec());
        for e in b[40..]
            .as_chunks::<40>()
            .0
            .iter()
            .take(u32at(b, 36) as usize)
        {
            if q(e, 24) != q(nx, 152) {
                continue;
            }
            let bytes = u32at(e, 8) as usize;
            let first = q(e, 32);
            ensure!(
                sm.is_empty()
                    && (B..=64 * B).contains(&bytes)
                    && bytes.is_multiple_of(B)
                    && (bytes / B) as u64 <= count
                    && (base..base + count).contains(&first),
                "ambiguous or unsupported space manager"
            );
            for k in 0..bytes / B {
                let p = base + (first - base + k as u64) % count;
                let raw = read(f, p)?;
                sm.extend_from_slice(&raw);
                s.saved.insert(p, raw);
            }
        }
    }
    ensure!(
        !sm.is_empty()
            && checked(&sm)
            && kind(&sm) == 5
            && q(&sm, 8) == q(nx, 152)
            && q(&sm, 16) <= s.xid
            && u32at(&sm, 32) == B as u32
            && q(&sm, 48) == s.blocks
            && q(&sm, 96) == 0,
        "invalid or unsupported space manager"
    );
    s.space_manager = sm.clone();
    s.free_blocks = q(&sm, 72);
    ensure!(s.free_blocks <= s.blocks, "bad container free count");
    if let Some(driver) = &s.driver {
        check_bits(f, s, &sm, &driver.ranges.clone(), true)?;
    }
    Ok(())
}
pub fn released(f: &dyn Blocks, before: &State, after: &mut State) -> Result<()> {
    let ranges = &before.driver.as_ref().ok_or("no initial driver")?.ranges;
    let n: u64 = ranges.iter().map(|r| r.1).sum();
    ensure!(
        before.free_blocks.checked_add(n) == Some(after.free_blocks),
        "unexpected free count after repair"
    );
    let sm = after.space_manager.clone();
    check_bits(f, after, &sm, ranges, false)?;
    after.recheck(f)
}
fn check_bits(
    f: &dyn Blocks,
    s: &mut State,
    sm: &[u8],
    ranges: &[(u64, u64)],
    allocated: bool,
) -> Result<()> {
    let bpc = u32at(sm, 36) as u64;
    let per = u32at(sm, 40) as u64;
    let cabper = u32at(sm, 44) as u64;
    let off = u32at(sm, 80) as usize;
    ensure!(
        bpc == 32768
            && (1..=126).contains(&per)
            && off >= 256
            && off < sm.len()
            && q(sm, 56) == s.blocks.div_ceil(bpc),
        "invalid chunk geometry"
    );
    for &(mut p, n) in ranges {
        let end = p + n;
        for (a, k) in [
            (q(sm, 176), q(sm, 152)),
            (q(sm, 168), u32at(sm, 164) as u64),
        ] {
            ensure!(
                fits(a, k, s.blocks) && (end <= a || a + k <= p),
                "Jumpstart overlaps space manager pool"
            );
        }
        while p < end {
            let chunk = p / bpc;
            let ci = chunk / per;
            let slot = chunk % per;
            ensure!(ci < u32at(sm, 64) as u64, "CIB index out of range");
            let cab_count = u32at(sm, 68) as u64;
            let index = if cab_count > 0 {
                ensure!(
                    (1..=507).contains(&cabper) && ci / cabper < cab_count,
                    "invalid CAB index"
                );
                ci / cabper
            } else {
                ci
            };
            ensure!(
                off + 8 * index as usize + 8 <= sm.len(),
                "space manager index out of range"
            );
            let mut addr = q(sm, off + 8 * index as usize);
            if cab_count > 0 {
                let cab = object(f, s, addr, 6)?;
                ensure!(
                    u32at(cab, 32) as u64 == index && ci % cabper < u32at(cab, 36) as u64,
                    "unexpected CAB"
                );
                addr = q(cab, 40 + 8 * (ci % cabper) as usize);
            }
            let cib = object(f, s, addr, 7)?;
            ensure!(
                u32at(cib, 32) as u64 == ci && slot < u32at(cib, 36) as u64,
                "unexpected CIB"
            );
            let e = &cib[40 + 32 * slot as usize..];
            let first = q(e, 8);
            let bits = u32at(e, 16) as u64;
            let free = u32at(e, 20) as u64;
            let map = q(e, 24);
            let tx = q(e, 0);
            ensure!(
                tx <= s.xid
                    && first == chunk * bpc
                    && bits == bpc.min(s.blocks - first)
                    && (map > 0 || (!allocated && free == bits))
                    && map < s.blocks,
                "bad chunk or unallocated range"
            );
            let bitmap = if map == 0 { vec![0; B] } else { read(f, map)? };
            let set = |k: u64| bitmap[(k / 8) as usize] & (1 << (k % 8)) != 0;
            ensure!(
                (0..bits).filter(|k| !set(*k)).count() as u64 == free,
                "allocation free count mismatch"
            );
            let stop = end.min(first + bits);
            ensure!(
                (p..stop).all(|k| set(k - first) == allocated),
                "unexpected Jumpstart allocation state"
            );
            if map != 0 {
                s.saved.insert(map, bitmap);
            }
            p = stop;
        }
    }
    Ok(())
}
