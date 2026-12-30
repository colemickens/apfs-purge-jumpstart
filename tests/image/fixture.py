"""Offline helpers for the disposable-image tests. Never point these at a device.

extract GPT STORE OFFSET SIZE   sparse copy of a partition out of a GPT image
insert  GPT STORE OFFSET        sparse copy back
inject  STORE HEADER PAYLOAD    embed an inert fake EFI driver, updating allocations
"""
import os, stat, struct, sys

B = 4096
LEN = 744568  # same payload size as the driver on the real disk
M = 0xFFFFFFFF


def cksum(b):
    a = c = 0
    for (w,) in struct.iter_unpack("<I", b[8:]):
        a = (a + w) % M
        c = (c + a) % M
    x = M - (a + c) % M
    return x | ((M - (a + x) % M) << 32)


def u32(b, i): return struct.unpack_from("<I", b, i)[0]
def u64(b, i): return struct.unpack_from("<Q", b, i)[0]
def p32(b, i, v): struct.pack_into("<I", b, i, v)
def p64(b, i, v): struct.pack_into("<Q", b, i, v)
def seal(b): p64(b, 0, cksum(b))


def regular(path, flags):
    fd = os.open(path, flags | os.O_NOFOLLOW, 0o600)
    assert stat.S_ISREG(os.fstat(fd).st_mode), "regular files only"
    return fd


def sparse_copy(src, dst, so, do, size):
    pos, end = so, so + size
    while pos < end:
        try:
            pos = os.lseek(src, pos, os.SEEK_DATA)
        except OSError:
            break
        hole = min(os.lseek(src, pos, os.SEEK_HOLE), end)
        while pos < hole:
            data = os.pread(src, min(1 << 22, hole - pos), pos)
            os.pwrite(dst, data, pos - so + do)
            pos += len(data)


def fake_driver():
    d = bytearray((i * 37 + 11) & 0xFF for i in range(LEN))
    d[:4096] = bytes(4096)
    d[:2] = b"MZ"
    p32(d, 60, 128)
    d[128:132] = b"PE\0\0"
    p32(d, 132, 0x8664)
    p32(d, 152, 0x20B)
    p32(d, 220, 11)
    d[576:580] = b"APFS"
    p64(d, 584, 123)
    d[592:602] = b"2026/07/11"
    d[608:616] = b"15:03:25"
    return bytes(d)


def inject(path, header, payload):
    fd = regular(path, os.O_RDWR)
    rd = lambda p, n=1: bytearray(os.pread(fd, n * B, p * B))
    wr = lambda p, b: os.pwrite(fd, b, p * B)
    sb = rd(0)
    assert sb[32:36] == b"NXSB" and u64(sb, 1272) == 0
    base, n = u64(sb, 112), u32(sb, 104)
    ring = [rd(base + i) for i in range(n)]
    xid, cp = max((u64(b, 16), i) for i, b in enumerate(ring) if b[32:36] == b"NXSB")
    nx = ring[cp]
    assert nx[8:984] == sb[8:984], "store was not cleanly detached"
    # Locate the space manager through the checkpoint maps.
    db, dn = u64(nx, 120), u32(nx, 108)
    where = None
    for b in ring:
        if u32(b, 24) & 0xFFFF == 12 and u64(b, 16) == xid:
            for k in range(u32(b, 36)):
                e = 40 + 40 * k
                if u64(b, e + 24) == u64(nx, 152):
                    where = u64(b, e + 32), u32(b, e + 8) // B
    first, blocks = where
    spots = [db + (first - db + k) % dn for k in range(blocks)]
    sm = bytearray().join(rd(p) for p in spots)
    assert u64(sm, 0) == cksum(sm) and u32(sm, 68) == 0
    per, off = u32(sm, 40), u32(sm, 80)
    npay = -(-LEN // B)

    def pool_block():
        """Allocate one block of the space manager's internal pool."""
        slot = struct.unpack_from("<H", sm, u32(sm, 328))[0]
        at = u64(sm, 168) + slot
        bits = rd(at)
        for k in range(min(u64(sm, 152), B * 8)):
            if not bits[k // 8] >> (k % 8) & 1:
                bits[k // 8] |= 1 << (k % 8)
                wr(at, bits)
                return u64(sm, 176) + k
        raise SystemExit("pool full")

    for start, count in ((header, 1), (payload, npay)):
        chunk = start // 32768
        assert (start + count - 1) // 32768 == chunk
        addr = u64(sm, off + 8 * (chunk // per))
        cib = rd(addr)
        e = 40 + 32 * (chunk % per)
        assert u64(cib, e + 8) == chunk * 32768
        if u64(cib, e + 24):
            bitmap = rd(u64(cib, e + 24))
        else:
            bitmap = bytearray(B)
            p64(cib, e + 24, pool_block())
        for p in range(start, start + count):
            k = p % 32768
            assert not bitmap[k // 8] >> (k % 8) & 1, "target block in use"
            bitmap[k // 8] |= 1 << (k % 8)
        wr(u64(cib, e + 24), bitmap)
        p32(cib, e + 20, u32(cib, e + 20) - count)
        seal(cib)
        wr(addr, cib)
        p64(sm, 72, u64(sm, 72) - count)
    seal(sm)
    for i, p in enumerate(spots):
        wr(p, sm[i * B:(i + 1) * B])

    js = bytearray(B)
    p64(js, 8, header); p64(js, 16, xid); p32(js, 24, 0x40000014)
    js[32:36] = b"JSDR"
    p32(js, 36, 1); p32(js, 40, LEN); p32(js, 44, 1)
    p64(js, 176, payload); p64(js, 184, npay)
    seal(js)
    wr(header, js)
    os.pwrite(fd, fake_driver().ljust(npay * B, b"\0"), payload * B)
    for p, b in ((base + cp, nx), (0, sb)):
        p64(b, 1272, header)
        seal(b)
        wr(p, b)
    os.fsync(fd)
    print(f"injected header {header}, payload {payload}+{npay}, xid {xid}")


cmd, *a = sys.argv[1:]
if cmd == "inject":
    inject(a[0], int(a[1]), int(a[2]))
elif cmd == "extract":
    src, dst = regular(a[0], os.O_RDONLY), regular(a[1], os.O_RDWR | os.O_CREAT | os.O_EXCL)
    os.ftruncate(dst, int(a[3]))
    sparse_copy(src, dst, int(a[2]), 0, int(a[3]))
elif cmd == "insert":
    src, dst = regular(a[1], os.O_RDONLY), regular(a[0], os.O_RDWR)
    sparse_copy(src, dst, 0, int(a[2]), os.fstat(src).st_size)
else:
    raise SystemExit(__doc__)
