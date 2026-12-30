"""Interrupt removal after every write, then finish it with resume.

usage: interrupt.py STORE FAILPOINT_BINARY RELEASE_BINARY WORKDIR
STORE is an injected store from fixture.py. It is cloned, never modified.
"""
import hashlib, itertools, os, subprocess, sys
from concurrent.futures import ThreadPoolExecutor

store, failbin, release, work = map(os.path.abspath, sys.argv[1:])
B = 4096
results = []


def run(*a, fail=None):
    env = dict(os.environ, **({"JUMPSTART_FAIL": fail} if fail else {}))
    r = subprocess.run(a, capture_output=True, text=True, env=env)
    return r.returncode, r.stdout + r.stderr


def extents(path):
    fd = os.open(path, os.O_RDONLY)
    pos, end = 0, os.fstat(fd).st_size
    try:
        while pos < end:
            try:
                pos = os.lseek(fd, pos, os.SEEK_DATA)
            except OSError:
                return
            hole = os.lseek(fd, pos, os.SEEK_HOLE)
            while pos < hole:
                d = os.pread(fd, B, pos)
                if any(d):
                    yield pos // B, d
                pos += B
    finally:
        os.close(fd)


def digest(path):
    h = hashlib.sha256()
    for p, d in extents(path):
        h.update(p.to_bytes(8, "little") + d)
    return h.hexdigest()


def clone(name, src=store):
    p = f"{work}/{name}.apfs"
    for f in (p, p + ".bak"):
        if os.path.exists(f):
            os.remove(f)
    subprocess.run(["/bin/cp", "-c", src, p], check=True)
    return p


def write(path, p, data):
    fd = os.open(path, os.O_RDWR)
    os.pwrite(fd, data, p * B)
    os.close(fd)


def check(name, ok, detail=""):
    results.append(ok)
    print(("ok    " if ok else "FAIL  ") + name + ("" if ok else "\n" + detail))


code, out = run(release, "inspect", "--image", store)
uuid = out.split("Container ")[1].split()[0]
sha = out.split("SHA-256 ")[1].split()[0]
original = digest(store)


def remove(binary, p, fail=None):
    return run(binary, "remove", "--image", p, "--apply", uuid, "--sha256", sha,
               "--backup", p + ".bak", fail=fail)


def resume(p, *extra, backup=None):
    return run(release, "resume", "--image", p, "--backup", backup or p + ".bak", *extra)


ref = clone("reference")
code, out = remove(release, ref)
check("uninterrupted remove", code == 0 and "Reclaimed exactly 183" in out, out)
want = digest(ref)

for point, text in (("checkpoint-cleared", "clear block zero"),
                    ("both-cleared", "Both pointers cleared"),
                    ("repaired", "already freed")):
    p = clone(point)
    code, out = remove(failbin, p, fail=point)
    check(f"{point}: stopped there", code == 99, out)
    before = digest(p)
    code, out = resume(p)
    check(f"{point}: report recognises it", code == 0 and text in out, out)
    code, out = resume(p, "--apply", "00000000-0000-0000-0000-000000000000")
    check(f"{point}: wrong UUID refused", code == 1, out)
    code, out = resume(p, backup=store)
    check(f"{point}: wrong backup file refused", code == 1, out)
    check(f"{point}: nothing written so far", digest(p) == before)
    code, out = resume(p, "--apply", uuid)
    check(f"{point}: resume finishes", code == 0 and "Reclaimed exactly 183" in out, out)
    check(f"{point}: identical to uninterrupted", digest(p) == want)
    code, out = resume(p, "--apply", uuid)
    check(f"{point}: second resume harmless", code == 0 and digest(p) == want, out)

p = clone("untouched")
code, out = resume(p, backup=ref + ".bak")
check("untouched disk: reported", code == 0 and "Nothing was cleared" in out, out)
code, out = resume(p, "--apply", uuid, backup=ref + ".bak")
check("untouched disk: not a success, no write", code == 1 and "Nothing was cleared" in out and digest(p) == original, out)

# What if Apple's repair itself is cut short? Try every subset of its writes.
mid = clone("mid")
remove(failbin, mid, fail="both-cleared")
a, b = dict(extents(mid)), dict(extents(ref))
diff = sorted(p for p in a.keys() | b.keys() if a.get(p) != b.get(p))
print(f"repair changed blocks {diff}")
subsets = [c for n in range(1, len(diff)) for c in itertools.combinations(diff, n)]


def partial(item):
    i, subset = item
    p = clone(f"partial{i}", mid)
    for q in subset:
        write(p, q, b.get(q, bytes(B)))
    before = digest(p)
    code, _ = resume(p, "--apply", uuid, backup=mid + ".bak")
    refused = code != 0 and digest(p) == before
    completed = code == 0 and digest(p) == want
    run("/sbin/fsck_apfs", "-y", p)
    fixed = digest(p) == want
    os.remove(p)
    return refused, completed, fixed


if len(diff) <= 8:
    with ThreadPoolExecutor(6) as ex:
        r = list(ex.map(partial, enumerate(subsets)))
    print(f"partial repairs: {len(r)}, resume refused {sum(x[0] for x in r)}, "
          f"resume completed {sum(x[1] for x in r)}, fsck -y alone then matches {sum(x[2] for x in r)}")
    check("partial repairs: always completed exactly",
          all(x[1] for x in r))
print(f"{sum(results)}/{len(results)} passed")
sys.exit(not all(results))
