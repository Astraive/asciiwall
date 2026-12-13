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

fn crc(data: &[u8]) -> u32 {
    let mut h = crc32fast::Hasher::new();
    h.update(data);
    h.finalize()
}

fn stored(name: &str, data: &[u8]) -> Rec {
    let mut r = Rec::file(name, data);
    r.crc = crc(data);
    r
}

fn deflated(name: &str, data: &[u8]) -> Rec {
    use flate2::{Compression, write::DeflateEncoder};
    use std::io::Write;
    let mut enc = DeflateEncoder::new(Vec::new(), Compression::best());
    enc.write_all(data).unwrap();
    let packed = enc.finish().unwrap();
    let mut r = Rec::file(name, &packed);
    r.method = 8;
    r.declared_usize = Some(data.len() as u32);
    r.crc = crc(data);
    r
}

fn library(tag: &str) -> std::path::PathBuf {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("pkg006-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // Stand-in for an installed package that must survive every failure.
    std::fs::create_dir_all(dir.join("installed")).unwrap();
    std::fs::write(dir.join("installed").join("pkg.bin"), b"installed-state").unwrap();
    dir
}

fn assert_installed_intact(lib: &std::path::Path) {
    assert_eq!(
        std::fs::read(lib.join("installed").join("pkg.bin")).unwrap(),
        b"installed-state"
    );
}

fn staging_children(lib: &std::path::Path) -> Vec<String> {
    match std::fs::read_dir(lib.join(".staging")) {
        Ok(rd) => rd
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect(),
        Err(_) => vec![],
    }
}

mod extraction_limits {
    use super::*;
    use ascii_package::{
        CancelToken, ExtractErrorCode as E, ExtractLimits, ExtractOptions, STREAM_BUFFER_BYTES,
        cleanup_abandoned_staging, extract_archive,
    };
    use sha2::{Digest, Sha256};
    use std::time::Duration;

    fn manifest_rec() -> Rec {
        stored("manifest.json", b"{}")
    }

    fn run(
        lib: &std::path::Path,
        recs: &[Rec],
        options: &ExtractOptions,
    ) -> Result<ascii_package::StagedPackage, ascii_package::ExtractError> {
        extract_archive(&mut Cursor::new(build(recs)), lib, options)
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn extracts_inventory_digest_and_streamed_hashes() {
        let lib = library("ok");
        let recs = [
            manifest_rec(),
            Rec::dir("assets"),
            stored("assets/a.png", b"\x89PNG data"),
            deflated("assets/deep/er/b.bin", &[7_u8; 5000]),
        ];
        let bytes = build(&recs);
        let staged = extract_archive(
            &mut Cursor::new(bytes.clone()),
            &lib,
            &ExtractOptions::default(),
        )
        .unwrap();
        assert_eq!(staged.archive_sha256(), hex(&Sha256::digest(&bytes)));
        assert_eq!(staged.archive_len(), bytes.len() as u64);
        assert_eq!(staged.files().len(), 3);
        assert_eq!(staged.total_bytes(), 2 + 9 + 5000);
        assert_eq!(
            staged.read("assets/deep/er/b.bin").unwrap(),
            vec![7_u8; 5000]
        );
        let b = &staged.files()[2];
        assert_eq!(b.sha256, hex(&Sha256::digest(vec![7_u8; 5000])));
        assert_eq!(b.crc32, crc(&[7_u8; 5000]));
        assert_eq!(staged.directories(), ["assets"]);
        assert!(staged.read("not-inventoried").is_none());
        staged.discard().unwrap();
        assert!(staging_children(&lib).is_empty());
        assert_installed_intact(&lib);
    }

    #[test]
    fn header_size_lie_stops_at_declared_bytes() {
        let lib = library("lie");
        // Declares 1000 bytes, actually inflates to 20 MiB.
        let mut bomb = deflated("assets/lie.bin", &vec![0_u8; 20 << 20]);
        bomb.declared_usize = Some(1000);
        let err = run(&lib, &[manifest_rec(), bomb], &ExtractOptions::default()).unwrap_err();
        assert_eq!(err.code, E::SizeMismatch);
        assert!(err.bytes_counted <= 1000, "counted {}", err.bytes_counted);
        assert!(staging_children(&lib).is_empty());
        assert_installed_intact(&lib);
    }

    #[test]
    fn zip_bomb_stops_at_role_cap() {
        let lib = library("bomb");
        let mut options = ExtractOptions::default();
        options.limits.asset_bytes = 1 << 20;
        // Declared equals cap + ... a bomb that claims exactly the cap but inflates beyond.
        let mut bomb = deflated("assets/bomb.bin", &vec![0_u8; 64 << 20]);
        bomb.declared_usize = Some(1 << 20);
        let err = run(&lib, &[manifest_rec(), bomb], &options).unwrap_err();
        assert_eq!(err.code, E::EntryTooLarge);
        assert!(err.bytes_counted <= (1 << 20) + 2);
        assert!(staging_children(&lib).is_empty());
    }

    #[test]
    fn role_caps_accept_equality_and_reject_one_over() {
        // (path, field setter)
        type Set = fn(&mut ExtractLimits, u64);
        let roles: [(&str, Set); 5] = [
            ("manifest.json", |l, v| l.manifest_bytes = v),
            ("scene.json", |l, v| l.scene_bytes = v),
            ("fonts/f.ttf", |l, v| l.font_bytes = v),
            ("previews/p.png", |l, v| l.preview_bytes = v),
            ("assets/x.bin", |l, v| l.asset_bytes = v),
        ];
        for (i, (path, set)) in roles.into_iter().enumerate() {
            let lib = library(&format!("role{i}"));
            let mut options = ExtractOptions::default();
            // Other roles stay generous; only this role is tightened to 64 bytes.
            set(&mut options.limits, 64);
            let mk = |n: usize| {
                let mut recs = vec![];
                if path != "manifest.json" {
                    recs.push(manifest_rec());
                }
                recs.push(stored(path, &vec![b'a'; n]));
                recs
            };
            run(&lib, &mk(64), &options)
                .unwrap_or_else(|e| panic!("{path} at cap: {e}"))
                .discard()
                .unwrap();
            let err = run(&lib, &mk(65), &options).unwrap_err();
            assert_eq!(err.code, E::EntryTooLarge, "{path}");
            assert!(staging_children(&lib).is_empty(), "{path}");
        }
    }

    #[test]
    fn total_and_entry_counters_accept_equality_and_reject_one_over() {
        let lib = library("totals");
        let recs = [
            manifest_rec(),
            stored("a.bin", &[1; 10]),
            stored("b.bin", &[2; 10]),
        ];
        let mut options = ExtractOptions::default();
        options.limits.total_expanded_bytes = 22;
        options.limits.entries = 3;
        run(&lib, &recs, &options).unwrap().discard().unwrap();
        options.limits.total_expanded_bytes = 21;
        assert_eq!(
            run(&lib, &recs, &options).unwrap_err().code,
            E::ExpandedTooLarge
        );
        options.limits.total_expanded_bytes = 22;
        options.limits.entries = 2;
        assert_eq!(
            run(&lib, &recs, &options).unwrap_err().code,
            E::TooManyEntries
        );
        assert!(staging_children(&lib).is_empty());
    }

    #[test]
    fn actual_total_counter_applies_even_when_each_entry_is_under_its_cap() {
        let lib = library("actual-total");
        // Declared sizes are honest (10 + 10 + 2) but the total cap is below them:
        // declared sum passes plan limits only if the caller lowers the cap after.
        let mut options = ExtractOptions::default();
        options.limits.total_expanded_bytes = 30;
        let recs = [
            manifest_rec(),
            deflated("a.bin", &[0; 16]),
            deflated("b.bin", &[0; 16]),
        ];
        let err = run(&lib, &recs, &options).unwrap_err();
        assert_eq!(err.code, E::ExpandedTooLarge);
        assert!(staging_children(&lib).is_empty());
    }

    #[test]
    fn corrupt_streams_and_metadata_mismatches_are_rejected_and_cleaned() {
        let lib = library("corrupt");
        let options = ExtractOptions::default();
        let mut bad_crc = stored("assets/a.bin", b"hello");
        bad_crc.crc ^= 1;
        let mut short = deflated("assets/b.bin", b"hello world");
        short.declared_usize = Some(20);
        let mut truncated = deflated("assets/c.bin", &[3_u8; 4000]);
        truncated.data.truncate(truncated.data.len() / 2);
        truncated.declared_csize = Some(truncated.data.len() as u32);
        let mut trailing = deflated("assets/d.bin", &[3_u8; 400]);
        trailing.data.extend_from_slice(b"junk");
        let forbidden = deflated("assets/e.bin", b"MZ\x90\x00 pretend executable body");
        let cases = [
            (bad_crc, E::CrcMismatch),
            (short, E::SizeMismatch),
            (truncated, E::InvalidDeflate),
            (trailing, E::SizeMismatch),
            (forbidden, E::ForbiddenContent),
        ];
        for (rec, expected) in cases {
            let name = String::from_utf8(rec.name.clone()).unwrap();
            let err = run(&lib, &[manifest_rec(), rec], &options).unwrap_err();
            assert_eq!(err.code, expected, "{name}: {err}");
            assert!(staging_children(&lib).is_empty(), "{name}");
        }
        assert_installed_intact(&lib);
    }

    #[test]
    fn preflight_failures_create_no_staging() {
        let lib = library("preflight");
        let err = run(
            &lib,
            &[manifest_rec(), stored("../evil", b"x")],
            &ExtractOptions::default(),
        )
        .unwrap_err();
        assert_eq!(err.code, E::Archive);
        assert_eq!(err.archive_code, Some(C::InvalidPath));
        assert!(!lib.join(".staging").exists());
    }

    struct CancelAfter<R> {
        inner: R,
        reads: usize,
        at: usize,
        token: CancelToken,
    }
    impl<R: Read> Read for CancelAfter<R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.reads += 1;
            if self.reads == self.at {
                self.token.cancel();
            }
            self.inner.read(buf)
        }
    }
    impl<R: Seek> Seek for CancelAfter<R> {
        fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
            self.inner.seek(pos)
        }
    }

    #[test]
    fn cancel_mid_stream_removes_only_owned_staging() {
        let lib = library("cancel");
        let token = CancelToken::new();
        let options = ExtractOptions {
            cancel: token.clone(),
            ..ExtractOptions::default()
        };
        let bytes = build(&[
            manifest_rec(),
            stored("assets/big.bin", &vec![9_u8; 1 << 20]),
        ]);
        // Reads during inspection are few; the digest and entry loops read in chunks.
        let mut reader = CancelAfter {
            inner: Cursor::new(bytes),
            reads: 0,
            at: 40,
            token,
        };
        let err = extract_archive(&mut reader, &lib, &options).unwrap_err();
        assert_eq!(err.code, E::Cancelled);
        assert!(staging_children(&lib).is_empty());
        assert_installed_intact(&lib);
    }

    #[test]
    fn pre_cancelled_and_timed_out_imports_do_nothing() {
        let lib = library("cancel-pre");
        let recs = [manifest_rec()];
        let options = ExtractOptions::default();
        options.cancel.cancel();
        assert_eq!(run(&lib, &recs, &options).unwrap_err().code, E::Cancelled);
        let mut options = ExtractOptions::default();
        options.limits.wall_time = Duration::ZERO;
        assert_eq!(run(&lib, &recs, &options).unwrap_err().code, E::Timeout);
        assert!(staging_children(&lib).is_empty());
        assert_installed_intact(&lib);
    }

    #[test]
    fn disk_full_removes_owned_staging_and_keeps_installed_state() {
        let lib = library("disk");
        let options = ExtractOptions {
            staging_quota_bytes: Some(100),
            ..ExtractOptions::default()
        };
        let recs = [
            manifest_rec(),
            stored("assets/a.bin", &[1; 90]),
            stored("assets/b.bin", &[2; 90]),
        ];
        let err = run(&lib, &recs, &options).unwrap_err();
        assert_eq!(err.code, E::DiskFull);
        assert!(staging_children(&lib).is_empty());
        assert_installed_intact(&lib);
    }

    #[test]
    fn stream_buffer_is_fixed_and_independent_of_claimed_size() {
        const { assert!(STREAM_BUFFER_BYTES <= 64 * 1024) };
        // A 16 MiB inflated file extracts through the same fixed buffers.
        let lib = library("buffer");
        let staged = run(
            &lib,
            &[
                manifest_rec(),
                deflated("assets/z.bin", &vec![0_u8; 16 << 20]),
            ],
            &ExtractOptions::default(),
        )
        .unwrap();
        assert_eq!(staged.total_bytes(), 2 + (16 << 20));
        staged.discard().unwrap();
    }

    #[test]
    fn abandoned_cleanup_requires_a_valid_ownership_marker() {
        let lib = library("cleanup");
        let area = lib.join(".staging");
        std::fs::create_dir_all(area.join("sabc")).unwrap();
        std::fs::write(area.join("sabc").join("f"), b"x").unwrap();
        std::fs::write(area.join("sabc.owner"), "asciiwall-staging-v1\nsabc\n").unwrap();
        // Forged marker (wrong content) and unmarked directory: both untouched.
        std::fs::create_dir_all(area.join("sforged")).unwrap();
        std::fs::write(area.join("sforged.owner"), "not ours\n").unwrap();
        std::fs::create_dir_all(area.join("sunmarked")).unwrap();
        assert_eq!(cleanup_abandoned_staging(&lib).unwrap(), 1);
        assert!(!area.join("sabc").exists() && !area.join("sabc.owner").exists());
        assert!(area.join("sforged").exists() && area.join("sunmarked").exists());
        assert_installed_intact(&lib);
        assert_eq!(cleanup_abandoned_staging(&lib).unwrap(), 0);
    }

    #[test]
    fn confinement_level_is_reported_honestly() {
        let level = ascii_package::platform_confinement();
        assert!(!level.primitive().is_empty());
        if cfg!(windows) {
            assert_eq!(level, ascii_package::Confinement::PinnedHandles);
        } else {
            assert_eq!(level, ascii_package::Confinement::TrustedInputOnly);
            assert!(level.primitive().contains("trusted-input-only"));
        }
    }

    #[test]
    fn untrusted_library_roots_are_refused() {
        let lib = library("badroot");
        let file = lib.join("plain-file");
        std::fs::write(&file, b"x").unwrap();
        let err = run(&file, &[manifest_rec()], &ExtractOptions::default()).unwrap_err();
        assert_eq!(err.code, E::Confinement);
        let err = run(
            &lib.join("missing"),
            &[manifest_rec()],
            &ExtractOptions::default(),
        )
        .unwrap_err();
        assert_eq!(err.code, E::Confinement);
    }
}

#[cfg(windows)]
mod staging_races {
    use super::*;
    use ascii_package::{
        ExtractErrorCode as E, ExtractOptions, cleanup_abandoned_staging, extract_archive,
    };
    use std::{cell::RefCell, path::PathBuf, process::Command, rc::Rc};

    fn junction(link: &std::path::Path, target: &std::path::Path) -> bool {
        let fix = |p: &std::path::Path| p.to_string_lossy().replace('/', "\\");
        Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(fix(link))
            .arg(fix(target))
            .output()
            .is_ok_and(|o| o.status.success())
    }

    fn outside(lib: &std::path::Path) -> PathBuf {
        let dir = lib.join("outside-sentinel");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("sentinel.txt"), b"external-bytes").unwrap();
        dir
    }

    fn assert_outside_unchanged(dir: &std::path::Path) {
        let names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            ["sentinel.txt"],
            "extra entries written outside staging"
        );
        assert_eq!(
            std::fs::read(dir.join("sentinel.txt")).unwrap(),
            b"external-bytes"
        );
    }

    /// Reader that runs a hostile callback on every seek (i.e. between entries).
    struct Hook<R, F> {
        inner: R,
        on_seek: F,
    }
    impl<R: Read, F> Read for Hook<R, F> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.inner.read(buf)
        }
    }
    impl<R: Seek, F: FnMut()> Seek for Hook<R, F> {
        fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
            (self.on_seek)();
            self.inner.seek(pos)
        }
    }

    fn archive() -> Vec<u8> {
        build(&[
            stored("manifest.json", b"{}"),
            Rec::dir("assets"),
            stored("assets/a.bin", &[1; 4096]),
            stored("assets/sub/b.bin", &[2; 4096]),
            stored("assets/sub/c.bin", &[3; 4096]),
        ])
    }

    #[test]
    fn pinned_components_cannot_be_renamed_removed_or_swapped_mid_import() {
        let lib = library("race-pinned");
        let out = outside(&lib);
        let attempts = Rc::new(RefCell::new((0_u32, 0_u32)));
        let seen = attempts.clone();
        let lib2 = lib.clone();
        let out2 = out.clone();
        let hook = move || {
            let area = lib2.join(".staging");
            let Ok(rd) = std::fs::read_dir(&area) else {
                return;
            };
            for e in rd.flatten() {
                let root = e.path();
                if !root.is_dir() {
                    continue;
                }
                for comp in ["assets/sub", "assets"] {
                    let victim = root.join(comp);
                    if !victim.is_dir() {
                        continue;
                    }
                    let mut s = seen.borrow_mut();
                    s.0 += 1;
                    let moved = root.join("moved-away");
                    let renamed = std::fs::rename(&victim, &moved).is_ok();
                    let removed = std::fs::remove_dir(&victim).is_ok();
                    let swapped = !victim.exists() && junction(&victim, &out2);
                    if renamed || removed || swapped {
                        s.1 += 1;
                    }
                }
            }
        };
        let mut reader = Hook {
            inner: Cursor::new(archive()),
            on_seek: hook,
        };
        let result = extract_archive(&mut reader, &lib, &ExtractOptions::default());
        let (tried, succeeded) = *attempts.borrow();
        assert!(tried > 0, "the hostile hook never saw a live component");
        assert_eq!(succeeded, 0, "a pinned component was replaced");
        result.unwrap().discard().unwrap();
        assert_outside_unchanged(&out);
        assert_installed_intact(&lib);
    }

    #[test]
    fn concurrent_junction_substitution_never_writes_outside() {
        let lib = library("race-concurrent");
        let out = outside(&lib);
        let area = lib.join(".staging");
        for round in 0..12 {
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let flag = stop.clone();
            let area2 = area.clone();
            let out2 = out.clone();
            let attacker = std::thread::spawn(move || {
                while !flag.load(std::sync::atomic::Ordering::Relaxed) {
                    if let Ok(rd) = std::fs::read_dir(&area2) {
                        for e in rd.flatten() {
                            let root = e.path();
                            if !root.is_dir() {
                                continue;
                            }
                            for name in ["assets", "assets/sub"] {
                                let link = root.join(name);
                                if !link.exists() {
                                    let _ = junction(&link, &out2);
                                } else {
                                    let _ = std::fs::remove_dir(&link);
                                    let _ = std::fs::rename(&link, root.join("x"));
                                }
                            }
                        }
                    }
                }
            });
            let result = extract_archive(
                &mut Cursor::new(archive()),
                &lib,
                &ExtractOptions::default(),
            );
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            attacker.join().unwrap();
            match result {
                Ok(staged) => staged.discard().unwrap(),
                Err(e) => assert!(
                    matches!(e.code, E::Confinement | E::Io),
                    "round {round}: {e}"
                ),
            }
            assert_outside_unchanged(&out);
            cleanup_abandoned_staging(&lib).unwrap();
        }
        assert_installed_intact(&lib);
    }

    #[test]
    fn preplanted_junction_at_a_component_is_refused() {
        let lib = library("race-planted");
        let out = outside(&lib);
        let area = lib.join(".staging");
        let out2 = out.clone();
        let area2 = area.clone();
        // Plant a junction at `assets` as soon as the staging root exists: the
        // hook runs on the first seek after the staging root is created.
        let hook = move || {
            if let Ok(rd) = std::fs::read_dir(&area2) {
                for e in rd.flatten() {
                    let root = e.path();
                    if root.is_dir() && !root.join("assets").exists() {
                        let _ = junction(&root.join("assets"), &out2);
                    }
                }
            }
        };
        let mut reader = Hook {
            inner: Cursor::new(archive()),
            on_seek: hook,
        };
        let err = extract_archive(&mut reader, &lib, &ExtractOptions::default()).unwrap_err();
        assert_eq!(err.code, E::Confinement);
        assert_outside_unchanged(&out);
        assert!(staging_children(&lib).is_empty());
    }

    #[test]
    fn cleanup_removes_a_junction_without_touching_its_target() {
        let lib = library("race-cleanup");
        let out = outside(&lib);
        let area = lib.join(".staging");
        std::fs::create_dir_all(area.join("sx")).unwrap();
        assert!(junction(&area.join("sx").join("link"), &out));
        std::fs::write(area.join("sx.owner"), "asciiwall-staging-v1\nsx\n").unwrap();
        assert_eq!(cleanup_abandoned_staging(&lib).unwrap(), 1);
        assert!(!area.join("sx").exists());
        assert_outside_unchanged(&out);
    }
}
