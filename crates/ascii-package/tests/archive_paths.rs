use ascii_package::{MAX_PATH_CHARS, MAX_PATH_COMPONENTS, PathError, validate_portable_path};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn is_canonical(path: &[u8]) -> bool {
    // Independent oracle for the documented policy.
    if path.is_empty() || path.len() > MAX_PATH_CHARS {
        return false;
    }
    let comps: Vec<&[u8]> = path.split(|b| *b == b'/').collect();
    if comps.len() > MAX_PATH_COMPONENTS {
        return false;
    }
    comps.iter().all(|c| {
        !c.is_empty()
            && !matches!(c.last(), Some(b'.' | b' '))
            && *c != b"."
            && *c != b".."
            && c.iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'.')
            && {
                let base = std::str::from_utf8(c)
                    .unwrap()
                    .split('.')
                    .next()
                    .unwrap()
                    .to_owned();
                let reserved = matches!(
                    base.as_str(),
                    "con" | "prn" | "aux" | "nul" | "conin$" | "conout$"
                ) || (base.len() == 4
                    && (base.starts_with("com") || base.starts_with("lpt"))
                    && matches!(base.as_bytes()[3], b'1'..=b'9'));
                !reserved
            }
    })
}

#[test]
fn generated_paths_match_the_policy_oracle() {
    let alphabet = b"abcxyz019-. /\\:ABZ_~\x7f\xc3\xa9\x00";
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut accepted = 0;
    for _ in 0..200_000 {
        let len = rng.below(24);
        let path: Vec<u8> = (0..len)
            .map(|_| alphabet[rng.below(alphabet.len())])
            .collect();
        let got = validate_portable_path(&path).is_ok();
        let want = is_canonical(&path) && path.is_ascii() && !path.contains(&b':');
        assert_eq!(got, want, "{:?}", String::from_utf8_lossy(&path));
        accepted += usize::from(got);
    }
    assert!(
        accepted > 100,
        "generator should reach accepted names: {accepted}"
    );
}

#[test]
fn generated_valid_components_are_accepted() {
    let mut rng = Rng(42);
    let chars = b"abcdefghijklmnopqrstuvwxyz0123456789-.";
    for _ in 0..20_000 {
        let depth = 1 + rng.below(MAX_PATH_COMPONENTS);
        let mut parts = Vec::new();
        for _ in 0..depth {
            let len = 1 + rng.below(10);
            let mut c: String = (0..len)
                .map(|_| chars[rng.below(chars.len())] as char)
                .collect();
            c.push('z'); // never ends with a dot
            if matches!(c.as_str(), "con" | "nul" | "aux" | "prn")
                || c.starts_with("com1")
                || c.starts_with("lpt1")
            {
                c = format!("x{c}");
            }
            parts.push(c);
        }
        let path = parts.join("/");
        let first = parts.iter().any(|p| !is_canonical(p.as_bytes()));
        let res = validate_portable_path(path.as_bytes());
        assert_eq!(
            res.is_ok(),
            !first && path.len() <= MAX_PATH_CHARS,
            "{path}"
        );
    }
}

#[test]
fn named_negative_cases() {
    let e = |p: &str| validate_portable_path(p.as_bytes()).unwrap_err();
    assert_eq!(e(""), PathError::Empty);
    assert_eq!(e("assets/con.png"), PathError::ReservedName);
    assert_eq!(e("assets/lpt1.txt"), PathError::ReservedName);
    assert_eq!(e("assets/COM9"), PathError::InvalidCharacter);
    assert_eq!(e("assets/com9.tar.gz"), PathError::ReservedName);
    assert_eq!(e("a//b"), PathError::EmptyComponent);
    assert_eq!(e("a/./b"), PathError::DotComponent);
    assert_eq!(e("a/../b"), PathError::DotComponent);
    assert_eq!(e("/a"), PathError::Absolute);
    assert_eq!(e("a\\b"), PathError::Backslash);
    assert_eq!(e("c:x"), PathError::Colon);
    assert_eq!(e("a/b:ads"), PathError::Colon);
    assert_eq!(e("a./b"), PathError::TrailingDotOrSpace);
    assert_eq!(e("a/b "), PathError::TrailingDotOrSpace);
    assert_eq!(e("caf\u{e9}"), PathError::NonAscii);
    assert_eq!(e(&"a/".repeat(8)), PathError::TooManyComponents);
    assert_eq!(
        e(&format!("{}x", "a/".repeat(8))),
        PathError::TooManyComponents
    );
    assert!(validate_portable_path(b"com10.txt").is_ok());
    assert!(validate_portable_path(b"con-x.png").is_ok());
    assert!(validate_portable_path("a".repeat(240).as_bytes()).is_ok());
    assert_eq!(e(&"a".repeat(241)), PathError::TooLong);
}

#[test]
fn hostile_integer_offsets_are_rejected_by_inspection() {
    // Complements archive_import: raw hostile EOCD fields never panic.
    use ascii_package::inspect_archive;
    use std::io::Cursor;
    let mut rng = Rng(7);
    for _ in 0..5_000 {
        let mut bytes = vec![0u8; 22 + rng.below(40)];
        let n = bytes.len();
        bytes[n - 22..n - 18].copy_from_slice(b"PK\x05\x06");
        for b in &mut bytes[n - 18..n - 2] {
            *b = rng.next() as u8;
        }
        let _ = inspect_archive(&mut Cursor::new(bytes));
    }
}
