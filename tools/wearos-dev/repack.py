"""Rebuild R800-WearOS.tar.md5 with a replacement user.img, same member order.
Usage: py -I repack.py <orig.tar.md5> <new user.img> <out .tar.md5>
Every other member is copied byte-for-byte; a Samsung md5 trailer is appended."""
import sys, os, tarfile, hashlib, shutil

orig, new_user, out = sys.argv[1:4]
out_tar_name = os.path.basename(out)[:-4] if out.endswith(".md5") else os.path.basename(out)

with tarfile.open(orig, "r:") as src, open(out, "wb") as raw:
    with tarfile.open(fileobj=raw, mode="w", format=tarfile.USTAR_FORMAT) as dst:
        for m in src.getmembers():
            ti = tarfile.TarInfo(m.name)
            ti.mode, ti.uid, ti.gid, ti.uname, ti.gname, ti.mtime = m.mode, m.uid, m.gid, m.uname, m.gname, m.mtime
            if m.name == "user.img":
                ti.size = os.path.getsize(new_user)
                with open(new_user, "rb") as f:
                    dst.addfile(ti, f)
            else:
                ti.size = m.size
                dst.addfile(ti, src.extractfile(m))
            print(f"  + {m.name:24s} {ti.size:>14,}{'  (replaced)' if m.name == 'user.img' else ''}")

h = hashlib.md5()
with open(out, "rb") as f:
    for b in iter(lambda: f.read(8 << 20), b""):
        h.update(b)
with open(out, "ab") as f:
    f.write(f"{h.hexdigest()}  {out_tar_name}\n".encode())
print("md5", h.hexdigest(), "->", out)

# Verify: order, sizes, and that non-user.img members are identical to the original
with tarfile.open(orig, "r:") as a, tarfile.open(out, "r:") as b:
    ma, mb = a.getmembers(), b.getmembers()
    assert [x.name for x in ma] == [x.name for x in mb], "member order differs"
    for x, y in zip(ma, mb):
        if x.name == "user.img":
            continue
        ha, hb = hashlib.sha256(), hashlib.sha256()
        fa, fb = a.extractfile(x), b.extractfile(y)
        for blk in iter(lambda: fa.read(8 << 20), b""):
            ha.update(blk)
        for blk in iter(lambda: fb.read(8 << 20), b""):
            hb.update(blk)
        assert ha.digest() == hb.digest(), f"{x.name} differs"
print("verify: order identical, all 11 other partitions byte-identical, no cm.bin:",
      "cm.bin" not in [x.name for x in mb])
