//! Moving partitions left, safely interruptible at any write.
//!
//! front: stub, EFI and boot are copied into the free space, then the GPT is
//!   switched. Copies and originals never overlap, so this can be undone.
//! root: the partition is cut into A (as long as the gap) and B (the rest).
//!   A is copied into the gap. B then overwrites the start of the old A. Every
//!   block exists somewhere at all times; a journal says where.
use std::ops::Range;

pub type Result<T> = std::result::Result<T, String>;
pub const BS: usize = 4096;

pub trait Dev {
    fn blocks(&self) -> u64;
    fn read(&mut self, lba: u64, buf: &mut [u8]) -> Result<()>;
    fn write(&mut self, lba: u64, buf: &[u8]) -> Result<()>;
    /// Everything written before this survives a power loss after it.
    fn sync(&mut self) -> Result<()>;
}

#[derive(Clone, Copy)]
pub struct Part {
    pub name: &'static str,
    pub guid: &'static str,
    pub first: u64,
    pub blocks: u64,
}
pub struct Layout {
    pub disk_blocks: u64,
    /// stub, EFI, boot, root: adjacent, in disk order.
    pub parts: [Part; 4],
    /// Where the stub goes.
    pub target: u64,
    /// Two blocks that stay outside every partition.
    pub journal: u64,
    /// Blocks per read or write.
    pub chunk: u64,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Place {
    Original,
    Front,
    Final,
}

impl Layout {
    /// First and last block of each partition.
    pub fn at(&self, place: Place) -> [(u64, u64); 4] {
        let shift = self.parts[0].first - self.target;
        let mut out = self.parts.map(|p| (p.first, p.first + p.blocks - 1));
        if place != Place::Original {
            for e in &mut out[..3] {
                *e = (e.0 - shift, e.1 - shift);
            }
        }
        if place == Place::Final {
            out[3].0 -= shift; // the end stays, so root also grows
        }
        out
    }
    fn gap(&self) -> u64 {
        self.parts[0].first - self.target
    }
    fn front_blocks(&self) -> u64 {
        self.parts[3].first - self.parts[0].first
    }
    /// The only places that may ever be written: from the new stub to the end of
    /// root, the journal, and the two copies of the partition table.
    pub fn may_write(&self, lba: u64, blocks: u64) -> bool {
        let root = &self.parts[3];
        let inside = |a: u64, b: u64| blocks > 0 && lba >= a && lba.checked_add(blocks).is_some_and(|e| e <= b);
        inside(self.target, root.first + root.blocks)
            || inside(self.journal, self.journal + 2)
            || inside(1, 2 + ENTRY_BLOCKS)
            || inside(self.disk_blocks - 1 - ENTRY_BLOCKS, self.disk_blocks)
    }
    pub fn check(&self) -> Result<()> {
        let p = &self.parts;
        let adjacent = (0..3).all(|i| p[i].first + p[i].blocks == p[i + 1].first);
        let gap = self.gap();
        if adjacent
            && self.front_blocks() <= gap
            && gap < p[3].blocks
            && p[3].blocks <= 2 * gap
            && self.journal + 2 <= self.target
        {
            Ok(())
        } else {
            Err("this layout is not supported".into())
        }
    }
}

pub fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for b in data {
        c ^= *b as u32;
        for _ in 0..8 {
            c = (c >> 1) ^ (0xEDB8_8320 & (c & 1).wrapping_neg());
        }
    }
    !c
}
fn u32at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}
fn u64at(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().unwrap())
}
fn put(b: &mut [u8], i: usize, v: &[u8]) {
    b[i..i + v.len()].copy_from_slice(v);
}
pub fn guid(b: &[u8]) -> String {
    let order = [3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15];
    let mut s = String::new();
    for (n, i) in order.into_iter().enumerate() {
        if [4, 6, 8, 10].contains(&n) {
            s.push('-');
        }
        s += &format!("{:02X}", b[i]);
    }
    s
}
fn read(d: &mut dyn Dev, lba: u64, blocks: u64) -> Result<Vec<u8>> {
    let mut b = vec![0; blocks as usize * BS];
    d.read(lba, &mut b)?;
    Ok(b)
}

/// 128 entries of 128 bytes.
const ENTRY_BLOCKS: u64 = 4;
/// One copy of the GPT.
#[derive(Clone)]
pub struct Table {
    lba: u64,
    header: Vec<u8>,
    entries: Vec<u8>,
}
pub struct Entry {
    pub index: usize,
    pub guid: String,
    pub name: String,
    pub first: u64,
    pub last: u64,
}
impl Table {
    /// The outer error is a failed read, the inner one a damaged table.
    fn load(d: &mut dyn Dev, lba: u64) -> Result<Result<Self>> {
        let header = read(d, lba, 1)?;
        let at = if lba == 1 { 2 } else { lba - ENTRY_BLOCKS };
        let entries = read(d, at, ENTRY_BLOCKS)?;
        Ok(Self::parse(lba, at, header, entries))
    }
    fn parse(lba: u64, at: u64, header: Vec<u8>, entries: Vec<u8>) -> Result<Self> {
        let mut h = header[..92].to_vec();
        h[16..20].fill(0);
        let count = u32at(&header, 80) as u64;
        if &header[..8] != b"EFI PART"
            || u32at(&header, 12) != 92
            || crc32(&h) != u32at(&header, 16)
            || u64at(&header, 24) != lba
            || u32at(&header, 84) != 128
            || count != 128
        {
            return Err("damaged header".into());
        }
        if u64at(&header, 72) != at || u64at(&header, 40) < 2 + ENTRY_BLOCKS {
            return Err("entries in an unusual place".into());
        }
        if crc32(&entries) != u32at(&header, 88) {
            return Err("damaged entries".into());
        }
        Ok(Self { lba, header, entries })
    }
    fn usable(&self) -> Range<u64> {
        u64at(&self.header, 40)..u64at(&self.header, 48) + 1
    }
    pub fn used(&self) -> Vec<Entry> {
        let count = u32at(&self.header, 80) as usize;
        (0..count)
            .map(|i| (i, &self.entries[i * 128..(i + 1) * 128]))
            .filter(|(_, e)| e[..16].iter().any(|b| *b != 0))
            .map(|(i, e)| Entry {
                index: i + 1,
                guid: guid(&e[16..32]),
                name: String::from_utf16_lossy(
                    &e[56..128]
                        .chunks(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .take_while(|c| *c != 0)
                        .collect::<Vec<_>>(),
                ),
                first: u64at(e, 32),
                last: u64at(e, 40),
            })
            .collect()
    }
    pub fn place(&self, l: &Layout) -> Option<Place> {
        let used = self.used();
        [Place::Original, Place::Front, Place::Final].into_iter().find(|p| {
            l.parts.iter().zip(l.at(*p)).all(|(part, at)| {
                let mut same = used.iter().filter(|e| e.guid == part.guid);
                same.next().is_some_and(|e| (e.first, e.last) == at) && same.next().is_none()
            })
        })
    }
    /// The range must hold nothing except our own partitions.
    fn check_free(&self, l: &Layout, r: Range<u64>) -> Result<()> {
        let u = self.usable();
        if r.start < u.start || r.end > u.end {
            return Err("the destination is outside the usable disk".into());
        }
        for e in self.used() {
            let ours = l.parts.iter().any(|p| p.guid == e.guid);
            if !ours && e.first < r.end && r.start <= e.last {
                return Err(format!("partition {} ({}) is in the way", e.index, e.guid));
            }
        }
        Ok(())
    }
    fn moved(&self, l: &Layout, place: Place) -> Table {
        let mut t = self.clone();
        for (part, at) in l.parts.iter().zip(l.at(place)) {
            for e in self.used().iter().filter(|e| e.guid == part.guid) {
                let o = (e.index - 1) * 128;
                put(&mut t.entries, o + 32, &at.0.to_le_bytes());
                put(&mut t.entries, o + 40, &at.1.to_le_bytes());
            }
        }
        t.seal();
        t
    }
    fn seal(&mut self) {
        let n = u32at(&self.header, 80) as usize * 128;
        put(&mut self.header, 88, &crc32(&self.entries[..n]).to_le_bytes());
        self.header[16..20].fill(0);
        let c = crc32(&self.header[..92]);
        put(&mut self.header, 16, &c.to_le_bytes());
    }
    /// The same table as it belongs in the other copy's place.
    fn twin(&self) -> Table {
        let mut t = self.clone();
        t.lba = u64at(&self.header, 32);
        let n = (self.entries.len() / BS) as u64;
        let at = if t.lba == 1 { 2 } else { t.lba - n };
        put(&mut t.header, 24, &t.lba.to_le_bytes());
        put(&mut t.header, 32, &self.lba.to_le_bytes());
        put(&mut t.header, 72, &at.to_le_bytes());
        t.seal();
        t
    }
    fn store(&self, d: &mut dyn Dev) -> Result<()> {
        // Header and entries are adjacent, so this is a single write. It leaves
        // out unchanged blocks at the end, to keep the primary's as short as
        // possible: usually just the header and the first block of entries.
        let (at, bytes) = if self.lba == 1 {
            (1, [&self.header[..], &self.entries[..]].concat())
        } else {
            (u64at(&self.header, 72), [&self.entries[..], &self.header[..]].concat())
        };
        let n = (bytes.len() / BS) as u64;
        let now = read(d, at, n)?;
        let changed = (0..n as usize).rev().find(|i| now[i * BS..][..BS] != bytes[i * BS..][..BS]);
        if let Some(i) = changed {
            d.write(at, &bytes[..(i + 1) * BS])?;
        }
        d.sync()?;
        if read(d, at, n)? != bytes {
            return Err("the partition table did not read back as written".into());
        }
        Ok(())
    }
    fn same(&self, other: &Table) -> bool {
        self.header == other.header && self.entries == other.entries
    }
}

/// Zeroed journal blocks mean that no root move is under way.
#[derive(Clone, PartialEq, Debug)]
pub struct Journal {
    seq: u64,
    /// 1: A is copied and verified. The old LUKS headers may be overwritten.
    /// 2: they are, and B may be partly copied. 3: all copied.
    pub state: u8,
    digest: [u8; 32],
}
const MAGIC: &[u8; 16] = b"aurora-move v1\0\0";
impl Journal {
    fn load(d: &mut dyn Dev, l: &Layout) -> Result<Option<Self>> {
        let mut best: Option<Self> = None;
        for slot in 0..2 {
            let b = read(d, l.journal + slot, 1)?;
            if &b[..16] == MAGIC && crc32(&b[..BS - 4]) == u32at(&b, BS - 4) {
                let j = Journal { seq: u64at(&b, 16), state: b[24], digest: b[32..64].try_into().unwrap() };
                if !(1..=3).contains(&j.state) || u64at(&b, 64) != l.target || u64at(&b, 72) != l.parts[3].first {
                    return Err("the progress record is from another layout".into());
                }
                if best.as_ref().is_none_or(|x| x.seq < j.seq) {
                    best = Some(j);
                }
            }
        }
        Ok(best)
    }
    fn store(&self, d: &mut dyn Dev, l: &Layout) -> Result<()> {
        let mut b = vec![0; BS];
        put(&mut b, 0, MAGIC);
        put(&mut b, 16, &self.seq.to_le_bytes());
        b[24] = self.state;
        put(&mut b, 32, &self.digest);
        put(&mut b, 64, &l.target.to_le_bytes());
        put(&mut b, 72, &l.parts[3].first.to_le_bytes());
        let c = crc32(&b[..BS - 4]);
        put(&mut b, BS - 4, &c.to_le_bytes());
        d.write(l.journal + self.seq % 2, &b)?;
        d.sync()?;
        if Journal::load(d, l)?.as_ref() != Some(self) {
            return Err("the progress record did not read back".into());
        }
        Ok(())
    }
    /// Clears the older slot first, so a stale state never becomes current.
    fn clear(d: &mut dyn Dev, l: &Layout) -> Result<()> {
        if let Some(j) = Journal::load(d, l)? {
            for slot in [(j.seq + 1) % 2, j.seq % 2] {
                d.write(l.journal + slot, &[0; BS])?;
                d.sync()?;
            }
        }
        Ok(())
    }
}

pub struct Mover<'a> {
    pub d: &'a mut dyn Dev,
    pub l: &'a Layout,
    pub say: &'a mut dyn FnMut(&str),
    /// Called with done and total blocks.
    pub progress: &'a mut dyn FnMut(u64, u64),
    /// Set once the partition table may have been written.
    pub touched_table: bool,
}
pub struct State {
    pub table: Table,
    pub place: Place,
    /// Both copies of the table are whole and equal.
    pub healthy: bool,
    primary_ok: bool,
    pub journal: Option<Journal>,
}

impl Mover<'_> {
    /// Reads only.
    pub fn state(&mut self) -> Result<State> {
        self.l.check()?;
        if self.d.blocks() != self.l.disk_blocks {
            return Err("this is not the expected disk (its size differs)".into());
        }
        let last = self.l.disk_blocks - 1;
        let primary = Table::load(self.d, 1)?;
        let backup = Table::load(self.d, last)?;
        for t in [&primary, &backup].into_iter().flatten() {
            if u64at(&t.header, 32) != if t.lba == 1 { last } else { 1 } {
                return Err("the two partition tables do not belong together".into());
            }
        }
        // The backup is written first, so a whole primary is the older table.
        // At every switch both the older and the newer table are usable.
        let healthy = matches!((&primary, &backup), (Ok(a), Ok(b)) if a.twin().same(b));
        // An interrupted switch leaves copies that differ only in where our own
        // partitions are. Anything else is not ours to repair.
        if let (Ok(a), Ok(b)) = (&primary, &backup) {
            let known = b.place(self.l).is_some() && a.place(self.l).is_some();
            let at = |t: &Table| t.moved(self.l, Place::Original);
            if !healthy && !(known && at(a).twin().same(&at(b))) {
                return Err("the two copies of the partition table differ in a way this tool did not cause".into());
            }
        }
        let primary_ok = primary.is_ok();
        let table = match (primary, backup) {
            (Ok(a), _) => a,
            (Err(_), Ok(b)) => b.twin(),
            (Err(a), Err(b)) => return Err(format!("no usable partition table (primary: {a}, backup: {b})")),
        };
        let place = table.place(self.l).ok_or("the partitions are not where this tool expects them")?;
        table.check_free(self.l, self.l.target..self.l.parts[3].first + self.l.parts[3].blocks)?;
        for e in table.used() {
            if e.first < self.l.journal + 2 && self.l.journal <= e.last {
                return Err("the place for the progress record is in use".into());
            }
        }
        let journal = Journal::load(self.d, self.l)?;
        if journal.is_some() && place == Place::Original {
            return Err("a progress record exists, but the partitions are in their original place".into());
        }
        Ok(State { table, place, healthy, primary_ok, journal })
    }
    fn heal(&mut self, s: &State) -> Result<()> {
        if !s.healthy {
            (self.say)("Repairing the partition table: making both copies the same");
            self.touched_table = true;
            // Leave the copy that is being kept alone.
            if s.primary_ok { s.table.twin().store(self.d)? } else { s.table.store(self.d)? }
        }
        Ok(())
    }
    fn switch(&mut self, from: &Table, place: Place) -> Result<()> {
        let now = self.state()?;
        if !now.healthy || !now.table.same(from) {
            return Err("the partition table changed meanwhile".into());
        }
        (self.say)("Switching the partition table");
        self.touched_table = true;
        let new = from.moved(self.l, place);
        new.twin().store(self.d)?;
        new.store(self.d)?;
        let now = self.state()?;
        if !now.healthy || now.place != place {
            return Err("the new partition table did not read back".into());
        }
        Ok(())
    }
    /// Checks for the expected contents at the given starts.
    pub fn contents(&mut self, place: Place) -> Result<()> {
        let at = self.l.at(place);
        let magics: [(&[u8], usize); 4] =
            [(b"NXSB", 32), (&[0x55, 0xAA], 510), (&[0x53, 0xEF], 1080), (b"LUKS\xba\xbe", 0)];
        for (i, (magic, off)) in magics.into_iter().enumerate() {
            let b = read(self.d, at[i].0, 1)?;
            if &b[off..off + magic.len()] != magic {
                return Err(format!("{} does not contain what it should", self.l.parts[i].name));
            }
        }
        Ok(())
    }
    /// Checks a LUKS2 header with its checksum. Returns the block of its second
    /// copy, relative to the start, and whether it fills its partition.
    pub fn luks(&mut self, start: u64) -> Result<(u64, bool)> {
        let bad = |why: &str| Err(format!("root's LUKS header at block {start}: {why}"));
        let b = read(self.d, start, 1)?;
        let be = |b: &[u8], i: usize| u64::from_be_bytes(b[i..i + 8].try_into().unwrap());
        let size = be(&b, 8);
        if &b[..6] != b"LUKS\xba\xbe" || b[6..8] != [0, 2] {
            return bad("not LUKS2");
        }
        if !size.is_power_of_two() || !(0x4000..=0x40_0000).contains(&size) || &b[72..79] != b"sha256\0" {
            return bad("unusual size or checksum");
        }
        let second = size / BS as u64;
        for (at, magic) in [(0, b"LUKS\xba\xbe"), (second, b"SKUL\xba\xbe")] {
            let mut h = read(self.d, start + at, second)?;
            let sum = h[448..480].to_vec();
            h[448..512].fill(0);
            let mut sha = crate::Sha::new();
            sha.update(&h);
            if &h[..6] != magic || be(&h, 8) != size || be(&h, 256) != at * BS as u64 || sha.finish()[..] != sum {
                return bad("one of its two copies is damaged");
            }
            if at != 0 {
                break;
            }
        }
        let json = read(self.d, start, second)?;
        Ok((second, json[BS..].windows(16).any(|w| w == b"\"size\":\"dynamic\"")))
    }
    fn each(&mut self, blocks: u64, f: &mut dyn FnMut(&mut Self, u64, u64) -> Result<()>) -> Result<()> {
        let mut off = 0;
        while off < blocks {
            let n = self.l.chunk.min(blocks - off);
            f(self, off, n)?;
            off += n;
            (self.progress)(off, blocks);
        }
        Ok(())
    }
    pub fn copy(&mut self, src: u64, dst: u64, blocks: u64) -> Result<()> {
        self.each(blocks, &mut |m, off, n| {
            let b = read(m.d, src + off, n)?;
            m.d.write(dst + off, &b)
        })?;
        self.d.sync()
    }
    fn compare(&mut self, a: u64, b: u64, blocks: u64) -> Result<[u8; 32]> {
        let mut h = crate::Sha::new();
        self.each(blocks, &mut |m, off, n| {
            let x = read(m.d, a + off, n)?;
            if x != read(m.d, b + off, n)? {
                return Err(format!("the copy differs from the original near block {}", a + off));
            }
            h.update(&x);
            Ok(())
        })?;
        Ok(h.finish())
    }
    fn digest(&mut self, a: u64, blocks: u64) -> Result<[u8; 32]> {
        let mut h = crate::Sha::new();
        self.each(blocks, &mut |m, off, n| {
            h.update(&read(m.d, a + off, n)?);
            Ok(())
        })?;
        Ok(h.finish())
    }
    /// Read everything that a step would copy.
    pub fn readable(&mut self, first: u64, blocks: u64) -> Result<()> {
        self.each(blocks, &mut |m, off, n| read(m.d, first + off, n).map(drop))
    }

    /// Move stub, EFI and boot left, or back.
    pub fn front(&mut self, undo: bool) -> Result<()> {
        let (from, to) =
            if undo { (Place::Front, Place::Original) } else { (Place::Original, Place::Front) };
        let s = self.state()?;
        if s.journal.is_some() || s.place == Place::Final {
            return Err("root has started to move; this step is no longer possible".into());
        }
        self.heal(&s)?;
        if s.place == to {
            (self.say)("Already done.");
            return Ok(());
        }
        self.contents(from)?;
        let (src, dst, n) = (self.l.at(from)[0].0, self.l.at(to)[0].0, self.l.front_blocks());
        (self.say)("Copying stub, EFI and boot");
        self.copy(src, dst, n)?;
        (self.say)("Comparing the copies with the originals");
        self.compare(src, dst, n)?;
        self.switch(&s.table, to)?;
        self.contents(to)
    }

    /// Move root left and extend it. Continues an interrupted move.
    pub fn root(&mut self) -> Result<()> {
        let s = self.state()?;
        if s.place == Place::Original {
            return Err("move the front partitions first".into());
        }
        self.heal(&s)?;
        if s.place == Place::Final {
            Journal::clear(self.d, self.l)?;
            (self.say)("Already done.");
            return Ok(());
        }
        let old = self.l.parts[3].first;
        let new = self.l.at(Place::Final)[3].0;
        let a = self.l.gap();
        let b = self.l.parts[3].blocks - a;
        let mut journal = s.journal;
        // The first thing to go is the old root's first block. Unless it is B's, or
        // torn between A's and B's, B has not started. Aurora may then have run
        // and changed the old root since A was copied, so copy A again.
        if journal.as_ref().is_some_and(|j| j.state == 1) {
            // An unreadable block counts as a damaged one.
            let now = read(self.d, old, 1).ok();
            let (was, will) = (read(self.d, new, 1)?, read(self.d, old + a, 1)?);
            let ours = now.as_ref().is_some_and(|now| {
                (0..BS).step_by(512).all(|i| {
                    let sector = &now[i..i + 512];
                    sector == &was[i..i + 512] || sector == &will[i..i + 512]
                })
            });
            if now.as_ref() == Some(&was) || !ours {
                if self.luks(old).is_ok() {
                    Journal::clear(self.d, self.l)?;
                    journal = None;
                } else {
                    // Perhaps a torn write left garbage. If everything else in the
                    // old A equals the copy, nobody changed it: go on.
                    (self.say)("The old LUKS header is damaged. Comparing the rest of part A");
                    self.compare(old + 1, new + 1, a - 1).map_err(|e| {
                        format!("the old root is damaged and no longer matches its copy ({e}). Do NOT start Aurora; GET HELP")
                    })?;
                }
            }
        }
        let mut j = match journal {
            Some(j) => {
                (self.say)("Continuing an interrupted move");
                j
            }
            None => {
                self.contents(Place::Front)?;
                self.luks(old)?;
                (self.say)("Copying part A of root into the free space");
                self.copy(old, new, a)?;
                (self.say)("Comparing part A with the original");
                let digest = self.compare(old, new, a)?;
                (self.say)("Checking that part B can be read");
                self.readable(old + a, b)?;
                let j = Journal { seq: 1, state: 1, digest };
                j.store(self.d, self.l)?;
                j
            }
        };
        if j.state == 1 {
            // Overwrite the first block of both old LUKS headers, in this order, so
            // that Aurora cannot open the old root any more. Only then record that
            // B has started. A block that is already done is not written again: so a
            // damaged first block always means that the second header is untouched,
            // which the comparison above relies on.
            let (second, _) = self.luks(new)?;
            for at in [0, second] {
                let block = read(self.d, old + a + at, 1)?;
                if read(self.d, old + at, 1).ok().as_ref() != Some(&block) {
                    self.d.write(old + at, &block)?;
                }
                self.d.sync()?;
            }
            j = Journal { seq: j.seq + 1, state: 2, digest: j.digest };
            j.store(self.d, self.l)?;
        }
        if j.state == 2 {
            (self.say)("Copying part B of root over the old part A");
            self.copy(old + a, new + a, b)?;
            (self.say)("Comparing part B with the original");
            self.compare(old + a, new + a, b)?;
            j = Journal { seq: j.seq + 1, state: 3, digest: j.digest };
            j.store(self.d, self.l)?;
        }
        (self.say)("Checking part A once more");
        if self.digest(new, a)? != j.digest {
            return Err("part A changed since it was copied. Running this again will not help. Do NOT start Aurora; GET HELP".into());
        }
        self.contents(Place::Final)?;
        self.switch(&s.table, Place::Final)?;
        Journal::clear(self.d, self.l)
    }
}
