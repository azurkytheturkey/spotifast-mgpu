//! Windows' graphics adapters, and the graphics preference Windows keeps for
//! Spotifast, through the system's own interfaces: the kernel's graphics
//! thunks (D3DKMT, the layer DXGI is built on, which needs no COM and opens
//! no device on any card, so none wakes) and the registry. What to make of
//! them is `super::adapters`'.

use std::io;
use std::os::windows::ffi::OsStrExt;

use windows_sys::Wdk::Graphics::Direct3D::{
    D3DKMT_ADAPTERADDRESS, D3DKMT_ADAPTERINFO, D3DKMT_ADAPTERREGISTRYINFO, D3DKMT_ADAPTERTYPE,
    D3DKMT_ADAPTERTYPE_0, D3DKMT_CLOSEADAPTER, D3DKMT_DRIVER_DESCRIPTION, D3DKMT_ENUMADAPTERS2,
    D3DKMT_QUERY_DEVICE_IDS, D3DKMT_QUERYADAPTERINFO, D3DKMT_SEGMENTGROUPSIZEINFO,
    D3DKMTCloseAdapter, D3DKMTEnumAdapters2, D3DKMTQueryAdapterInfo, KMTQAITYPE_ADAPTERADDRESS,
    KMTQAITYPE_ADAPTERREGISTRYINFO, KMTQAITYPE_ADAPTERTYPE, KMTQAITYPE_DRIVER_DESCRIPTION,
    KMTQAITYPE_GETSEGMENTGROUPSIZE, KMTQAITYPE_PHYSICALADAPTERDEVICEIDS, KMTQUERYADAPTERINFOTYPE,
};
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
    REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegQueryValueExW,
    RegSetValueExW,
};
use windows_sys::core::PCWSTR;

use super::adapters::{self, Adapter};

/// Where Windows keeps each program's graphics preference.
const PREFERENCES: PCWSTR = windows_sys::w!("Software\\Microsoft\\DirectX\\UserGpuPreferences");

/// Every display adapter Windows has, described without a device on any.
pub(super) fn adapters() -> Vec<Adapter> {
    Opened::all()
        .0
        .iter()
        .filter_map(|adapter| describe(adapter.hAdapter))
        .collect()
}

/// Points Windows' graphics preference for this program at the card
/// `choice` names, or takes the card back out of it for `None`, which is
/// Windows' "Let Windows decide". Returns whether it names the card now.
/// Windows reads it when the program starts.
pub(super) fn prefer(choice: Option<&str>) -> bool {
    let chosen = match choice {
        Some(id) => {
            let adapters = adapters();
            let Some(card) = adapters::find(&adapters, id) else {
                log::warn!(
                    "the graphics card chosen in Settings ({id}) is not in this computer; Windows chooses"
                );
                return false;
            };
            adapters::preference(card, &adapters)
        }
        None => Vec::new(),
    };
    let Some(program) = program() else {
        log::warn!("unable to find Spotifast's own path for Windows' graphics preference");
        return false;
    };
    // One change at a time, so two quick choices cannot read the value
    // before either writes it.
    static EDITING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _editing = EDITING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let edited = Preferences::open(PREFERENCES).and_then(|preferences| {
        preferences.edit(&program, |existing| adapters::edited(existing, &chosen))
    });
    match edited {
        Ok(()) => !chosen.is_empty(),
        Err(error) => {
            log::warn!("unable to change Windows' graphics preference for Spotifast: {error}");
            false
        }
    }
}

/// The adapters' handles, which close again when this goes.
struct Opened(Vec<D3DKMT_ADAPTERINFO>);

impl Opened {
    fn all() -> Self {
        // An adapter that arrives between the count and the list makes the
        // list too small; another count has it.
        for _ in 0..3 {
            let mut list = D3DKMT_ENUMADAPTERS2 {
                NumAdapters: 0,
                pAdapters: std::ptr::null_mut(),
            };
            // SAFETY: with no array, Windows only counts the adapters.
            if unsafe { D3DKMTEnumAdapters2(&mut list) } < 0 {
                break;
            }
            let mut adapters = vec![D3DKMT_ADAPTERINFO::default(); list.NumAdapters as usize];
            list.pAdapters = adapters.as_mut_ptr();
            // SAFETY: the array has room for the `NumAdapters` entries
            // Windows fills, each opening a handle that `drop` closes.
            if unsafe { D3DKMTEnumAdapters2(&mut list) } >= 0 {
                adapters.truncate(list.NumAdapters as usize);
                return Self(adapters);
            }
        }
        Self(Vec::new())
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        for adapter in &self.0 {
            let close = D3DKMT_CLOSEADAPTER {
                hAdapter: adapter.hAdapter,
            };
            // SAFETY: each handle came from D3DKMTEnumAdapters2 and closes
            // once.
            unsafe { D3DKMTCloseAdapter(&close) };
        }
    }
}

/// Asks Windows one thing about an adapter: `answer` holds the question's
/// input and comes back with the answer, or `None` when Windows declines.
fn query<T>(adapter: u32, kind: KMTQUERYADAPTERINFOTYPE, mut answer: T) -> Option<T> {
    let mut info = D3DKMT_QUERYADAPTERINFO {
        hAdapter: adapter,
        Type: kind,
        pPrivateDriverData: (&raw mut answer).cast(),
        PrivateDriverDataSize: size_of::<T>() as u32,
    };
    // SAFETY: the buffer is a `T`, the structure `kind` answers in, and
    // Windows writes no more than the size given.
    let status = unsafe { D3DKMTQueryAdapterInfo(&mut info) };
    (status >= 0).then_some(answer)
}

/// What Settings needs of one adapter, or `None` when Windows does not give
/// its ids.
fn describe(adapter: u32) -> Option<Adapter> {
    let kind = query(
        adapter,
        KMTQAITYPE_ADAPTERTYPE,
        D3DKMT_ADAPTERTYPE {
            Anonymous: D3DKMT_ADAPTERTYPE_0 { Value: 0 },
        },
    )?;
    // SAFETY: the flags and their whole value are the same 32 bits.
    let kind = unsafe { kind.Anonymous.Value };
    let ids = query(
        adapter,
        KMTQAITYPE_PHYSICALADAPTERDEVICEIDS,
        D3DKMT_QUERY_DEVICE_IDS::default(),
    )?
    .DeviceIds;
    let slot = query(
        adapter,
        KMTQAITYPE_ADAPTERADDRESS,
        D3DKMT_ADAPTERADDRESS::default(),
    )
    .map(|at| {
        format!(
            "0000:{:02x}:{:02x}.{:x}",
            at.BusNumber, at.DeviceNumber, at.FunctionNumber
        )
    })
    .unwrap_or_default();
    // An integrated GPU's memory is all the computer's own: there is none
    // apart from it.
    let shared_memory = query(
        adapter,
        KMTQAITYPE_GETSEGMENTGROUPSIZE,
        D3DKMT_SEGMENTGROUPSIZEINFO::default(),
    )
    .map(|sizes| sizes.NonLocalMemory == 0);
    let name = query(
        adapter,
        KMTQAITYPE_DRIVER_DESCRIPTION,
        D3DKMT_DRIVER_DESCRIPTION {
            DriverDescription: [0; 4096],
        },
    )
    .map(|answer| text(&answer.DriverDescription))
    .filter(|name| !name.trim().is_empty())
    .or_else(|| {
        query(
            adapter,
            KMTQAITYPE_ADAPTERREGISTRYINFO,
            D3DKMT_ADAPTERREGISTRYINFO {
                AdapterString: [0; 260],
                BiosString: [0; 260],
                DacType: [0; 260],
                ChipType: [0; 260],
            },
        )
        .map(|answer| text(&answer.AdapterString))
    })
    .unwrap_or_default();
    Some(Adapter {
        vendor: ids.VendorID as u16,
        device: ids.DeviceID as u16,
        subsys: ((ids.SubSystemID & 0xffff) << 16) | (ids.SubVendorID & 0xffff),
        slot,
        name,
        kind,
        shared_memory,
    })
}

/// A string Windows wrote into a fixed array, up to its terminating zero.
fn text(units: &[u16]) -> String {
    let end = units
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

/// This program's path as Windows' preference names a program, terminated:
/// without the `\\?\` that a long path may start with.
fn program() -> Option<Vec<u16>> {
    let path = std::env::current_exe().ok()?;
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    let unc: Vec<u16> = r"\\?\UNC\".encode_utf16().collect();
    let verbatim: Vec<u16> = r"\\?\".encode_utf16().collect();
    if wide.starts_with(&unc) {
        wide.splice(..unc.len(), r"\\".encode_utf16());
    } else if wide.starts_with(&verbatim) {
        wide.drain(..verbatim.len());
    }
    wide.push(0);
    Some(wide)
}

/// The registry key that holds every program's graphics preference, open
/// to read and write; it closes when this goes.
struct Preferences(HKEY);

impl Preferences {
    /// Opens the key at `path` under the user's own settings, making it
    /// when no preference was ever set.
    fn open(path: PCWSTR) -> io::Result<Self> {
        let mut key: HKEY = std::ptr::null_mut();
        // SAFETY: `path` is terminated, and Windows writes the key it opens
        // or makes into `key`.
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                path,
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_QUERY_VALUE | KEY_SET_VALUE,
                std::ptr::null(),
                &mut key,
                std::ptr::null_mut(),
            )
        };
        checked(status).map(|()| Self(key))
    }

    /// Replaces the value `name` with what `change` makes of it: removed
    /// when that is empty, and untouched when it already holds that. A
    /// value that is not text was set some other way, and stays.
    fn edit(&self, name: &[u16], change: impl FnOnce(&str) -> String) -> io::Result<()> {
        let existing = self.read(name)?;
        let updated = change(existing.as_deref().unwrap_or_default());
        match existing {
            Some(existing) if existing == updated => Ok(()),
            None if updated.is_empty() => Ok(()),
            _ if updated.is_empty() => self.delete(name),
            _ => self.write(name, &updated),
        }
    }

    fn read(&self, name: &[u16]) -> io::Result<Option<String>> {
        let mut kind: REG_VALUE_TYPE = 0;
        let mut size: u32 = 0;
        // SAFETY: `name` is terminated; with no buffer, Windows reports only
        // the value's type and size.
        let status = unsafe {
            RegQueryValueExW(
                self.0,
                name.as_ptr(),
                std::ptr::null(),
                &mut kind,
                std::ptr::null_mut(),
                &mut size,
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        checked(status)?;
        if kind != REG_SZ {
            return Err(io::Error::other(
                "the preference was set as something other than text",
            ));
        }
        let mut units = vec![0u16; (size as usize).div_ceil(2)];
        let mut bytes = (units.len() * 2) as u32;
        // SAFETY: the buffer holds `bytes` bytes, which Windows fills no
        // further than.
        let status = unsafe {
            RegQueryValueExW(
                self.0,
                name.as_ptr(),
                std::ptr::null(),
                &mut kind,
                units.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        checked(status)?;
        units.truncate(bytes as usize / 2);
        Ok(Some(text(&units)))
    }

    fn write(&self, name: &[u16], value: &str) -> io::Result<()> {
        let data: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `name` is terminated, and the data is text with its
        // terminating zero, of the size given.
        let status = unsafe {
            RegSetValueExW(
                self.0,
                name.as_ptr(),
                0,
                REG_SZ,
                data.as_ptr().cast(),
                (data.len() * 2) as u32,
            )
        };
        checked(status)
    }

    fn delete(&self, name: &[u16]) -> io::Result<()> {
        // SAFETY: `name` is terminated.
        checked(unsafe { RegDeleteValueW(self.0, name.as_ptr()) })
    }
}

impl Drop for Preferences {
    fn drop(&mut self) {
        // SAFETY: `open` opened the key, and it closes once.
        unsafe { RegCloseKey(self.0) };
    }
}

fn checked(status: WIN32_ERROR) -> io::Result<()> {
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(status as i32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The adapters Windows lists here, whatever they are, are read without
    /// a fault, and every card Settings would list is found by its id.
    #[test]
    fn the_cards_listed_here_are_found_again_by_their_ids() {
        let adapters = adapters();
        for gpu in adapters::discrete(&adapters) {
            assert!(
                adapters::find(&adapters, &gpu.id).is_some(),
                "{gpu:?} among {adapters:?}"
            );
        }
    }

    /// A round trip through a key of its own, so the real preference stays
    /// as it is: written, kept beside another setting, taken back out, and
    /// gone once nothing is left. It changes the registry, so it runs only
    /// when asked: `cargo test --lib gpu::windows -- --ignored`.
    #[test]
    #[ignore = "writes to the registry"]
    fn a_preference_round_trips_through_the_registry() {
        let path = windows_sys::w!("Software\\Spotifast\\GpuPreferenceTest");
        let name: Vec<u16> = "C:\\Test\\spotifast.exe\0".encode_utf16().collect();
        let preferences = Preferences::open(path).unwrap();
        let _ = preferences.delete(&name);
        assert_eq!(preferences.read(&name).unwrap(), None);

        let specific = [
            ("SpecificAdapter", "10DE&2204&38841462".to_owned()),
            ("GpuPreference", "1073741824".to_owned()),
        ];
        preferences
            .write(&name, "AutoHDREnable=2097;GpuPreference=1;")
            .unwrap();
        preferences
            .edit(&name, |existing| adapters::edited(existing, &specific))
            .unwrap();
        assert_eq!(
            preferences.read(&name).unwrap().as_deref(),
            Some("SpecificAdapter=10DE&2204&38841462;GpuPreference=1073741824;AutoHDREnable=2097;")
        );
        preferences
            .edit(&name, |existing| adapters::edited(existing, &[]))
            .unwrap();
        assert_eq!(
            preferences.read(&name).unwrap().as_deref(),
            Some("AutoHDREnable=2097;")
        );
        preferences.write(&name, "GpuPreference=2;").unwrap();
        preferences
            .edit(&name, |existing| adapters::edited(existing, &[]))
            .unwrap();
        assert_eq!(preferences.read(&name).unwrap(), None, "nothing left");
        drop(preferences);
        // SAFETY: the path is terminated, and the key is the test's own.
        unsafe {
            windows_sys::Win32::System::Registry::RegDeleteKeyW(HKEY_CURRENT_USER, path);
        }
    }
}
