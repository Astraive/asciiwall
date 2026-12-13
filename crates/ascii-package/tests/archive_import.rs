#[path = "common/zipbuild.rs"]
mod zipbuild;

use std::io::{Cursor, Read, Seek, SeekFrom};

use ascii_package::{
    ArchiveErrorCode as C, CompressionMethod, EntryKind, MAX_ARCHIVE_BYTES, MAX_ARCHIVE_ENTRIES,
    inspect_archive,
};
use zipbuild::{Rec, build, build_full, manifest};

fn code(recs: &[Rec]) -> C {
    code_bytes(build(recs))
}

fn code_bytes(bytes: Vec<u8>) -> C {
    inspect_archive(&mut Cursor::new(bytes))
        .expect_err("fixture must be rejected")
        .code
}

#[test]
fn preflight_accepts_a_conforming_archive() {
    let mut deflated = Rec::file("assets/clip.webm", b"\x00\x01\x02");
    deflated.method = 8;
    let plan = inspect_archive(&mut Cursor::new(build(&[
        manifest(),
        Rec::dir("assets"),
        Rec::file("assets/a.png", b"\x89PNG data"),
        deflated,
        Rec::file("licenses/art.txt", b"mit"),
    ])))
    .unwrap();
    assert_eq!(plan.entries.len(), 5);
    assert_eq!(plan.entries[1].kind, EntryKind::Directory);
    assert_eq!(plan.entries[1].path, "assets");
    assert_eq!(plan.entries[3].method, CompressionMethod::Deflate);
    assert_eq!(plan.declared_expanded_bytes, 2 + 9 + 3 + 3);
}

#[test]
fn preflight_rejects_hostile_paths() {
    let bad = [
        "../evil.txt",
        "assets/../../evil",
        "/abs.txt",
        "a//b",
        "a/./b",
        "c:/x.txt",
        "a:b.txt",
        "assets\\x.png",
        "\\\\server\\share\\f",
        "a/b:stream",
        "assets/con.png",
        "assets/lpt1.txt",
        "assets/NUL",
        "assets/aux",
        "trailing.",
        "dir/trailing ",
        "Assets/Upper.png",
        "assets/sp ace.png",
        "assets/caf\u{e9}.png",
        "a/b/c/d/e/f/g/h/i",
    ];
    for name in bad {
        let c = code(&[manifest(), Rec::file(name, b"x")]);
        assert!(
            matches!(c, C::InvalidPath | C::AmbiguousFilename),
            "{name:?} gave {c:?}"
        );
    }
}

#[test]
fn preflight_path_length_and_depth_boundaries() {
    let eight = "a/b/c/d/e/f/g/h.png";
    assert!(
        inspect_archive(&mut Cursor::new(build(&[
            manifest(),
            Rec::file(eight, b"x")
        ])))
        .is_ok()
    );
    assert_eq!(
        code(&[manifest(), Rec::file("a/b/c/d/e/f/g/h/i.png", b"x")]),
        C::InvalidPath
    );

    let ok240 = format!("{}.png", "a".repeat(236));
    assert_eq!(ok240.len(), 240);
    assert!(
        inspect_archive(&mut Cursor::new(build(&[
            manifest(),
            Rec::file(&ok240, b"x")
        ])))
        .is_ok()
    );
    let over = format!("{}.png", "a".repeat(237));
    assert_eq!(code(&[manifest(), Rec::file(&over, b"x")]), C::InvalidPath);
}

#[test]
fn preflight_rejects_collisions() {
    assert_eq!(
        code(&[
            manifest(),
            Rec::file("assets/a.png", b"x"),
            Rec::file("assets/a.png", b"y")
        ]),
        C::DuplicateEntry
    );
    assert_eq!(
        code(&[
            manifest(),
            Rec::file("assets/a.png", b"x"),
            Rec::file("assets/A.png", b"y")
        ]),
        C::CaseCollision
    );
    assert_eq!(
        code(&[
            manifest(),
            Rec::file("assets", b"x"),
            Rec::file("assets/a.png", b"y")
        ]),
        C::PrefixCollision
    );
    assert_eq!(
        code(&[manifest(), Rec::file("assets", b"x"), Rec::dir("assets")]),
        C::PrefixCollision
    );
}

#[test]
fn preflight_rejects_unsafe_record_kinds() {
    let mut symlink = Rec::file("assets/link", b"target");
    symlink.made_by = 3 << 8 | 20;
    symlink.external_attr = 0o120_777 << 16;
    assert_eq!(code(&[manifest(), symlink]), C::Link);

    let mut device = Rec::file("assets/dev", b"");
    device.made_by = 3 << 8 | 20;
    device.external_attr = 0o060_644 << 16;
    assert_eq!(code(&[manifest(), device]), C::SpecialFile);

    let mut fifo = Rec::file("assets/fifo", b"");
    fifo.made_by = 3 << 8 | 20;
    fifo.external_attr = 0o010_644 << 16;
    assert_eq!(code(&[manifest(), fifo]), C::SpecialFile);

    let mut reparse = Rec::file("assets/junction", b"");
    reparse.external_attr = 0x400;
    assert_eq!(code(&[manifest(), reparse]), C::Link);
}

#[test]
fn preflight_rejects_encryption_methods_flags_and_extras() {
    let mut enc = Rec::file("assets/a.png", b"x");
    enc.flags_local = 1;
    enc.flags_central = 1;
    assert_eq!(code(&[manifest(), enc]), C::Encrypted);

    let mut desc = Rec::file("assets/a.png", b"x");
    desc.flags_local = 8;
    desc.flags_central = 8;
    assert_eq!(code(&[manifest(), desc]), C::UnsupportedFlags);

    for method in [1u16, 6, 9, 12, 14, 93, 98, 99] {
        let mut r = Rec::file("assets/a.bin", b"x");
        r.method = method;
        assert_eq!(
            code(&[manifest(), r]),
            C::UnsupportedMethod,
            "method {method}"
        );
    }

    let mut aes = Rec::file("assets/a.png", b"x");
    aes.extra_central = vec![0x01, 0x99, 0, 0];
    assert_eq!(code(&[manifest(), aes]), C::Encrypted);

    let mut z64 = Rec::file("assets/a.png", b"x");
    z64.extra_central = vec![0x01, 0x00, 0, 0];
    assert_eq!(code(&[manifest(), z64]), C::Zip64Unsupported);

    let mut uni = Rec::file("assets/a.png", b"x");
    uni.extra_central = vec![0x75, 0x70, 0, 0];
    assert_eq!(code(&[manifest(), uni]), C::AmbiguousFilename);

    let mut broken = Rec::file("assets/a.png", b"x");
    broken.extra_central = vec![0xAA, 0xBB, 9, 0, 1];
    assert_eq!(code(&[manifest(), broken]), C::AmbiguousExtraField);

    let mut local_extra = Rec::file("assets/a.png", b"x");
    local_extra.extra_local = vec![0x75, 0x70, 0, 0];
    assert_eq!(code(&[manifest(), local_extra]), C::AmbiguousFilename);
}

#[test]
fn preflight_rejects_central_local_disagreement() {
    let mut name = Rec::file("assets/a.png", b"x");
    name.name_central = Some(b"assets/b.png".to_vec());
    assert_eq!(code(&[manifest(), name]), C::HeaderMismatch);

    let mut method = Rec::file("assets/a.png", b"x");
    method.method_central = Some(8);
    assert_eq!(code(&[manifest(), method]), C::HeaderMismatch);

    let mut flags = Rec::file("assets/a.png", b"x");
    flags.flags_central = 0x0800;
    assert_eq!(code(&[manifest(), flags]), C::HeaderMismatch);

    let mut size = Rec::file("assets/a.png", b"xyz");
    size.csize_central = Some(2);
    size.usize_central = Some(2);
    assert_eq!(code(&[manifest(), size]), C::HeaderMismatch);

    let mut lie = Rec::file("assets/a.png", b"xyz");
    lie.declared_csize = Some(2);
    assert_eq!(code(&[manifest(), lie]), C::HeaderMismatch);
}

#[test]
fn preflight_rejects_layout_anomalies() {
    // Pointing the central offset at another record overlaps it.
    let mut overlap = Rec::file("assets/b.png", b"yy");
    overlap.lho_override = Some(0);
    assert_eq!(code(&[manifest(), overlap]), C::HeaderMismatch);

    // Prepended and trailing bytes are not allowed.
    let good = build(&[manifest()]);
    let mut prepended = vec![0u8; 4];
    prepended.extend_from_slice(&good);
    assert!(inspect_archive(&mut Cursor::new(prepended)).is_err());
    let mut trailing = good.clone();
    trailing.extend_from_slice(b"tail");
    assert_eq!(code_bytes(trailing), C::NotZip);

    // Archive comment.
    let mut commented = good.clone();
    let n = commented.len();
    commented[n - 2] = 4;
    commented.extend_from_slice(b"note");
    assert_eq!(code_bytes(commented), C::NotZip);

    // Gap between records and central directory.
    let built = build_full(&[manifest()]);
    let mut gap = built.bytes.clone();
    gap.splice(built.cd_offset..built.cd_offset, [0u8; 3]);
    let n = gap.len();
    let new_cd = (built.cd_offset + 3) as u32;
    gap[n - 6..n - 2].copy_from_slice(&new_cd.to_le_bytes());
    assert_eq!(code_bytes(gap), C::MalformedStructure);

    // Multi-volume marker, bad disk numbers, truncation, junk.
    let mut spanned = b"PK\x07\x08".to_vec();
    spanned.extend_from_slice(&good);
    assert_eq!(code_bytes(spanned), C::Multipart);
    let mut disks = good.clone();
    let n = disks.len();
    disks[n - 18] = 1;
    assert_eq!(code_bytes(disks), C::Multipart);
    assert_eq!(code_bytes(vec![]), C::NotZip);
    assert_eq!(
        code_bytes(b"not a zip at all, definitely".to_vec()),
        C::NotZip
    );
    assert!(inspect_archive(&mut Cursor::new(good[..good.len() - 30].to_vec())).is_err());
}

#[test]
fn preflight_manifest_rules() {
    assert_eq!(code(&[Rec::file("assets/a.png", b"x")]), C::MissingManifest);
    assert_eq!(
        code(&[
            Rec::dir("pkg"),
            Rec::file("pkg/manifest.json", b"{}"),
            Rec::file("pkg/a.png", b"x")
        ]),
        C::EnclosingFolder
    );
    assert_eq!(code(&[manifest(), manifest()]), C::DuplicateEntry);
    let mut big = manifest();
    big.data = vec![b' '; 1_048_577];
    assert_eq!(code(&[big]), C::EntryTooLarge);
}

#[test]
fn preflight_rejects_nested_archives_and_executables() {
    assert_eq!(
        code(&[manifest(), Rec::file("assets/inner.zip", b"x")]),
        C::NestedArchive
    );
    assert_eq!(
        code(&[manifest(), Rec::file("assets/pkg.asciiwall", b"x")]),
        C::NestedArchive
    );
    assert_eq!(
        code(&[manifest(), Rec::file("assets/a.png", b"PK\x03\x04zzzz")]),
        C::NestedArchive
    );
    assert_eq!(
        code(&[manifest(), Rec::file("assets/a.png", b"\x1f\x8b\x08rest")]),
        C::NestedArchive
    );
    assert_eq!(
        code(&[manifest(), Rec::file("assets/a.png", b"MZ\x90\0")]),
        C::ExecutableEntry
    );
    assert_eq!(
        code(&[manifest(), Rec::file("assets/run.exe", b"x")]),
        C::ExecutableEntry
    );
    assert_eq!(
        code(&[manifest(), Rec::file("assets/s.wasm", b"x")]),
        C::ExecutableEntry
    );
    assert_eq!(
        code(&[manifest(), Rec::file("assets/s.wgsl", b"x")]),
        C::ExecutableEntry
    );
}

#[test]
fn preflight_entry_count_boundary() {
    let mut recs = vec![manifest()];
    for i in 0..(MAX_ARCHIVE_ENTRIES - 1) {
        recs.push(Rec::file(&format!("assets/f{i}.bin"), b"x"));
    }
    assert_eq!(recs.len(), MAX_ARCHIVE_ENTRIES);
    let plan = inspect_archive(&mut Cursor::new(build(&recs))).unwrap();
    assert_eq!(plan.entries.len(), 4096);

    recs.push(Rec::dir("assets"));
    let err = inspect_archive(&mut Cursor::new(build(&recs))).unwrap_err();
    assert_eq!(err.code, C::TooManyEntries);
}

#[test]
fn preflight_entry_size_and_expanded_budgets() {
    let mut font = Rec::file("fonts/f.ttf", b"x");
    font.declared_usize = Some(16_777_217);
    font.method = 8;
    assert_eq!(code(&[manifest(), font]), C::EntryTooLarge);
    let mut ok_font = Rec::file("fonts/f.ttf", b"x");
    ok_font.declared_usize = Some(16_777_216);
    ok_font.method = 8;
    assert!(inspect_archive(&mut Cursor::new(build(&[manifest(), ok_font]))).is_ok());
    let mut preview = Rec::file("previews/p.png", b"x");
    preview.declared_usize = Some(8_388_609);
    preview.method = 8;
    assert_eq!(code(&[manifest(), preview]), C::EntryTooLarge);

    // Declared output of exactly 2 GiB is admitted; one more byte is not.
    let claim = |name: &str, size: u32| {
        let mut r = Rec::file(name, b"x");
        r.method = 8;
        r.declared_usize = Some(size);
        r
    };
    let mut recs = vec![
        manifest(),
        claim("assets/b0.bin", 1_073_741_824),
        claim("assets/b1.bin", 1_073_741_822),
    ];
    let plan = inspect_archive(&mut Cursor::new(build(&recs))).unwrap();
    assert_eq!(plan.declared_expanded_bytes, 2_147_483_648);
    recs.push(claim("assets/b2.bin", 1));
    assert_eq!(code(&recs), C::ExpandedTooLarge);
}

/// Sparse reader: zero bytes everywhere except explicit segments.
struct Sparse {
    len: u64,
    pos: u64,
    segments: Vec<(u64, Vec<u8>)>,
}

impl Read for Sparse {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = buf.len().min(self.len.saturating_sub(self.pos) as usize);
        for (i, slot) in buf[..n].iter_mut().enumerate() {
            let at = self.pos + i as u64;
            *slot = self
                .segments
                .iter()
                .find(|(s, d)| at >= *s && at < *s + d.len() as u64)
                .map_or(0, |(s, d)| d[(at - s) as usize]);
        }
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Sparse {
    fn seek(&mut self, from: SeekFrom) -> std::io::Result<u64> {
        self.pos = match from {
            SeekFrom::Start(p) => p,
            SeekFrom::End(d) => (self.len as i64 + d) as u64,
            SeekFrom::Current(d) => (self.pos as i64 + d) as u64,
        };
        Ok(self.pos)
    }
}

/// A conforming archive whose single asset's data is `data_len` zero bytes.
fn sparse_archive(data_len: u64, extra_tail: u64) -> Sparse {
    let mut asset = Rec::file("assets/big.bin", b"");
    asset.declared_csize = Some(data_len as u32);
    asset.declared_usize = Some(data_len as u32);
    let built = build_full(&[manifest(), asset]);
    // Layout: [manifest rec][asset header][data_len zeros][CD][EOCD].
    let cd_offset = built.cd_offset as u64;
    let tail = &built.bytes[built.cd_offset..];
    let mut tail = tail.to_vec();
    let n = tail.len();
    let new_cd = cd_offset + data_len;
    tail[n - 6..n - 2].copy_from_slice(&(new_cd as u32).to_le_bytes());
    // The second record's local offset is unchanged; only the CD moved.
    let mut segments = vec![(0u64, built.bytes[..built.cd_offset].to_vec())];
    segments.push((new_cd, tail.clone()));
    Sparse {
        len: new_cd + tail.len() as u64 + extra_tail,
        pos: 0,
        segments,
    }
}

#[test]
fn preflight_one_gib_archive_boundary() {
    // Fixed overhead of the two-record archive (headers, CD, EOCD).
    let overhead = sparse_archive(0, 0).len;
    let data = MAX_ARCHIVE_BYTES - overhead;
    let mut at_limit = sparse_archive(data, 0);
    assert_eq!(at_limit.len, MAX_ARCHIVE_BYTES);
    let plan = inspect_archive(&mut at_limit).expect("exactly 1 GiB is admitted");
    assert_eq!(plan.archive_len, MAX_ARCHIVE_BYTES);

    // One byte over rejects with a budget error before any record is read.
    let mut over = sparse_archive(data, 1);
    let err = inspect_archive(&mut over).unwrap_err();
    assert_eq!(err.code, C::ArchiveTooLarge);
    assert_eq!(err.code.as_str(), "archive.too_large");
}

#[test]
fn preflight_hostile_offsets_never_overflow() {
    let built = build_full(&[manifest(), Rec::file("assets/a.bin", b"xy")]);
    let n = built.bytes.len();
    // Central-directory offset/size/count mutations.
    for (at, width) in [(n - 6, 4usize), (n - 10, 4), (n - 12, 2), (n - 14, 2)] {
        for value in [
            0u64,
            1,
            0x7FFF_FFFF,
            0xFFFF_FFFE,
            0xFFFF_FFFF,
            0xFFFF,
            0xFFFE,
        ] {
            let mut bytes = built.bytes.clone();
            bytes[at..at + width].copy_from_slice(&value.to_le_bytes()[..width]);
            assert!(inspect_archive(&mut Cursor::new(bytes)).is_err());
        }
    }
    // Per-record local offset and size mutations in the central directory.
    for (rel, width) in [(20usize, 4usize), (24, 4), (42, 4)] {
        for value in [0xFFFF_FFFEu64, 0xFFFF_FFFF, 0x8000_0000, 0xFFFF_0000] {
            let mut bytes = built.bytes.clone();
            let at = built.cd_offset + rel;
            bytes[at..at + width].copy_from_slice(&value.to_le_bytes()[..width]);
            assert!(inspect_archive(&mut Cursor::new(bytes)).is_err());
        }
    }
}

#[test]
fn preflight_errors_are_stable_and_bounded() {
    let long = format!(
        "assets/{}\u{e9}\n\u{1b}[31m{}",
        "x".repeat(300),
        "y".repeat(300)
    );
    let err = inspect_archive(&mut Cursor::new(build(&[
        manifest(),
        Rec::file(&long, b"x"),
    ])))
    .unwrap_err();
    assert!(err.location.len() <= 83, "{}", err.location.len());
    assert!(err.location.bytes().all(|b| b.is_ascii_graphic()));
    assert!(err.to_string().starts_with("archive."));
    assert_eq!(C::Link.as_str(), "archive.link");
    assert_eq!(C::HeaderMismatch.as_str(), "archive.header_mismatch");
}

#[test]
fn preflight_creates_no_filesystem_entries() {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("pkg005-no-writes");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let old = std::env::current_dir().unwrap();
    std::env::set_current_dir(&dir).unwrap();
    for name in ["../evil", "/abs", "c:/x", "a\\b", "con.png", "A.png"] {
        let _ = inspect_archive(&mut Cursor::new(build(&[
            manifest(),
            Rec::file(name, b"x"),
        ])));
    }
    let _ = inspect_archive(&mut Cursor::new(build(&[
        manifest(),
        Rec::file("assets/a.png", b"x"),
    ])));
    std::env::set_current_dir(old).unwrap();
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
}
