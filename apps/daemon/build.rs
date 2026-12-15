//! Windows resources of the daemon package's executables.
//!
//! - `asciiwall-setup.exe` embeds an `asInvoker` application manifest (REL-003). Without one,
//!   Windows installer detection may treat an executable named "setup" as an installer and
//!   request elevation; the per-user installer must never need administrator rights.
//! - `asciiwall-daemon.exe` and `asciiwall-setup.exe` carry the AsciiWall brand icon (APP-001)
//!   so Explorer, Task Manager and Apps & Features show the logo. The icon is compiled into a
//!   `.res` file here, from `assets/branding/asciiwall.ico`, without a resource compiler or any
//!   build dependency; the MSVC linker takes `.res` inputs directly.

use std::fs;
use std::path::{Path, PathBuf};

const ICON: &str = "../../assets/branding/asciiwall.ico";
const ICON_BINARIES: [&str; 2] = ["asciiwall-daemon", "asciiwall-setup"];

/// `RT_ICON` and `RT_GROUP_ICON` resource types.
const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
/// The application icon group: the lowest group ID is the one Explorer shows.
const ICON_GROUP_ID: u16 = 1;
/// `MOVEABLE | DISCARDABLE` (icons) and `MOVEABLE | PURE | DISCARDABLE` (groups).
const ICON_FLAGS: u16 = 0x1010;
const GROUP_FLAGS: u16 = 0x1030;
/// English (United States), the language rc.exe uses by default.
const LANGUAGE: u16 = 0x0409;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={ICON}");
    let windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    if !(windows && msvc) {
        return;
    }
    println!("cargo:rustc-link-arg-bin=asciiwall-setup=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-bin=asciiwall-setup=/MANIFESTUAC:level='asInvoker'");

    let ico = fs::read(ICON).unwrap_or_else(|error| panic!("read {ICON}: {error}"));
    let res = icon_resources(&ico).unwrap_or_else(|error| panic!("{ICON}: {error}"));
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let path = out.join("asciiwall-icon.res");
    fs::write(&path, res).unwrap_or_else(|error| panic!("write {}: {error}", path.display()));
    for binary in ICON_BINARIES {
        println!("cargo:rustc-link-arg-bin={binary}={}", display(&path));
    }
}

fn display(path: &Path) -> String {
    path.to_str().expect("OUT_DIR is UTF-8").to_owned()
}

/// One image of an `.ico` file.
struct IconImage<'a> {
    width: u8,
    height: u8,
    colors: u8,
    planes: u16,
    bit_count: u16,
    data: &'a [u8],
}

fn u16_at(bytes: &[u8], at: usize) -> Result<u16, String> {
    bytes
        .get(at..at + 2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .ok_or_else(|| "truncated icon".to_owned())
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32, String> {
    bytes
        .get(at..at + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or_else(|| "truncated icon".to_owned())
}

fn parse_ico(ico: &[u8]) -> Result<Vec<IconImage<'_>>, String> {
    if u16_at(ico, 0)? != 0 || u16_at(ico, 2)? != 1 {
        return Err("not an icon file".into());
    }
    let count = usize::from(u16_at(ico, 4)?);
    if count == 0 || count > 64 {
        return Err(format!("unsupported image count {count}"));
    }
    (0..count)
        .map(|index| {
            let entry = 6 + 16 * index;
            let header = ico.get(entry..entry + 4).ok_or("truncated directory")?;
            let size = usize::try_from(u32_at(ico, entry + 8)?).map_err(|e| e.to_string())?;
            let offset = usize::try_from(u32_at(ico, entry + 12)?).map_err(|e| e.to_string())?;
            let data = offset
                .checked_add(size)
                .and_then(|end| ico.get(offset..end))
                .ok_or("image data outside the file")?;
            Ok(IconImage {
                width: header[0],
                height: header[1],
                colors: header[2],
                planes: u16_at(ico, entry + 4)?.max(1),
                bit_count: u16_at(ico, entry + 6)?,
                data,
            })
        })
        .collect()
}

/// One entry of a 32-bit `.res` file with ordinal type and name.
fn push_resource(res: &mut Vec<u8>, kind: u16, name: u16, flags: u16, data: &[u8]) {
    let size = u32::try_from(data.len()).expect("resource under 4 GiB");
    res.extend_from_slice(&size.to_le_bytes());
    res.extend_from_slice(&32_u32.to_le_bytes());
    res.extend_from_slice(&[0xFF, 0xFF]);
    res.extend_from_slice(&kind.to_le_bytes());
    res.extend_from_slice(&[0xFF, 0xFF]);
    res.extend_from_slice(&name.to_le_bytes());
    res.extend_from_slice(&0_u32.to_le_bytes()); // DataVersion
    res.extend_from_slice(&flags.to_le_bytes());
    res.extend_from_slice(&LANGUAGE.to_le_bytes());
    res.extend_from_slice(&0_u32.to_le_bytes()); // Version
    res.extend_from_slice(&0_u32.to_le_bytes()); // Characteristics
    res.extend_from_slice(data);
    while !res.len().is_multiple_of(4) {
        res.push(0);
    }
}

/// `RT_ICON` images 1..=n and the `RT_GROUP_ICON` directory that names them.
fn icon_resources(ico: &[u8]) -> Result<Vec<u8>, String> {
    let images = parse_ico(ico)?;
    let mut res = Vec::new();
    // A `.res` file starts with an empty entry that marks it as 32-bit.
    push_resource(&mut res, 0, 0, 0, &[]);
    let mut group = Vec::with_capacity(6 + 14 * images.len());
    group.extend_from_slice(&0_u16.to_le_bytes());
    group.extend_from_slice(&1_u16.to_le_bytes());
    group.extend_from_slice(&u16::try_from(images.len()).unwrap_or(0).to_le_bytes());
    for (index, image) in images.iter().enumerate() {
        let id = u16::try_from(index + 1).map_err(|e| e.to_string())?;
        push_resource(&mut res, RT_ICON, id, ICON_FLAGS, image.data);
        group.extend_from_slice(&[image.width, image.height, image.colors, 0]);
        group.extend_from_slice(&image.planes.to_le_bytes());
        group.extend_from_slice(&image.bit_count.to_le_bytes());
        let size = u32::try_from(image.data.len()).map_err(|e| e.to_string())?;
        group.extend_from_slice(&size.to_le_bytes());
        group.extend_from_slice(&id.to_le_bytes());
    }
    push_resource(&mut res, RT_GROUP_ICON, ICON_GROUP_ID, GROUP_FLAGS, &group);
    Ok(res)
}
