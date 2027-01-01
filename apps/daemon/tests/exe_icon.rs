//! APP-001: the shipped executables carry the AsciiWall brand icon as their application icon.
//!
//! The built executables are opened as data files (never run), and the first icon group must
//! hold every size of `assets/branding/asciiwall.ico`.

#![cfg(windows)]

use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows_sys::Win32::Foundation::FreeLibrary;
use windows_sys::Win32::System::LibraryLoader::{
    FindResourceW, LOAD_LIBRARY_AS_DATAFILE, LoadLibraryExW, LoadResource, LockResource,
    SizeofResource,
};

const RT_GROUP_ICON: u16 = 14;
const RT_ICON: u16 = 3;

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

fn ico_image_count() -> u16 {
    let ico = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../assets/branding/asciiwall.ico"
    ))
    .unwrap();
    u16::from_le_bytes([ico[4], ico[5]])
}

/// Returns the image count of icon group 1 and checks each referenced `RT_ICON` exists.
fn icon_group(exe: &Path) -> Option<u16> {
    let path = wide(exe);
    // SAFETY: a NUL-terminated path; mapped as data only, so no code of the module runs.
    let module = unsafe {
        LoadLibraryExW(
            path.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_AS_DATAFILE,
        )
    };
    assert!(!module.is_null(), "{} did not load as data", exe.display());
    let read = || -> Option<u16> {
        // SAFETY: integer resource IDs are passed as MAKEINTRESOURCE pointers.
        let group = unsafe {
            FindResourceW(
                module,
                std::ptr::without_provenance::<u16>(1),
                std::ptr::without_provenance::<u16>(usize::from(RT_GROUP_ICON)),
            )
        };
        if group.is_null() {
            return None;
        }
        // SAFETY: `group` belongs to `module`, which stays loaded until `FreeLibrary` below.
        let (bytes, size) = unsafe {
            let handle = LoadResource(module, group);
            (
                LockResource(handle).cast::<u8>(),
                SizeofResource(module, group),
            )
        };
        // SAFETY: the loader maps `size` bytes of resource data at `bytes`.
        let data = unsafe { std::slice::from_raw_parts(bytes, size as usize) };
        let count = u16::from_le_bytes([data[4], data[5]]);
        for index in 0..usize::from(count) {
            let entry = 6 + 14 * index;
            let id = u16::from_le_bytes([data[entry + 12], data[entry + 13]]);
            // SAFETY: as above.
            let image = unsafe {
                FindResourceW(
                    module,
                    std::ptr::without_provenance::<u16>(usize::from(id)),
                    std::ptr::without_provenance::<u16>(usize::from(RT_ICON)),
                )
            };
            assert!(!image.is_null(), "icon image {id} missing");
        }
        Some(count)
    };
    let count = read();
    // SAFETY: the module was loaded above and is released once.
    unsafe { FreeLibrary(module) };
    count
}

#[test]
fn daemon_and_setup_carry_the_brand_icon() {
    let expected = ico_image_count();
    for exe in [
        env!("CARGO_BIN_EXE_asciiwall-daemon"),
        env!("CARGO_BIN_EXE_asciiwall-setup"),
    ] {
        assert_eq!(
            icon_group(Path::new(exe)),
            Some(expected),
            "{exe} must embed every size of asciiwall.ico"
        );
    }
}
