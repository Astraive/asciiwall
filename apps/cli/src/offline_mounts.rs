use std::path::{Component, Path, PathBuf};

use crate::arguments::ConvertArgs;

/// Rejects paths whose backing filesystem cannot be positively classified as local.
pub(crate) fn reject_network_paths(config: Option<&Path>, request: &ConvertArgs) -> Result<(), ()> {
    let mut paths = Vec::with_capacity(4);
    paths.push(request.image.as_path());
    if let Some(font) = request.font.as_deref() {
        paths.push(font);
    }
    if request.output.as_os_str() != "-" {
        paths.push(request.output.as_path());
    }
    if let Some(config) = config {
        paths.push(config);
    }

    let paths = paths
        .into_iter()
        .map(absolute_lexical_path)
        .collect::<Result<Vec<_>, _>>()?;

    #[cfg(target_os = "linux")]
    let mounts = linux::mounts()?;
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    let mounts = bsd::mounts()?;
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
    return Err(());

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
    {
        for path in &paths {
            let fs_type = mounts
                .iter()
                .filter(|mount| path.starts_with(&mount.path))
                .max_by_key(|mount| mount.path.components().count())
                .map(|mount| mount.fs_type.as_str())
                .ok_or(())?;
            if !is_known_local_fs(fs_type) {
                return Err(());
            }
        }
        for path in &paths {
            reject_symlink_components(path)?;
        }
        Ok(())
    }
}

struct Mount {
    path: PathBuf,
    fs_type: String,
}

fn absolute_lexical_path(path: &Path) -> Result<PathBuf, ()> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map_err(|_| ())?.join(path)
    };
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(component.as_os_str()),
            Component::CurDir => {}
            // Do not collapse `..`: traversal through a symlink before `..` changes meaning.
            Component::ParentDir => return Err(()),
            Component::Normal(part) => normalized.push(part),
        }
    }
    if normalized.is_absolute() { Ok(normalized) } else { Err(()) }
}

fn reject_symlink_components(path: &Path) -> Result<(), ()> {
    let mut prefix = PathBuf::new();
    for component in path.components() {
        prefix.push(component.as_os_str());
        match std::fs::symlink_metadata(&prefix) {
            Ok(metadata) if metadata.file_type().is_symlink() => return Err(()),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(_) => return Err(()),
        }
    }
    Ok(())
}

fn is_known_local_fs(fs_type: &str) -> bool {
    matches!(
        fs_type,
        "apfs"
            | "btrfs"
            | "cd9660"
            | "devfs"
            | "exfat"
            | "ext2"
            | "ext3"
            | "ext4"
            | "f2fs"
            | "hfs"
            | "iso9660"
            | "msdos"
            | "ntfs"
            | "ntfs3"
            | "ramfs"
            | "squashfs"
            | "tmpfs"
            | "udf"
            | "ufs"
            | "vfat"
            | "xfs"
            | "zfs"
    )
}

#[cfg(target_os = "linux")]
mod linux {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::path::PathBuf;

    use super::Mount;

    pub(super) fn mounts() -> Result<Vec<Mount>, ()> {
        let contents = std::fs::read("/proc/self/mountinfo").map_err(|_| ())?;
        contents
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .map(parse_mount_line)
            .collect()
    }

    fn parse_mount_line(line: &[u8]) -> Result<Mount, ()> {
        let fields = line.split(|byte| *byte == b' ').collect::<Vec<_>>();
        let separator = fields.iter().position(|field| *field == b"-").ok_or(())?;
        if separator < 6 || fields.len() <= separator + 1 {
            return Err(());
        }
        let path = unescape_mount_field(fields[4])?;
        let fs_type = std::str::from_utf8(fields[separator + 1]).map_err(|_| ())?;
        if path.is_empty() || fs_type.is_empty() {
            return Err(());
        }
        Ok(Mount {
            path: PathBuf::from(OsStr::from_bytes(&path)),
            fs_type: fs_type.to_owned(),
        })
    }

    fn unescape_mount_field(field: &[u8]) -> Result<Vec<u8>, ()> {
        let mut decoded = Vec::with_capacity(field.len());
        let mut index = 0;
        while index < field.len() {
            if field[index] != b'\\' {
                decoded.push(field[index]);
                index += 1;
                continue;
            }
            let escape = field.get(index + 1..index + 4).ok_or(())?;
            decoded.push(match escape {
                b"040" => b' ',
                b"011" => b'\t',
                b"012" => b'\n',
                b"134" => b'\\',
                _ => return Err(()),
            });
            index += 4;
        }
        Ok(decoded)
    }
}

#[cfg(any(target_os = "macos", target_os = "freebsd"))]
mod bsd {
    use std::ffi::CStr;
    use std::os::unix::ffi::OsStrExt;
    use std::path::PathBuf;

    use super::Mount;

    pub(super) fn mounts() -> Result<Vec<Mount>, ()> {
        let mut entries = std::ptr::null_mut();
        // SAFETY: getmntinfo writes a process-global table pointer valid for this snapshot.
        let count = unsafe { libc::getmntinfo(&mut entries, libc::MNT_NOWAIT) };
        if count <= 0 || entries.is_null() {
            return Err(());
        }
        // SAFETY: getmntinfo returned `count` contiguous statfs records.
        let entries = unsafe { std::slice::from_raw_parts(entries, count as usize) };
        entries
            .iter()
            .map(|entry| {
                // SAFETY: statfs names are fixed-size, NUL-terminated C strings.
                let path = unsafe { CStr::from_ptr(entry.f_mntonname.as_ptr()) };
                // SAFETY: same fixed-size NUL-terminated guarantee for f_fstypename.
                let fs_type = unsafe { CStr::from_ptr(entry.f_fstypename.as_ptr()) };
                Ok(Mount {
                    path: PathBuf::from(std::ffi::OsStr::from_bytes(path.to_bytes())),
                    fs_type: fs_type.to_str().map_err(|_| ())?.to_owned(),
                })
            })
            .collect()
    }
}
