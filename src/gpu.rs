//! The graphics card Spotifast draws with.
//!
//! A computer can have more than one: a laptop's integrated GPU beside a
//! discrete one, a desktop with two cards, an external GPU in a dock. OpenGL
//! draws on the one the system picks unless the app asks for another.
//! Settings → Appearance → Graphics card lists the discrete cards
//! ([`discrete`]) and saves the one chosen ([`Gpu::id`]) as `gpu`, and the
//! next start draws on it ([`steer`]). How to ask depends on the system.
//!
//! On Linux it is the environment the drivers read when the first window
//! opens. Mesa's `DRI_PRIME` names a card by its PCI address; NVIDIA's
//! driver draws on its card for `__NV_PRIME_RENDER_OFFLOAD`, and GLX loads
//! NVIDIA's library for `__GLX_VENDOR_LIBRARY_NAME`. They are the variables
//! a desktop's "Launch using Discrete Graphics Card" sets. [`steer`] sets
//! them for this process before anything reads them: the windows draw on
//! that card, MilkDrop's child processes inherit them, and MilkDrop's
//! picture without a window looks for the same card among the EGL devices
//! ([`chosen_nodes`]).
//!
//! Windows keeps a graphics preference for each program, the one Settings
//! → System → Display → Graphics shows, and applies it, to OpenGL as well,
//! when the program starts; MilkDrop's children are the same program.
//! Choosing a card writes it there at once ([`prefer`]), and [`steer`]
//! writes it again at each start, for a copy that has moved.
//!
//! Nothing is listed or changed on a Mac: one with Apple silicon has one
//! GPU, and an Intel one switches between its two by itself.

#[cfg(target_os = "linux")]
use std::path::{Path, PathBuf};

#[cfg(any(windows, test))]
mod adapters;
#[cfg(target_os = "linux")]
mod sysfs;
#[cfg(windows)]
mod windows;

/// A discrete graphics card, as Settings lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gpu {
    /// What Settings saves: the card's PCI vendor and device ids and its PCI
    /// address, as `10de:2520@0000:01:00.0`. The address tells two of the
    /// same card apart; the ids still find a card that moved to another slot.
    pub id: String,
    /// What Settings shows, such as `NVIDIA GeForce RTX 3060 Laptop GPU`.
    pub name: String,
}

/// Whether Spotifast can choose its graphics card here: on Linux and
/// Windows.
pub const CHOOSABLE: bool = cfg!(any(target_os = "linux", windows));

/// The discrete graphics cards in this computer, in PCI order, with their
/// names. It reads files, the PCI database among them, so it runs off the
/// UI thread.
#[cfg(target_os = "linux")]
pub fn discrete() -> Vec<Gpu> {
    sysfs::discrete(Path::new("/"))
}

/// The discrete graphics cards Windows reports, in PCI order, with their
/// drivers' names, one for each set of hardware ids. It asks Windows' kernel
/// about each adapter, so it runs off the UI thread.
#[cfg(windows)]
pub fn discrete() -> Vec<Gpu> {
    adapters::discrete(&windows::adapters())
}

/// None here: a Mac chooses for itself ([`CHOOSABLE`]).
#[cfg(not(any(target_os = "linux", windows)))]
pub fn discrete() -> Vec<Gpu> {
    Vec::new()
}

/// Points the OpenGL drivers at the card `choice` names ([`Gpu::id`]), for
/// this process and the processes it starts, and returns whether it did.
/// `None`, a card that is not in this computer, and a platform where the
/// card cannot be chosen leave the environment as it is.
///
/// A card chosen in Settings replaces any choice the environment already
/// made, such as a `DRI_PRIME` exported for every program, since Settings
/// is where the listener asked for this one.
///
/// # Safety
///
/// It changes the environment, so no other thread may read or write the
/// environment meanwhile: call it before the app starts its threads.
#[cfg(target_os = "linux")]
pub unsafe fn steer(choice: Option<&str>) -> bool {
    let Some(choice) = choice else {
        return false;
    };
    let devices = sysfs::devices(Path::new("/"));
    let Some(card) = sysfs::find(&devices, choice) else {
        log::warn!(
            "the graphics card chosen in Settings ({choice}) is not in this computer, or has no driver that draws; drawing on the system's choice"
        );
        return false;
    };
    for (name, value) in sysfs::variables(card, |name| std::env::var(name).ok()) {
        match value {
            // SAFETY: the caller keeps every other thread away from the
            // environment until this returns.
            Some(value) => unsafe { std::env::set_var(name, value) },
            // SAFETY: as above.
            None => unsafe { std::env::remove_var(name) },
        }
    }
    log::info!(
        "drawing on the graphics card chosen in Settings, at {} ({})",
        card.slot,
        card.driver.as_deref().unwrap_or_default()
    );
    true
}

/// Writes Windows' graphics preference for Spotifast again for the card
/// `choice` names, and returns whether it names the card. It writes again at
/// each start so a portable copy that moved, which Windows knows by its
/// path, keeps the card. `None` leaves the preference as it is: it may be
/// the listener's own, set in Windows' Settings.
///
/// # Safety
///
/// None needed here; the Linux version changes the environment, so callers
/// keep to its rule on every platform.
#[cfg(windows)]
pub unsafe fn steer(choice: Option<&str>) -> bool {
    choice.is_some() && windows::prefer(choice)
}

/// Leaves everything alone: a Mac chooses for itself ([`CHOOSABLE`]).
///
/// # Safety
///
/// None needed here; the Linux version changes the environment, so callers
/// keep to its rule on every platform.
#[cfg(not(any(target_os = "linux", windows)))]
pub unsafe fn steer(_choice: Option<&str>) -> bool {
    false
}

/// Keeps the choice made in Settings where the system remembers a program's
/// graphics card itself: on Windows, the preference Windows keeps for
/// Spotifast, which names the card, or for `None` lets Windows decide again.
/// Windows reads it when Spotifast next starts. Elsewhere the next start's
/// [`steer`] applies the choice, and this does nothing. It may wait for the
/// registry, so it runs off the UI thread.
pub fn prefer(choice: Option<&str>) {
    #[cfg(windows)]
    windows::prefer(choice);
    #[cfg(not(windows))]
    let _ = choice;
}

/// The device files, such as `/dev/dri/renderD129`, of the card the
/// environment points the drivers at: the one [`steer`] chose, or the one a
/// `DRI_PRIME` naming a PCI address or NVIDIA's offload variable chose
/// before Spotifast started. Empty when the environment names no card.
#[cfg(target_os = "linux")]
pub fn chosen_nodes() -> Vec<PathBuf> {
    sysfs::chosen_nodes(Path::new("/"), |name| std::env::var(name).ok())
}

/// A saved card that is not in this computer now, named from its id alone:
/// `NVIDIA GPU at 01:00.0`.
pub fn absent_name(id: &str) -> String {
    let (ids, slot) = id.split_once('@').unwrap_or((id, ""));
    let vendor = ids
        .split_once(':')
        .and_then(|(vendor, _)| u16::from_str_radix(vendor, 16).ok());
    let name = match vendor.and_then(maker) {
        Some(maker) => format!("{maker} GPU"),
        None => "GPU".to_owned(),
    };
    match short_slot(slot) {
        "" => name,
        slot => format!("{name} at {slot}"),
    }
}

/// The short name of a card's maker, by its PCI vendor id, for the three
/// that make the cards [`discrete`] lists.
fn maker(vendor: u16) -> Option<&'static str> {
    match vendor {
        0x10de => Some("NVIDIA"),
        0x1002 => Some("AMD"),
        0x8086 => Some("Intel"),
        _ => None,
    }
}

/// A PCI address without the domain that nearly every computer has only one
/// of: `01:00.0` for `0000:01:00.0`.
fn short_slot(slot: &str) -> &str {
    slot.strip_prefix("0000:").unwrap_or(slot)
}

/// The renderer OpenGL names, without the driver details Mesa and NVIDIA add
/// after it: `AMD Radeon RX 6600 (radeonsi, navi23, LLVM 17.0.6, DRM 3.57)`
/// reads `AMD Radeon RX 6600`, and `NVIDIA GeForce RTX 3060/PCIe/SSE2`, which
/// adds the bus and the instruction set, reads `NVIDIA GeForce RTX 3060`.
pub fn renderer_name(renderer: &str) -> &str {
    let renderer = renderer.split(" (").next().unwrap_or(renderer);
    let end = ["/PCI", "/AGP"]
        .iter()
        .find_map(|bus| renderer.find(bus))
        .unwrap_or(renderer.len());
    renderer[..end].trim()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_card_is_named_by_its_maker_and_address() {
        assert_eq!(
            absent_name("10de:2520@0000:01:00.0"),
            "NVIDIA GPU at 01:00.0"
        );
        assert_eq!(
            absent_name("1002:73ff@0001:03:00.0"),
            "AMD GPU at 0001:03:00.0"
        );
        assert_eq!(
            absent_name("8086:56a0@0000:03:00.0"),
            "Intel GPU at 03:00.0"
        );
        assert_eq!(absent_name("1ed5:0300@0000:05:00.0"), "GPU at 05:00.0");
        assert_eq!(absent_name("not an id"), "GPU");
    }

    #[test]
    fn the_renderer_keeps_its_name_without_the_driver_details() {
        assert_eq!(
            renderer_name("AMD Radeon RX 6600 (radeonsi, navi23, LLVM 17.0.6, DRM 3.57)"),
            "AMD Radeon RX 6600"
        );
        assert_eq!(
            renderer_name("NVIDIA GeForce RTX 3060 Laptop GPU/PCIe/SSE2"),
            "NVIDIA GeForce RTX 3060 Laptop GPU"
        );
        assert_eq!(
            renderer_name("Mesa Intel(R) UHD Graphics 630 (CFL GT2)"),
            "Mesa Intel(R) UHD Graphics 630"
        );
        assert_eq!(
            renderer_name("AMD Radeon RX 5500/5500M (radeonsi, navi14, LLVM 17.0.6)"),
            "AMD Radeon RX 5500/5500M"
        );
        assert_eq!(renderer_name("Apple M2"), "Apple M2");
    }
}
