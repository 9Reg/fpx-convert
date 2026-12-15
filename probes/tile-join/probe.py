"""Tile-join probe: can an FPX's JPEG tiles become one JPEG without re-compressing?

Reads each .fpx in a folder and prints SHAPES ONLY (no file names, no pixels, no metadata text):
the best resolution's size, tile size and count, compression types and subtypes, and for each
tile's JPEG the frame type, components, sampling factors, restart interval and which tables it
carries. Files are numbered in sorted order; names never leave this script.

Usage: python3 -I probe.py <folder>          (stdlib only; every length checked, capped)
"""
import os
import struct
import sys
from collections import Counter

MAX_FILE = 512 * 1024 * 1024
FREESECT, ENDOFCHAIN = 0xFFFFFFFF, 0xFFFFFFFE


class Bad(Exception):
    pass


def u32(b, o):
    if o + 4 > len(b):
        raise Bad("short")
    return struct.unpack_from("<I", b, o)[0]


class Cfbf:
    def __init__(self, data):
        if data[:8] != bytes.fromhex("D0CF11E0A1B11AE1"):
            raise Bad("not CFBF")
        self.d = data
        self.ss = 1 << struct.unpack_from("<H", data, 30)[0]
        self.mss = 1 << struct.unpack_from("<H", data, 32)[0]
        if self.ss not in (512, 4096) or self.mss != 64:
            raise Bad("sector sizes")
        nfat, dir0 = u32(data, 44), u32(data, 48)
        self.cutoff, mfat0, nmfat = u32(data, 56), u32(data, 60), u32(data, 64)
        difat0, ndifat = u32(data, 68), u32(data, 72)
        difat = [u32(data, 76 + 4 * i) for i in range(109)]
        s, seen = difat0, 0
        while s not in (FREESECT, ENDOFCHAIN) and seen < ndifat:
            sec = self.sector(s)
            difat += [u32(sec, 4 * i) for i in range(self.ss // 4 - 1)]
            s, seen = u32(sec, self.ss - 4), seen + 1
        fat = b"".join(self.sector(x) for x in difat[:nfat] if x not in (FREESECT, ENDOFCHAIN))
        self.fat = [u32(fat, 4 * i) for i in range(len(fat) // 4)]
        self.dirs = self.parse_dirs(self.chain(dir0, None))
        root = self.dirs[0]
        self.ministream = self.chain(root["start"], root["size"])
        mf = self.chain(mfat0, nmfat * self.ss) if nmfat else b""
        self.minifat = [u32(mf, 4 * i) for i in range(len(mf) // 4)]

    def sector(self, n):
        o = (n + 1) * self.ss
        if o + self.ss > len(self.d):
            raise Bad("sector past end")
        return self.d[o:o + self.ss]

    def chain(self, s, size):
        out, n = [], 0
        while s not in (FREESECT, ENDOFCHAIN):
            if s >= len(self.fat) or n > len(self.fat):
                raise Bad("chain")
            out.append(self.sector(s))
            s, n = self.fat[s], n + 1
        b = b"".join(out)
        return b if size is None else b[:size]

    def minichain(self, s, size):
        out, n = [], 0
        while s not in (FREESECT, ENDOFCHAIN):
            if s >= len(self.minifat) or n > len(self.minifat):
                raise Bad("minichain")
            out.append(self.ministream[s * 64:(s + 1) * 64])
            s, n = self.minifat[s], n + 1
        return b"".join(out)[:size]

    def parse_dirs(self, b):
        dirs = []
        for i in range(len(b) // 128):
            e = b[i * 128:(i + 1) * 128]
            nl = struct.unpack_from("<H", e, 64)[0]
            name = e[:max(0, min(nl, 64) - 2)].decode("utf-16-le", "replace")
            dirs.append({"name": name, "type": e[66], "left": u32(e, 68), "right": u32(e, 72),
                         "child": u32(e, 76), "start": u32(e, 116), "size": u32(e, 120)})
        return dirs

    def walk(self):
        """(path, entry) for every stream, path as a tuple of names."""
        out, stack, seen = [], [(self.dirs[0]["child"], ())], set()
        while stack:
            i, parent = stack.pop()
            if i == FREESECT or i >= len(self.dirs) or i in seen:
                continue
            seen.add(i)
            e = self.dirs[i]
            stack += [(e["left"], parent), (e["right"], parent)]
            path = parent + (e["name"],)
            if e["type"] == 1:
                stack.append((e["child"], path))
            elif e["type"] == 2:
                out.append((path, e))
        return out

    def read(self, e):
        if e["size"] > MAX_FILE:
            raise Bad("stream size")
        if e["size"] < self.cutoff:
            return self.minichain(e["start"], e["size"])
        return self.chain(e["start"], e["size"])


def jpeg_markers(b):
    """Markers up to SOS: a summary of what this JPEG piece carries."""
    info = {"soi": b[:2] == b"\xff\xd8", "markers": [], "sof": None, "dri": None, "dqt": 0, "dht": 0}
    o = 2 if info["soi"] else 0
    while o + 4 <= len(b):
        if b[o] != 0xFF:
            info["markers"].append("junk")
            break
        m = b[o + 1]
        if m == 0xD8:
            o += 2
            continue
        ln = struct.unpack_from(">H", b, o + 2)[0]
        name = {0xC0: "SOF0", 0xC1: "SOF1", 0xC2: "SOF2", 0xC4: "DHT", 0xDB: "DQT", 0xDD: "DRI",
                0xDA: "SOS", 0xD9: "EOI", 0xEE: "APP14", 0xE0: "APP0"}.get(m, "%02X" % m)
        info["markers"].append(name)
        seg = b[o + 4:o + 2 + ln]
        if name in ("SOF0", "SOF1", "SOF2") and len(seg) >= 6:
            nc = seg[5]
            comps = [(seg[6 + 3 * k], seg[7 + 3 * k] >> 4, seg[7 + 3 * k] & 15, seg[8 + 3 * k])
                     for k in range(nc) if 8 + 3 * k < len(seg)]
            info["sof"] = (name, seg[0], struct.unpack_from(">H", seg, 1)[0],
                           struct.unpack_from(">H", seg, 3)[0], tuple(comps))
        elif name == "DRI" and len(seg) >= 2:
            info["dri"] = struct.unpack_from(">H", seg, 0)[0]
        elif name == "DQT":
            info["dqt"] += 1
        elif name == "DHT":
            info["dht"] += 1
        elif name == "APP14" and len(seg) >= 12:
            info["markers"][-1] = "APP14(transform=%d)" % seg[11]
        if name in ("SOS", "EOI"):
            break
        o += 2 + ln
    return info


def probe(path, n):
    size = os.path.getsize(path)
    if size > MAX_FILE:
        print(f"file {n}: over the cap")
        return
    with open(path, "rb") as f:
        cf = Cfbf(f.read())
    streams = cf.walk()
    res = {}
    for p, e in streams:
        if len(p) >= 2 and p[-1].endswith("Subimage 0000 Header"):
            res.setdefault(p[:-1], {})["hdr"] = e
        if len(p) >= 2 and p[-1].endswith("Subimage 0000 Data"):
            res.setdefault(p[:-1], {})["data"] = e
    contents = [e for p, e in streams if p[-1].endswith("Image Contents")]
    best = None
    for key, r in res.items():
        h = cf.read(r["hdr"])[28:]
        w, hh = u32(h, 4), u32(h, 8)
        if best is None or w * hh > best[1] * best[2]:
            best = (key, w, hh, h, r)
    key, w, hh, h, r = best
    ntiles, tw, th, ch, toff, tes = (u32(h, 12), u32(h, 16), u32(h, 20), u32(h, 24),
                                    u32(h, 28), u32(h, 32))
    data = cf.read(r["data"])[28:]
    types, subtypes, sofs, dris, carries = Counter(), Counter(), Counter(), Counter(), Counter()
    for t in range(min(ntiles, 100000)):
        o = toff + t * tes
        off, sz, ct, cs = u32(h, o), u32(h, o + 4), u32(h, o + 8), u32(h, o + 12)
        types[ct] += 1
        subtypes["%08x" % cs] += 1
        if ct == 2 and off + sz <= len(data):
            m = jpeg_markers(data[off:off + sz])
            sofs[str(m["sof"][0:1] + m["sof"][4:]) if m["sof"] else "no SOF"] += 1
            dris[m["dri"]] += 1
            carries[f"DQT{m['dqt']} DHT{m['dht']} " + ",".join(x for x in m["markers"]
                                                           if x not in ("DQT", "DHT"))] += 1
    tables = []
    for e in contents:
        b = cf.read(e)
        i = b.find(b"\xff\xd8\xff")
        while i != -1 and len(tables) < 16:
            m = jpeg_markers(b[i:])
            tables.append(f"DQT{m['dqt']} DHT{m['dht']} " + ",".join(x for x in m["markers"]
                                                                   if x not in ("DQT", "DHT")))
            i = b.find(b"\xff\xd8\xff", i + 3)
    print(f"file {n}: {size} bytes; resolutions {len(res)}; best {w}x{hh}; tiles {ntiles} of "
          f"{tw}x{th}, channels {ch}, grid {-(-w // tw)}x{-(-hh // th)}")
    print(f"  compress types {dict(types)}; subtypes {dict(subtypes)}")
    print(f"  tile frame (SOF, components id/h/v/q) {dict(sofs)}; restart interval {dict(dris)}")
    print(f"  tile carries {dict(carries)}")
    print(f"  shared tables blobs in Image Contents: {tables}")


def main():
    folder = sys.argv[1]
    files = sorted(os.path.join(folder, f) for f in os.listdir(folder) if f.lower().endswith(".fpx"))
    for n, p in enumerate(files, 1):
        try:
            probe(p, n)
        except (Bad, struct.error, ValueError, IndexError, KeyError, TypeError) as e:
            print(f"file {n}: unreadable ({type(e).__name__}: {e})")


main()
