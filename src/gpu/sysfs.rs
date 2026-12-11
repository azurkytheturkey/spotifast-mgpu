//! What Linux says about its graphics cards, read from plain files under
//! `root` (`/`, or a folder a test fills): the PCI devices in sysfs, the names
//! udev's hardware database or the PCI ID list give them, and the name
//! NVIDIA's driver gives its own cards.
//!
//! Nothing here opens a card. Opening one, as a driver's own queries do,
//! wakes a discrete GPU that sleeps while nothing draws on it.

use std::path::{Path, PathBuf};

use super::{Gpu, maker, short_slot};

const NVIDIA: u16 = 0x10de;
const AMD: u16 = 0x1002;
/// The vendor id of the devices in AMD's processors, which share one PCI
/// device with an APU's graphics: the security processor, USB, audio.
const AMD_PROCESSOR: u16 = 0x1022;
const INTEL: u16 = 0x8086;

/// The kernel drivers that draw: Mesa's for AMD, Intel and nouveau, and
/// NVIDIA's own. A card another driver holds, such as `vfio-pci` for a
/// virtual machine, draws nothing for this computer.
const DRAWING_DRIVERS: [&str; 6] = ["amdgpu", "radeon", "i915", "xe", "nouveau", "nvidia"];

/// Where sysfs lists the PCI devices, one folder each, named by address.
const PCI_DEVICES: &str = "sys/bus/pci/devices";

/// Where distributions keep the PCI ID list that `lspci` names devices from.
const PCI_IDS: [&str; 3] = [
    "usr/share/hwdata/pci.ids",
    "usr/share/misc/pci.ids",
    "usr/share/pci.ids",
];

/// A PCI device, as its `uevent` file describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Device {
    /// Its address: domain, bus, device and function, as `0000:01:00.0`.
    pub(super) slot: String,
    vendor: u16,
    device: u16,
    /// The PCI class, such as `0x030000` for a VGA controller.
    class: u32,
    /// The kernel driver bound to it, if any.
    pub(super) driver: Option<String>,
}

impl Device {
    /// Reads a `uevent` file such as
    /// `DRIVER=nvidia\nPCI_CLASS=30000\nPCI_ID=10DE:2520\nPCI_SLOT_NAME=0000:01:00.0`.
    /// `None` without the ids.
    fn parse(slot: &str, uevent: &str) -> Option<Self> {
        let mut found = Self {
            slot: slot.to_owned(),
            vendor: 0,
            device: 0,
            class: 0,
            driver: None,
        };
        let mut ids = false;
        for line in uevent.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match key {
                "DRIVER" => found.driver = Some(value.to_owned()),
                "PCI_CLASS" => found.class = u32::from_str_radix(value, 16).ok()?,
                "PCI_ID" => {
                    let (vendor, device) = value.split_once(':')?;
                    found.vendor = u16::from_str_radix(vendor, 16).ok()?;
                    found.device = u16::from_str_radix(device, 16).ok()?;
                    ids = true;
                }
                "PCI_SLOT_NAME" => found.slot = value.to_owned(),
                _ => {}
            }
        }
        ids.then_some(found)
    }

    /// A display controller with a driver that draws.
    fn draws(&self) -> bool {
        self.class >> 16 == 0x03
            && self
                .driver
                .as_deref()
                .is_some_and(|driver| DRAWING_DRIVERS.contains(&driver))
    }

    fn bus(&self) -> Option<u8> {
        let bus = self.slot.split(':').nth(1)?;
        u8::from_str_radix(bus, 16).ok()
    }

    /// The address without its function, which every function of one
    /// device shares: `0000:05:00` for `0000:05:00.2`.
    fn base(&self) -> &str {
        self.slot
            .rsplit_once('.')
            .map_or(self.slot.as_str(), |(base, _)| base)
    }

    /// What Settings saves for it: `10de:2520@0000:01:00.0`.
    fn id(&self) -> String {
        format!("{:04x}:{:04x}@{}", self.vendor, self.device, self.slot)
    }
}

/// Every PCI device, in PCI order.
pub(super) fn devices(root: &Path) -> Vec<Device> {
    let Ok(entries) = std::fs::read_dir(root.join(PCI_DEVICES)) else {
        return Vec::new();
    };
    let mut devices: Vec<Device> = entries
        .flatten()
        .filter_map(|entry| {
            let slot = entry.file_name().into_string().ok()?;
            let uevent = std::fs::read_to_string(entry.path().join("uevent")).ok()?;
            Device::parse(&slot, &uevent)
        })
        .collect();
    // Addresses are hexadecimal of a fixed width, so text order is PCI order.
    devices.sort_by(|a, b| a.slot.cmp(&b.slot));
    devices
}

/// Whether `card` is a discrete GPU, as far as its address and its
/// neighbours tell. An integrated GPU is part of the processor: Intel's sits
/// on bus 0, and so did AMD's before Ryzen; since then AMD's shares one PCI
/// device with the processor's own functions, which carry AMD's processor
/// vendor id. NVIDIA has made no integrated GPU for a PC in over a decade,
/// so every NVIDIA card counts, as switcheroo-control counts them.
fn is_discrete(card: &Device, all: &[Device]) -> bool {
    let on_bus_zero = card.bus() == Some(0);
    match card.vendor {
        NVIDIA => true,
        INTEL => !on_bus_zero,
        AMD => {
            !on_bus_zero
                && !all
                    .iter()
                    .any(|other| other.vendor == AMD_PROCESSOR && other.base() == card.base())
        }
        _ => false,
    }
}

/// Settings' list: the discrete cards that draw, with their names. Two
/// cards of one name are told apart by their addresses.
pub(super) fn discrete(root: &Path) -> Vec<Gpu> {
    let devices = devices(root);
    let cards: Vec<&Device> = devices
        .iter()
        .filter(|device| device.draws() && is_discrete(device, &devices))
        .collect();
    // The PCI ID list is read once, and only for a card udev cannot name.
    let mut pci_ids = None;
    let names: Vec<String> = cards
        .iter()
        .map(|card| name(root, card, &mut pci_ids))
        .collect();
    cards
        .iter()
        .zip(&names)
        .map(|(card, name)| {
            let shared = names.iter().filter(|other| *other == name).count() > 1;
            Gpu {
                id: card.id(),
                name: if shared {
                    format!("{name} ({})", short_slot(&card.slot))
                } else {
                    name.clone()
                },
            }
        })
        .collect()
}

/// The card a saved `id` names: the one at its address with its ids, or
/// else the only card with those ids, which has moved to another slot.
pub(super) fn find<'a>(devices: &'a [Device], id: &str) -> Option<&'a Device> {
    let (ids, slot) = id.split_once('@')?;
    let (vendor, device) = ids.split_once(':')?;
    let vendor = u16::from_str_radix(vendor, 16).ok()?;
    let device = u16::from_str_radix(device, 16).ok()?;
    let same: Vec<&Device> = devices
        .iter()
        .filter(|card| card.draws() && card.vendor == vendor && card.device == device)
        .collect();
    let moved = match same.as_slice() {
        [only] => Some(*only),
        _ => None,
    };
    same.into_iter().find(|card| card.slot == slot).or(moved)
}

/// The environment that points the drivers at `card`, as each variable's
/// name and value, where `None` removes it. `current` reads the
/// environment as it is.
pub(super) fn variables(
    card: &Device,
    current: impl Fn(&str) -> Option<String>,
) -> Vec<(&'static str, Option<String>)> {
    if card.driver.as_deref() == Some("nvidia") {
        // NVIDIA's PRIME render offload: its EGL driver takes the window for
        // the first, and GLX loads NVIDIA's library for the second. A
        // DRI_PRIME left in place would ask Mesa for another card.
        // `__NV_PRIME_RENDER_OFFLOAD_PROVIDER`, which picks among several
        // NVIDIA cards, stays as the listener set it.
        vec![
            ("__NV_PRIME_RENDER_OFFLOAD", Some("1".to_owned())),
            ("__GLX_VENDOR_LIBRARY_NAME", Some("nvidia".to_owned())),
            ("DRI_PRIME", None),
        ]
    } else {
        // Mesa takes the card by the tag udev gives its address.
        let mut variables = vec![
            (
                "DRI_PRIME",
                Some(format!("pci-{}", card.slot.replace([':', '.'], "_"))),
            ),
            ("__NV_PRIME_RENDER_OFFLOAD", None),
            ("__NV_PRIME_RENDER_OFFLOAD_PROVIDER", None),
        ];
        // GLX would load NVIDIA's library, which cannot draw on this card.
        if current("__GLX_VENDOR_LIBRARY_NAME").as_deref() == Some("nvidia") {
            variables.push(("__GLX_VENDOR_LIBRARY_NAME", None));
        }
        variables
    }
}

/// The device files of the card the environment points the drivers at:
/// `DRI_PRIME` naming a PCI address, or NVIDIA's offload, which draws on
/// NVIDIA's cards. Empty for any other `DRI_PRIME`, such as `1` (Mesa's
/// "not the default card"), which names no card here.
pub(super) fn chosen_nodes(root: &Path, current: impl Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let devices = devices(root);
    let chosen: Vec<&Device> =
        if let Some(slot) = current("DRI_PRIME").as_deref().and_then(prime_slot) {
            devices.iter().filter(|card| card.slot == slot).collect()
        } else if current("__NV_PRIME_RENDER_OFFLOAD").as_deref() == Some("1") {
            devices
                .iter()
                .filter(|card| card.draws() && card.driver.as_deref() == Some("nvidia"))
                .collect()
        } else {
            Vec::new()
        };
    chosen
        .into_iter()
        .flat_map(|card| nodes(root, card))
        .collect()
}

/// The address a `DRI_PRIME` of the form `pci-0000_01_00_0` names.
fn prime_slot(value: &str) -> Option<String> {
    let mut parts = value.strip_prefix("pci-")?.split('_');
    let (domain, bus, device, function) =
        (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    parts
        .next()
        .is_none()
        .then(|| format!("{domain}:{bus}:{device}.{function}"))
}

/// A card's device files under `/dev/dri`, as its `drm` folder in sysfs
/// names them: `card1` and `renderD129`.
fn nodes(root: &Path, card: &Device) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(root.join(PCI_DEVICES).join(&card.slot).join("drm")) else {
        return Vec::new();
    };
    let mut nodes: Vec<PathBuf> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            (name.starts_with("card") || name.starts_with("renderD"))
                .then(|| Path::new("/dev/dri").join(name))
        })
        .collect();
    nodes.sort();
    nodes
}

/// A card's name: NVIDIA's driver's own for its cards, else the product
/// udev's hardware database or the PCI ID list (`pci_ids`, read the first
/// time a card needs it) gives, else its maker and ids.
fn name(root: &Path, card: &Device, pci_ids: &mut Option<Option<String>>) -> String {
    if card.driver.as_deref() == Some("nvidia")
        && let Some(model) = nvidia_model(root, &card.slot)
    {
        return model;
    }
    let model = udev_model(root, &card.slot).or_else(|| {
        pci_ids
            .get_or_insert_with(|| read_pci_ids(root))
            .as_deref()
            .and_then(|list| pci_ids_model(list, card.vendor, card.device))
    });
    model
        .and_then(|model| product(card.vendor, &model))
        .unwrap_or_else(|| {
            let ids = format!("{:04x}:{:04x}", card.vendor, card.device);
            match maker(card.vendor) {
                Some(maker) => format!("{maker} GPU {ids}"),
                None => format!("GPU {ids}"),
            }
        })
}

/// The model line NVIDIA's driver writes for each of its cards, such as
/// `Model: \t\t NVIDIA GeForce RTX 3060 Laptop GPU`.
fn nvidia_model(root: &Path, slot: &str) -> Option<String> {
    let path = root
        .join("proc/driver/nvidia/gpus")
        .join(slot)
        .join("information");
    let text = std::fs::read_to_string(path).ok()?;
    text.lines()
        .find_map(|line| line.strip_prefix("Model:"))
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .map(str::to_owned)
}

/// The model udev's hardware database gave the device, which udev keeps in
/// its database file for it: `E:ID_MODEL_FROM_DATABASE=GA106M [GeForce RTX
/// 3060 Mobile / Max-Q]`.
fn udev_model(root: &Path, slot: &str) -> Option<String> {
    let text = std::fs::read_to_string(root.join(format!("run/udev/data/+pci:{slot}"))).ok()?;
    text.lines()
        .find_map(|line| line.strip_prefix("E:ID_MODEL_FROM_DATABASE="))
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .map(str::to_owned)
}

/// The PCI ID list, from the first place a distribution keeps it.
fn read_pci_ids(root: &Path) -> Option<String> {
    PCI_IDS
        .iter()
        .find_map(|path| std::fs::read_to_string(root.join(path)).ok())
}

/// The model the PCI ID list gives a device: a device line, indented once,
/// under its vendor's line.
fn pci_ids_model(list: &str, vendor: u16, device: u16) -> Option<String> {
    let vendor = format!("{vendor:04x}");
    let device = format!("{device:04x}");
    let mut in_vendor = false;
    for line in list.lines() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        match line.strip_prefix('\t') {
            // A subsystem, indented twice, or another vendor's device.
            Some(rest) if rest.starts_with('\t') || !in_vendor => {}
            Some(rest) => {
                if let Some((id, model)) = rest.split_once("  ")
                    && id.eq_ignore_ascii_case(&device)
                {
                    return Some(model.trim().to_owned());
                }
            }
            // The next vendor: this one does not list the device.
            None if in_vendor => return None,
            None => {
                in_vendor = line
                    .split_once("  ")
                    .is_some_and(|(id, _)| id.eq_ignore_ascii_case(&vendor));
            }
        }
    }
    None
}

/// What a database's model reads as a product: `GA106M [GeForce RTX 3060
/// Mobile / Max-Q]` names the chip and then, in brackets, the cards made
/// from it, so the brackets win, after the maker's short name:
/// `NVIDIA GeForce RTX 3060 Mobile / Max-Q`.
fn product(vendor: u16, model: &str) -> Option<String> {
    let bracketed = model
        .split_once('[')
        .and_then(|(_, rest)| rest.split_once(']'))
        .map(|(inside, _)| inside.trim())
        .filter(|inside| !inside.is_empty());
    let model = bracketed.unwrap_or(model).trim();
    if model.is_empty() {
        return None;
    }
    Some(match maker(vendor) {
        Some(maker) if !model.starts_with(maker) => format!("{maker} {model}"),
        _ => model.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A computer of files, for one test.
    struct Machine {
        root: PathBuf,
    }

    impl Machine {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "spotifast-gpu-{name}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            Self { root }
        }

        /// A PCI device, as sysfs lists it.
        fn device(&self, slot: &str, ids: &str, class: &str, driver: Option<&str>) -> &Self {
            let mut uevent = String::new();
            if let Some(driver) = driver {
                uevent.push_str(&format!("DRIVER={driver}\n"));
            }
            uevent.push_str(&format!(
                "PCI_CLASS={class}\nPCI_ID={ids}\nPCI_SUBSYS_ID=1043:16A2\nPCI_SLOT_NAME={slot}\nMODALIAS=pci:v0000\n"
            ));
            self.file(&format!("{PCI_DEVICES}/{slot}/uevent"), &uevent)
        }

        /// The device files a card's `drm` folder names.
        fn nodes(&self, slot: &str, names: &[&str]) -> &Self {
            for name in names {
                std::fs::create_dir_all(
                    self.root
                        .join(PCI_DEVICES)
                        .join(slot)
                        .join("drm")
                        .join(name),
                )
                .unwrap();
            }
            self
        }

        fn file(&self, path: &str, text: &str) -> &Self {
            let path = self.root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
            self
        }

        fn devices(&self) -> Vec<Device> {
            devices(&self.root)
        }

        fn card(&self, slot: &str) -> Device {
            self.devices()
                .into_iter()
                .find(|device| device.slot == slot)
                .unwrap()
        }
    }

    impl Drop for Machine {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// The environment, for the functions that read it.
    fn environment(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        move |name| {
            pairs
                .iter()
                .find(|(each, _)| each == name)
                .map(|(_, value)| value.clone())
        }
    }

    /// A laptop with Intel graphics in its processor and an NVIDIA card
    /// beside them, with the card's audio function.
    fn intel_and_nvidia(name: &str) -> Machine {
        let machine = Machine::new(name);
        machine
            .device("0000:00:00.0", "8086:9B54", "60000", Some("skl_uncore"))
            .device("0000:00:02.0", "8086:9BC4", "30000", Some("i915"))
            .device("0000:01:00.0", "10DE:2520", "30000", Some("nvidia"))
            .device("0000:01:00.1", "10DE:228E", "40300", Some("snd_hda_intel"))
            .nodes("0000:00:02.0", &["card1", "renderD128"])
            .nodes("0000:01:00.0", &["card0", "renderD129"]);
        machine
    }

    #[test]
    fn a_uevent_gives_the_address_ids_class_and_driver() {
        let device = Device::parse(
            "0000:01:00.0",
            "DRIVER=nvidia\nPCI_CLASS=30000\nPCI_ID=10DE:2520\nPCI_SUBSYS_ID=1043:16A2\nPCI_SLOT_NAME=0000:01:00.0\n",
        )
        .unwrap();
        assert_eq!(
            device,
            Device {
                slot: "0000:01:00.0".into(),
                vendor: 0x10de,
                device: 0x2520,
                class: 0x030000,
                driver: Some("nvidia".into()),
            }
        );
        assert!(device.draws());
        assert_eq!(device.id(), "10de:2520@0000:01:00.0");

        let unbound = Device::parse("0000:02:00.0", "PCI_CLASS=30200\nPCI_ID=10DE:2520\n").unwrap();
        assert_eq!(unbound.driver, None);
        assert!(!unbound.draws());
        assert_eq!(Device::parse("0000:02:00.0", "PCI_CLASS=30000\n"), None);
        assert_eq!(Device::parse("0000:02:00.0", "PCI_ID=10DE\n"), None);
    }

    #[test]
    fn a_hybrid_laptop_lists_its_nvidia_card_by_the_drivers_name() {
        let machine = intel_and_nvidia("hybrid");
        machine.file(
            "proc/driver/nvidia/gpus/0000:01:00.0/information",
            "Model: \t\t NVIDIA GeForce RTX 3060 Laptop GPU\nIRQ:   \t\t 143\nBus Location: \t 0000:01:00.0\n",
        );
        assert_eq!(
            discrete(&machine.root),
            [Gpu {
                id: "10de:2520@0000:01:00.0".into(),
                name: "NVIDIA GeForce RTX 3060 Laptop GPU".into(),
            }]
        );
    }

    #[test]
    fn an_apus_graphics_are_left_out_and_a_radeon_card_is_named_by_udev() {
        let machine = Machine::new("apu");
        machine
            .device("0000:03:00.0", "1002:73FF", "30000", Some("amdgpu"))
            .device("0000:03:00.1", "1002:AB28", "40300", Some("snd_hda_intel"))
            .device("0000:05:00.0", "1002:1681", "30000", Some("amdgpu"))
            .device("0000:05:00.1", "1002:1640", "40300", Some("snd_hda_intel"))
            .device("0000:05:00.2", "1022:15C7", "108000", Some("ccp"))
            .device("0000:05:00.3", "1022:161D", "C0330", Some("xhci_hcd"))
            .file(
                "run/udev/data/+pci:0000:03:00.0",
                "I:4211187\nE:ID_PCI_CLASS_FROM_DATABASE=Display controller\nE:ID_VENDOR_FROM_DATABASE=Advanced Micro Devices, Inc. [AMD/ATI]\nE:ID_MODEL_FROM_DATABASE=Navi 23 [Radeon RX 6600/6600 XT/6600M]\nG:systemd\n",
            );
        assert_eq!(
            discrete(&machine.root),
            [Gpu {
                id: "1002:73ff@0000:03:00.0".into(),
                name: "AMD Radeon RX 6600/6600 XT/6600M".into(),
            }]
        );
    }

    #[test]
    fn integrated_graphics_on_bus_zero_are_left_out() {
        let machine = Machine::new("bus-zero");
        machine
            .device("0000:00:01.0", "1002:9874", "30000", Some("amdgpu"))
            .device("0000:00:02.0", "8086:3E92", "30000", Some("i915"));
        assert!(discrete(&machine.root).is_empty());
    }

    #[test]
    fn an_intel_arc_card_is_named_from_the_pci_id_list() {
        let machine = Machine::new("arc");
        machine
            .device("0000:00:02.0", "8086:A780", "30000", Some("i915"))
            .device("0000:03:00.0", "8086:56A0", "30000", Some("xe"))
            .file(
                "usr/share/misc/pci.ids",
                "# PCI ids\n1002  Advanced Micro Devices, Inc. [AMD/ATI]\n\t56a0  Not this one\n8086  Intel Corporation\n\t56a0  DG2 [Arc A770]\n\t\t1043 1234  Some board\n\ta780  Raptor Lake-S GT1 [UHD Graphics 770]\nC 03  Display controller\n",
            );
        assert_eq!(
            discrete(&machine.root),
            [Gpu {
                id: "8086:56a0@0000:03:00.0".into(),
                name: "Intel Arc A770".into(),
            }]
        );
    }

    #[test]
    fn two_cards_of_one_name_are_told_apart_by_their_addresses() {
        let machine = Machine::new("twins");
        machine
            .device("0000:01:00.0", "10DE:2204", "30000", Some("nouveau"))
            .device("0000:02:00.0", "10DE:2204", "30000", Some("nouveau"));
        let names: Vec<String> = discrete(&machine.root)
            .into_iter()
            .map(|gpu| gpu.name)
            .collect();
        // No database names them here, so their maker and ids do.
        assert_eq!(
            names,
            [
                "NVIDIA GPU 10de:2204 (01:00.0)",
                "NVIDIA GPU 10de:2204 (02:00.0)"
            ]
        );
    }

    #[test]
    fn a_card_held_for_a_virtual_machine_is_left_out() {
        let machine = Machine::new("vfio");
        machine
            .device("0000:01:00.0", "10DE:2204", "30000", Some("vfio-pci"))
            .device("0000:02:00.0", "10DE:2484", "30000", None);
        assert!(discrete(&machine.root).is_empty());
    }

    #[test]
    fn a_saved_card_is_found_at_its_address_or_alone_in_another_slot() {
        let machine = Machine::new("find");
        machine
            .device("0000:00:02.0", "8086:9BC4", "30000", Some("i915"))
            .device("0000:03:00.0", "1002:73FF", "30000", Some("amdgpu"))
            .device("0000:04:00.0", "10DE:2204", "30000", Some("nvidia"))
            .device("0000:05:00.0", "10DE:2204", "30000", Some("nvidia"));
        let devices = machine.devices();
        let found = |id| find(&devices, id).map(|card| card.slot.as_str());
        assert_eq!(found("10de:2204@0000:05:00.0"), Some("0000:05:00.0"));
        // The only card with its ids, moved from 02:00.0.
        assert_eq!(found("1002:73ff@0000:02:00.0"), Some("0000:03:00.0"));
        // Two cards with these ids, neither at the saved address.
        assert_eq!(found("10de:2204@0000:09:00.0"), None);
        assert_eq!(found("10de:1234@0000:04:00.0"), None);
        assert_eq!(found("not a card"), None);
    }

    #[test]
    fn an_nvidia_card_is_drawn_on_through_prime_render_offload() {
        let machine = intel_and_nvidia("offload");
        let card = machine.card("0000:01:00.0");
        assert_eq!(
            variables(&card, environment(&[("DRI_PRIME", "1")])),
            [
                ("__NV_PRIME_RENDER_OFFLOAD", Some("1".to_owned())),
                ("__GLX_VENDOR_LIBRARY_NAME", Some("nvidia".to_owned())),
                ("DRI_PRIME", None),
            ]
        );
    }

    #[test]
    fn a_mesa_card_is_named_to_dri_prime_by_its_address() {
        let machine = Machine::new("mesa");
        machine.device("0001:0a:00.0", "1002:73FF", "30000", Some("amdgpu"));
        let card = machine.card("0001:0a:00.0");
        let expected = |glx: bool| {
            let mut expected = vec![
                ("DRI_PRIME", Some("pci-0001_0a_00_0".to_owned())),
                ("__NV_PRIME_RENDER_OFFLOAD", None),
                ("__NV_PRIME_RENDER_OFFLOAD_PROVIDER", None),
            ];
            if glx {
                expected.push(("__GLX_VENDOR_LIBRARY_NAME", None));
            }
            expected
        };
        assert_eq!(variables(&card, environment(&[])), expected(false));
        assert_eq!(
            variables(&card, environment(&[("__GLX_VENDOR_LIBRARY_NAME", "mesa")])),
            expected(false)
        );
        assert_eq!(
            variables(
                &card,
                environment(&[("__GLX_VENDOR_LIBRARY_NAME", "nvidia")])
            ),
            expected(true)
        );
    }

    #[test]
    fn the_card_the_environment_chose_gives_its_device_files() {
        let machine = intel_and_nvidia("nodes");
        let nodes = |pairs: &[(&str, &str)]| chosen_nodes(&machine.root, environment(pairs));
        assert_eq!(
            nodes(&[("DRI_PRIME", "pci-0000_00_02_0")]),
            [
                PathBuf::from("/dev/dri/card1"),
                PathBuf::from("/dev/dri/renderD128")
            ]
        );
        assert_eq!(
            nodes(&[("__NV_PRIME_RENDER_OFFLOAD", "1")]),
            [
                PathBuf::from("/dev/dri/card0"),
                PathBuf::from("/dev/dri/renderD129")
            ]
        );
        // Mesa's own "another card" and nothing at all name no card here.
        assert_eq!(nodes(&[("DRI_PRIME", "1")]), Vec::<PathBuf>::new());
        assert_eq!(nodes(&[]), Vec::<PathBuf>::new());
    }

    #[test]
    fn the_pci_id_list_names_a_device_only_under_its_vendor() {
        let list = "# comment\n\n10de  NVIDIA Corporation\n\t2520  GA106M [GeForce RTX 3060 Mobile / Max-Q]\n\t\t1043 16a2  Some laptop\n1002  Advanced Micro Devices, Inc. [AMD/ATI]\n\t2520  Not NVIDIA's\nC 03  Display controller\n\t00  VGA compatible controller\n";
        assert_eq!(
            pci_ids_model(list, 0x10de, 0x2520).as_deref(),
            Some("GA106M [GeForce RTX 3060 Mobile / Max-Q]")
        );
        assert_eq!(
            pci_ids_model(list, 0x1002, 0x2520).as_deref(),
            Some("Not NVIDIA's")
        );
        assert_eq!(pci_ids_model(list, 0x10de, 0x16a2), None);
        assert_eq!(pci_ids_model(list, 0x8086, 0x2520), None);
    }

    #[test]
    fn a_database_model_reads_as_the_product_after_its_maker() {
        assert_eq!(
            product(0x10de, "GA106M [GeForce RTX 3060 Mobile / Max-Q]").as_deref(),
            Some("NVIDIA GeForce RTX 3060 Mobile / Max-Q")
        );
        assert_eq!(
            product(0x1002, "Navi 21 [Radeon RX 6800/6800 XT / 6900 XT]").as_deref(),
            Some("AMD Radeon RX 6800/6800 XT / 6900 XT")
        );
        assert_eq!(product(0x8086, "DG1").as_deref(), Some("Intel DG1"));
        assert_eq!(
            product(0x10de, "NVIDIA RTX A2000").as_deref(),
            Some("NVIDIA RTX A2000")
        );
        assert_eq!(product(0x10de, "  "), None);
    }
}
