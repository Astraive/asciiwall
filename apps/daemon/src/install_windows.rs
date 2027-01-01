// Windows adapters for `ascii_runtime::install` (REL-003, REL-007).
//
// - `HkcuRegistry` implements the per-user `RegistryPort` over `HKEY_CURRENT_USER`, or over a
//   private application hive file loaded with `RegLoadAppKeyW` (no privilege needed). Tests and
//   `asciiwall-setup --registry-hive` use the hive so the real user registry is never touched.
// - `WindowsProcessPort` finds processes whose image lies in the install root (Toolhelp snapshot +
//   `QueryFullProcessImageNameW`), asks them to close with `WM_CLOSE` on their top-level windows
//   (the desktop app then runs its own surface teardown), waits, and terminates as a last resort.
// - `free_space` reports the free bytes available to the user on a folder's volume.
// - `notify_association_change` tells the shell that file associations changed.

#![allow(dead_code)]

use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::time::Duration;

use ascii_runtime::install::{
    OwnedProcess, ProcessError, ProcessPort, RegistryError, RegistryPort, RegistryValue,
    registry::{MAX_STRING_VALUE_CHARS, validate_key, validate_name, validate_value},
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_INVALID_PARAMETER,
        ERROR_SUCCESS, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM, WAIT_OBJECT_0, WIN32_ERROR,
    },
    Storage::FileSystem::GetDiskFreeSpaceExW,
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_ALL_ACCESS, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_DWORD,
            REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW,
            RegDeleteKeyW, RegDeleteValueW, RegLoadAppKeyW, RegOpenKeyExW, RegQueryInfoKeyW,
            RegQueryValueExW, RegSetValueExW,
        },
        Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
            QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
        },
    },
    UI::{
        Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify},
        WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, PostMessageW, WM_CLOSE},
    },
};

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn registry_error(code: WIN32_ERROR) -> RegistryError {
    match code {
        ERROR_ACCESS_DENIED => RegistryError::Denied,
        other => RegistryError::Platform(format!("Win32 error {other}")),
    }
}

struct OwnedKey(HKEY);

impl Drop for OwnedKey {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.0) };
    }
}

/// Per-user registry: `HKEY_CURRENT_USER`, or a private application hive.
#[derive(Debug)]
pub(crate) struct HkcuRegistry {
    root: HKEY,
    owned: bool,
}

impl HkcuRegistry {
    /// The signed-in user's hive.
    pub(crate) fn current_user() -> Self {
        Self {
            root: HKEY_CURRENT_USER,
            owned: false,
        }
    }

    /// A private hive file (created when absent) loaded for this process only. Nothing is written
    /// to the user's real registry through it.
    pub(crate) fn app_hive(path: &Path) -> io::Result<Self> {
        let file = wide_path(path);
        let mut key: HKEY = null_mut();
        let status = unsafe { RegLoadAppKeyW(file.as_ptr(), &mut key, KEY_ALL_ACCESS, 0, 0) };
        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        Ok(Self {
            root: key,
            owned: true,
        })
    }

    fn open(&self, key: &str, access: u32) -> Result<Option<OwnedKey>, RegistryError> {
        validate_key(key)?;
        let subkey = wide(key);
        let mut handle: HKEY = null_mut();
        match unsafe { RegOpenKeyExW(self.root, subkey.as_ptr(), 0, access, &mut handle) } {
            ERROR_SUCCESS => Ok(Some(OwnedKey(handle))),
            ERROR_FILE_NOT_FOUND => Ok(None),
            other => Err(registry_error(other)),
        }
    }

    fn create(&self, key: &str) -> Result<OwnedKey, RegistryError> {
        validate_key(key)?;
        let subkey = wide(key);
        let mut handle: HKEY = null_mut();
        let status = unsafe {
            RegCreateKeyExW(
                self.root,
                subkey.as_ptr(),
                0,
                null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE | KEY_QUERY_VALUE,
                null(),
                &mut handle,
                null_mut(),
            )
        };
        if status != ERROR_SUCCESS {
            return Err(registry_error(status));
        }
        Ok(OwnedKey(handle))
    }
}

impl Drop for HkcuRegistry {
    fn drop(&mut self) {
        if self.owned {
            unsafe { RegCloseKey(self.root) };
        }
    }
}

impl RegistryPort for HkcuRegistry {
    fn get(&self, key: &str, name: &str) -> Result<Option<RegistryValue>, RegistryError> {
        validate_name(name)?;
        let Some(handle) = self.open(key, KEY_QUERY_VALUE)? else {
            return Ok(None);
        };
        let name = wide(name);
        let mut kind: REG_VALUE_TYPE = 0;
        let mut bytes = 0_u32;
        match unsafe {
            RegQueryValueExW(
                handle.0,
                name.as_ptr(),
                null(),
                &mut kind,
                null_mut(),
                &mut bytes,
            )
        } {
            ERROR_SUCCESS => {}
            ERROR_FILE_NOT_FOUND => return Ok(None),
            other => return Err(registry_error(other)),
        }
        let limit = (MAX_STRING_VALUE_CHARS + 1) * 2;
        match kind {
            REG_SZ if (bytes as usize) <= limit => {
                let mut buffer = vec![0_u16; (bytes as usize).div_ceil(2).max(1)];
                let mut size = bytes;
                let status = unsafe {
                    RegQueryValueExW(
                        handle.0,
                        name.as_ptr(),
                        null(),
                        &mut kind,
                        buffer.as_mut_ptr().cast(),
                        &mut size,
                    )
                };
                if status != ERROR_SUCCESS {
                    return Err(registry_error(status));
                }
                let units = (size as usize / 2).min(buffer.len());
                let text = &buffer[..units];
                let end = text
                    .iter()
                    .position(|unit| *unit == 0)
                    .unwrap_or(text.len());
                Ok(Some(
                    String::from_utf16(&text[..end])
                        .map_or(RegistryValue::Unsupported, RegistryValue::String),
                ))
            }
            REG_DWORD if bytes == 4 => {
                let mut value = 0_u32;
                let mut size = 4_u32;
                let status = unsafe {
                    RegQueryValueExW(
                        handle.0,
                        name.as_ptr(),
                        null(),
                        &mut kind,
                        (&mut value as *mut u32).cast(),
                        &mut size,
                    )
                };
                if status != ERROR_SUCCESS {
                    return Err(registry_error(status));
                }
                Ok(Some(RegistryValue::Dword(value)))
            }
            _ => Ok(Some(RegistryValue::Unsupported)),
        }
    }

    fn set(&mut self, key: &str, name: &str, value: &RegistryValue) -> Result<(), RegistryError> {
        validate_name(name)?;
        validate_value(value)?;
        let handle = self.create(key)?;
        let name = wide(name);
        let status = match value {
            RegistryValue::String(text) => {
                let data = wide(text);
                unsafe {
                    RegSetValueExW(
                        handle.0,
                        name.as_ptr(),
                        0,
                        REG_SZ,
                        data.as_ptr().cast(),
                        (data.len() * 2) as u32,
                    )
                }
            }
            RegistryValue::Dword(number) => unsafe {
                RegSetValueExW(
                    handle.0,
                    name.as_ptr(),
                    0,
                    REG_DWORD,
                    (number as *const u32).cast(),
                    4,
                )
            },
            RegistryValue::Unsupported => {
                return Err(RegistryError::InvalidValue("unsupported value type"));
            }
        };
        if status != ERROR_SUCCESS {
            return Err(registry_error(status));
        }
        Ok(())
    }

    fn delete_value(&mut self, key: &str, name: &str) -> Result<bool, RegistryError> {
        validate_name(name)?;
        let Some(handle) = self.open(key, KEY_SET_VALUE)? else {
            return Ok(false);
        };
        let name = wide(name);
        match unsafe { RegDeleteValueW(handle.0, name.as_ptr()) } {
            ERROR_SUCCESS => Ok(true),
            ERROR_FILE_NOT_FOUND => Ok(false),
            other => Err(registry_error(other)),
        }
    }

    fn delete_key_if_empty(&mut self, key: &str) -> Result<bool, RegistryError> {
        let Some(handle) = self.open(key, KEY_QUERY_VALUE)? else {
            return Ok(false);
        };
        let mut subkeys = 0_u32;
        let mut values = 0_u32;
        let status = unsafe {
            RegQueryInfoKeyW(
                handle.0,
                null_mut(),
                null_mut(),
                null(),
                &mut subkeys,
                null_mut(),
                null_mut(),
                &mut values,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        if status != ERROR_SUCCESS {
            return Err(registry_error(status));
        }
        drop(handle);
        if subkeys != 0 || values != 0 {
            return Ok(false);
        }
        let subkey = wide(key);
        match unsafe { RegDeleteKeyW(self.root, subkey.as_ptr()) } {
            ERROR_SUCCESS => Ok(true),
            ERROR_FILE_NOT_FOUND => Ok(false),
            other => Err(registry_error(other)),
        }
    }
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

fn open_process(access: u32, pid: u32) -> Option<OwnedHandle> {
    let handle = unsafe { OpenProcess(access, 0, pid) };
    (!handle.is_null()).then_some(OwnedHandle(handle))
}

fn process_image(pid: u32) -> Option<PathBuf> {
    let process = open_process(PROCESS_QUERY_LIMITED_INFORMATION, pid)?;
    let mut buffer = vec![0_u16; 32_768];
    let mut size = buffer.len() as u32;
    if unsafe { QueryFullProcessImageNameW(process.0, 0, buffer.as_mut_ptr(), &mut size) } == 0 {
        return None;
    }
    Some(PathBuf::from(String::from_utf16_lossy(
        &buffer[..size as usize],
    )))
}

fn path_inside(path: &Path, root: &Path) -> bool {
    let fold = |p: &Path| {
        p.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    };
    let path = fold(path);
    let root = fold(root);
    path.starts_with(&format!("{root}\\"))
}

/// Upper bound on processes inspected in one snapshot.
const MAX_SNAPSHOT_PROCESSES: usize = 65_536;

/// Process table access for stopping owned workers and surfaces.
#[derive(Debug, Default)]
pub(crate) struct WindowsProcessPort;

struct CloseRequest {
    pid: u32,
    posted: bool,
}

unsafe extern "system" fn post_close(hwnd: HWND, lparam: LPARAM) -> i32 {
    let request = unsafe { &mut *(lparam as *mut CloseRequest) };
    let mut owner = 0_u32;
    unsafe { GetWindowThreadProcessId(hwnd, &mut owner) };
    if owner == request.pid && unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) } != 0 {
        request.posted = true;
    }
    1
}

impl ProcessPort for WindowsProcessPort {
    fn owned_processes(&mut self, root: &Path) -> Result<Vec<OwnedProcess>, ProcessError> {
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(ProcessError(io::Error::last_os_error().to_string()));
        }
        let snapshot = OwnedHandle(snapshot);
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut owned = Vec::new();
        let mut more = unsafe { Process32FirstW(snapshot.0, &mut entry) } != 0;
        let mut seen = 0;
        while more && seen < MAX_SNAPSHOT_PROCESSES {
            seen += 1;
            let pid = entry.th32ProcessID;
            // Processes of other users or elevated ones cannot be opened and are never ours.
            if pid > 4
                && let Some(image) = process_image(pid)
                && path_inside(&image, root)
            {
                owned.push(OwnedProcess { pid, image });
            }
            more = unsafe { Process32NextW(snapshot.0, &mut entry) } != 0;
        }
        Ok(owned)
    }

    fn request_close(&mut self, pid: u32) -> Result<bool, ProcessError> {
        let mut request = CloseRequest { pid, posted: false };
        unsafe {
            EnumWindows(
                Some(post_close),
                (&mut request as *mut CloseRequest) as LPARAM,
            )
        };
        Ok(request.posted)
    }

    fn wait_exit(&mut self, pid: u32, timeout: Duration) -> Result<bool, ProcessError> {
        let Some(process) = open_process(PROCESS_SYNCHRONIZE, pid) else {
            return match io::Error::last_os_error().raw_os_error() {
                // The pid no longer names a process.
                Some(code) if code == ERROR_INVALID_PARAMETER as i32 => Ok(true),
                _ => Err(ProcessError(io::Error::last_os_error().to_string())),
            };
        };
        let millis = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
        Ok(unsafe { WaitForSingleObject(process.0, millis) } == WAIT_OBJECT_0)
    }

    fn terminate(&mut self, pid: u32) -> Result<(), ProcessError> {
        let Some(process) = open_process(PROCESS_TERMINATE, pid) else {
            return match io::Error::last_os_error().raw_os_error() {
                Some(code) if code == ERROR_INVALID_PARAMETER as i32 => Ok(()),
                _ => Err(ProcessError(io::Error::last_os_error().to_string())),
            };
        };
        if unsafe { TerminateProcess(process.0, 1) } == 0 {
            return Err(ProcessError(io::Error::last_os_error().to_string()));
        }
        Ok(())
    }
}

/// Free bytes available to the current user on the volume holding `path` (or its nearest existing
/// ancestor).
pub(crate) fn free_space(path: &Path) -> Option<u64> {
    let mut probe = Some(path);
    while let Some(candidate) = probe {
        if candidate.exists() {
            let wide = wide_path(candidate);
            let mut available = 0_u64;
            let ok = unsafe {
                GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, null_mut(), null_mut())
            };
            return (ok != 0).then_some(available);
        }
        probe = candidate.parent();
    }
    None
}

/// Tells the shell that file associations changed so Explorer refreshes icons and handlers.
pub(crate) fn notify_association_change() {
    unsafe {
        SHChangeNotify(
            SHCNE_ASSOCCHANGED as i32,
            SHCNF_IDLIST,
            null::<c_void>(),
            null(),
        )
    };
}

#[cfg(test)]
mod install_windows_tests {
    use super::*;
    use ascii_runtime::install::registry::RUN_KEY;

    fn scratch(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "asciiwall-rel003-{name}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn app_hive_registry_round_trips_typed_values_and_keeps_non_empty_keys() {
        let dir = scratch("hive");
        {
            let mut hive = HkcuRegistry::app_hive(&dir.join("user.dat")).unwrap();
            hive.set(
                RUN_KEY,
                "AsciiWall",
                &RegistryValue::string("\"C:\\a b\\x.exe\" --autostart"),
            )
            .unwrap();
            hive.set(
                r"Software\Classes\.asciiwall",
                "",
                &RegistryValue::string("AsciiWall.Package"),
            )
            .unwrap();
            hive.set(r"Software\Test", "Size", &RegistryValue::Dword(42))
                .unwrap();
            assert_eq!(
                hive.get(RUN_KEY, "asciiwall").unwrap(),
                Some(RegistryValue::string("\"C:\\a b\\x.exe\" --autostart"))
            );
            assert_eq!(
                hive.get(r"Software\Test", "Size").unwrap(),
                Some(RegistryValue::Dword(42))
            );
            assert_eq!(hive.get(r"Software\Missing", "x").unwrap(), None);
            assert!(
                !hive
                    .delete_key_if_empty(r"Software\Classes\.asciiwall")
                    .unwrap()
            );
            assert!(
                hive.delete_value(r"Software\Classes\.asciiwall", "")
                    .unwrap()
            );
            assert!(
                !hive
                    .delete_value(r"Software\Classes\.asciiwall", "")
                    .unwrap()
            );
            assert!(
                hive.delete_key_if_empty(r"Software\Classes\.asciiwall")
                    .unwrap()
            );
            assert!(
                !hive
                    .delete_key_if_empty(r"Software\Classes\.asciiwall")
                    .unwrap()
            );
            assert!(hive.set(r"SYSTEM\x", "", &RegistryValue::Dword(1)).is_err());
        }
        // A reload of the same file sees the persisted values.
        let hive = HkcuRegistry::app_hive(&dir.join("user.dat")).unwrap();
        assert_eq!(
            hive.get(r"Software\Test", "Size").unwrap(),
            Some(RegistryValue::Dword(42))
        );
        drop(hive);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn process_port_finds_stops_and_reports_processes_inside_a_root() {
        // A copy of the system command interpreter stands in for an owned helper: it has no
        // window, so the close request is not delivered and the port must terminate it.
        let dir = scratch("proc");
        let system = std::env::var_os("SystemRoot")
            .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        let helper = dir.join("asciiwall.exe");
        std::fs::copy(system.join("System32").join("cmd.exe"), &helper).unwrap();
        let mut child = std::process::Command::new(&helper)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut port = WindowsProcessPort;
        let found = (0..50)
            .find_map(|_| {
                let owned = port.owned_processes(&dir).unwrap();
                if owned.iter().any(|p| p.pid == child.id()) {
                    Some(owned)
                } else {
                    std::thread::sleep(Duration::from_millis(20));
                    None
                }
            })
            .expect("helper process is listed as owned");
        assert!(found.iter().all(|p| path_inside(&p.image, &dir)));
        assert!(
            !port.request_close(child.id()).unwrap(),
            "no window to close"
        );
        assert!(
            !port
                .wait_exit(child.id(), Duration::from_millis(50))
                .unwrap()
        );
        port.terminate(child.id()).unwrap();
        assert!(port.wait_exit(child.id(), Duration::from_secs(5)).unwrap());
        let _ = child.wait();
        assert!(port.owned_processes(&dir).unwrap().is_empty());
        assert!(free_space(&dir).is_some_and(|free| free > 0));
        assert!(free_space(&dir.join("not").join("yet")).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
