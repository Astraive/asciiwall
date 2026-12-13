"""Regenerates the QA-002 regression corpus (45 synthetic samples + corpus.json).

Run from anywhere: python tests/fixtures/ascii-package/regression/generate.py
The output is deterministic; `cargo test -p ascii-package --test regression_corpus` verifies hashes.
"""
import hashlib, json, os, struct, io, zipfile, sys
ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", ".."))
OUT = os.path.join(ROOT, "tests/fixtures/ascii-package/regression")
os.makedirs(OUT, exist_ok=True)
fx = []  # (id, kind, bytes, category, reproducer)

def add(id, kind, data, category, repro):
    fx.append((id, kind, data, category, repro))

def zip_of(entries):
    b = io.BytesIO()
    with zipfile.ZipFile(b, "w", zipfile.ZIP_STORED) as z:
        for name, data in entries:
            z.writestr(zipfile.ZipInfo(name, (2020, 1, 1, 0, 0, 0)), data)
    return b.getvalue()

# archive headers
add("archive-empty-input", "archive-header", b"", "truncated-archive", "inspect_archive on zero bytes")
add("archive-eocd-truncated", "archive-header", b"PK\x05\x06\x00\x00\x00\x00\x01\x00", "truncated-archive", "end-of-central-directory record cut at 10 bytes")
eocd = b"PK\x05\x06" + struct.pack("<HHHHIIH", 0, 0, 0xFFFF, 0xFFFF, 0xFFFFFFFF, 0xFFFFFFFF, 0)
add("archive-eocd-oversized-directory", "archive-header", eocd, "bounds", "EOCD declaring 65535 entries with a directory offset/size beyond the file")
add("archive-entry-parent-traversal", "archive-header", zip_of([("../evil.txt", b"x")]), "path-traversal", "stored entry named ../evil.txt")
add("archive-entry-absolute-path", "archive-header", zip_of([("/evil.txt", b"x")]), "path-traversal", "stored entry named /evil.txt")
add("archive-entry-drive-letter", "archive-header", zip_of([("c:/evil.txt", b"x")]), "path-traversal", "stored entry named c:/evil.txt")
add("archive-duplicate-entry", "archive-header", zip_of([("manifest.json", b"{}"), ("manifest.json", b"{}")]), "duplicate-entry", "two central-directory records with one name")
add("archive-case-collision", "archive-header", zip_of([("assets/a.png", b"x"), ("assets/A.png", b"x")]), "path-policy", "entries differing only by case")
# paths
for id, p, cat, r in [
    ("path-parent-dir", b"../x", "path-traversal", "leading .. component"),
    ("path-embedded-parent", b"a/../b", "path-traversal", "embedded .. component"),
    ("path-reserved-device", b"con.txt", "reserved-name", "Windows device name CON"),
    ("path-trailing-dot", b"a/b.", "path-policy", "component ending in a dot"),
    ("path-uppercase", b"Assets/A.png", "path-policy", "non-canonical uppercase"),
    ("path-empty-component", b"a//b", "path-policy", "empty path component"),
    ("path-backslash", b"a\\b", "path-policy", "backslash separator"),
    ("path-nul-byte", b"a\x00b", "path-policy", "embedded NUL"),
    ("path-too-long", b"a" * 300, "bounds", "300-byte path over the 240 limit"),
    ("path-non-ascii", "caf\u00e9.png".encode(), "path-policy", "non-ASCII byte sequence"),
]:
    add(id, "archive-path", p, cat, r)
# manifests with duplicate keys
base = '{"format":"asciiwall","format_version":"1.0","id":"example.package","version":"1.2.3","name":"Example","summary":"s","authors":[{"name":"A"}],"license":"CC0-1.0","license_files":[],"engine":{"min_version":"1.0.0","features_required":[]},"source":{"kind":"image","path":"assets/source.png"},"settings":{},"capabilities":{"required":[],"optional":[]},"tags":[],"assets":[]}'
add("manifest-duplicate-top-level-key", "manifest-duplicate-key", base.replace('"id":"example.package",', '"id":"example.package","id":"other.package",').encode(), "duplicate-key", "two id members at the top level")
add("manifest-duplicate-nested-key", "manifest-duplicate-key", base.replace('"path":"assets/source.png"', '"path":"assets/source.png","path":"../evil"').encode(), "duplicate-key", "two path members inside source")
add("manifest-duplicate-escaped-key", "manifest-duplicate-key", base.replace('"id":"example.package",', '"id":"example.package","i\\u0064":"other.package",').encode(), "duplicate-key", "second id spelled with a unicode escape")
add("manifest-duplicate-array-object-key", "manifest-duplicate-key", base.replace('"authors":[{"name":"A"}]', '"authors":[{"name":"A","name":"B"}]').encode(), "duplicate-key", "two name members inside an authors object")
# scenes
def scene(nodes, edges, output):
    return json.dumps({"scene_version": "1.0", "seed": 1, "nodes": nodes, "edges": edges, "output": output, "controls": []}, separators=(",", ":")).encode()
rain = {"id": "rain", "kind": "matrix-rain", "params": {"density": 0.5, "speed": 1.2, "trail_cells": 18, "color": "#62dd88ff"}}
rip = {"id": "ripple", "kind": "click-ripple", "params": {"radius_cells": 15, "duration_ms": 700, "strength": 0.6}}
add("scene-dangling-edge", "scene-graph", scene([rain], [{"from": "rain", "to": "ghost", "slot": 0}], "rain"), "graph", "edge to a node that does not exist")
add("scene-self-edge", "scene-graph", scene([rain], [{"from": "rain", "to": "rain", "slot": 0}], "rain"), "graph", "node wired to itself")
ta = {"id": "a", "kind": "trails", "params": {"decay": 0.5}}
tb = {"id": "b", "kind": "trails", "params": {"decay": 0.5}}
add("scene-cycle", "scene-graph", scene([ta, tb], [{"from": "a", "to": "b", "slot": 0}, {"from": "b", "to": "a", "slot": 0}], "b"), "graph", "two unary nodes feeding each other")
add("scene-duplicate-node-id", "scene-graph", scene([rain, rain], [], "rain"), "graph", "two nodes sharing an id")
add("scene-missing-output", "scene-graph", scene([rain], [], "nowhere"), "graph", "output names no node")
add("scene-duplicate-key", "scene-graph", json.dumps({"scene_version": "1.0", "seed": 1}).encode()[:-1] + b',"seed":2,"nodes":[],"edges":[],"output":"x","controls":[]}', "duplicate-key", "duplicate seed member")
# clips
seed = open(os.path.join(ROOT, "fuzz/corpus/clip_reader/raw-2x2-two-frames"), "rb").read()
def patch(off, val, n):
    b = bytearray(seed); b[off:off+n] = val.to_bytes(n, "little"); return bytes(b)
add("clip-frame-count-u64-max", "clip-arithmetic", patch(36, 2**64-1, 8), "arithmetic", "frame count 2^64-1")
add("clip-glyph-offset-u64-max", "clip-arithmetic", patch(44, 2**64-1, 8), "arithmetic", "glyph-table offset 2^64-1")
add("clip-index-offset-overflow", "clip-arithmetic", patch(52, 2**64-8, 8), "arithmetic", "frame-index offset plus 80 bytes wraps u64")
add("clip-grid-product-overflow", "clip-arithmetic", patch(16, 0xFFFFFFFF, 4)[:20] + (0xFFFFFFFF).to_bytes(4, "little") + patch(16, 0xFFFFFFFF, 4)[24:], "arithmetic", "columns and rows both 2^32-1")
add("clip-zero-columns", "clip-arithmetic", patch(16, 0, 4), "structural", "zero columns")
add("clip-timebase-zero-denominator", "clip-arithmetic", patch(32, 0, 4), "structural", "time-base denominator zero")
add("clip-header-length-wrong", "clip-arithmetic", patch(12, 65, 4), "structural", "header length 65")
add("clip-truncated-header", "clip-arithmetic", seed[:48], "truncated", "header cut at 48 bytes")
add("clip-index-overlaps-header", "clip-arithmetic", patch(52, 8, 8), "bounds", "frame index inside the header")
# ipc
def frame(body): return struct.pack("<I", len(body)) + body
env = b'{"protocol_version":1,"session_id":"s","request_id":"r","generation":1,"operation":"x","payload":{}}'
add("ipc-zero-length-prefix", "ipc-envelope", struct.pack("<I", 0), "framing", "length prefix 0")
add("ipc-oversized-length-prefix", "ipc-envelope", struct.pack("<I", 0xFFFFFFFF) + b"{}", "framing", "length prefix 4 GiB")
add("ipc-deep-nesting", "ipc-envelope", frame(b'{"protocol_version":1,"session_id":"s","request_id":"r","generation":1,"operation":"x","payload":' + b"[" * 100 + b"]" * 100 + b"}"), "nesting", "payload nested 100 deep")
add("ipc-unknown-field", "ipc-envelope", frame(env[:-1] + b',"admin":true}'), "schema", "extra member on a deny_unknown_fields envelope")
add("ipc-truncated-json", "ipc-envelope", frame(env[:40]), "schema", "JSON body cut mid-member")
add("ipc-negative-generation", "ipc-envelope", frame(env.replace(b'"generation":1', b'"generation":-1')), "schema", "negative u64 generation")
add("ipc-wrong-version-type", "ipc-envelope", frame(env.replace(b'"protocol_version":1', b'"protocol_version":"1"')), "schema", "string where u16 expected")
add("ipc-short-prefix", "ipc-envelope", b"\x05\x00", "framing", "prefix shorter than four bytes")

entries = []
for id, kind, data, cat, repro in fx:
    name = id + ".bin"
    open(os.path.join(OUT, name), "wb").write(data)
    entries.append({
        "id": id, "kind": kind, "file": name, "bytes": len(data),
        "sha256": hashlib.sha256(data).hexdigest(),
        "expected": "rejected", "failure_category": cat, "reproducer": repro,
        "affected_version": "0.1.0", "owner": "quality",
        "license": "CC0-1.0", "origin": "generated",
        "minimized": True,
    })
json.dump({"schema_version": 1, "license_note": "Every fixture is synthetic bytes generated by this repository's own fixture script from source constants and is dedicated CC0-1.0. No personal media, proprietary fonts or third-party content.", "fixtures": entries}, open(os.path.join(OUT, "corpus.json"), "w", newline="\n"), indent=2, sort_keys=True)
open(os.path.join(OUT, "corpus.json"), "a").write("\n")
print(len(entries))
