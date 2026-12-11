//! Choosing the graphics card on Windows, in plain data: which of the
//! adapters Windows reports Settings lists, and the preference that points
//! Windows at the one chosen. `super::windows` reads both from Windows; what
//! to make of them lives here, so the tests run on every platform.
//!
//! Windows keeps a graphics preference for each program, as a text value
//! named by the program's path under
//! `HKEY_CURRENT_USER\Software\Microsoft\DirectX\UserGpuPreferences`: what
//! Settings → System → Display → Graphics writes, and what Windows applies,
//! to OpenGL as well, when the program starts. `GpuPreference=2;` asks for
//! the high-performance GPU, which every Windows 10 and 11 understands.
//! Windows 11's Specific GPU names one adapter by its PCI ids instead:
//! `SpecificAdapter=10DE&2204&38841462;GpuPreference=1073741824;`. Windows
//! does not document the format; the programs that set it for others write
//! it the same way. The value can hold other settings too, such as Auto HDR,
//! which stay as they are.

use super::{Gpu, maker, short_slot};

/// The flags of `D3DKMT_ADAPTERTYPE` this reads, by their bits.
pub(super) const RENDER_SUPPORTED: u32 = 1 << 0;
pub(super) const SOFTWARE_DEVICE: u32 = 1 << 2;
pub(super) const HYBRID_DISCRETE: u32 = 1 << 4;
pub(super) const HYBRID_INTEGRATED: u32 = 1 << 5;
pub(super) const INDIRECT_DISPLAY: u32 = 1 << 6;
pub(super) const PARAVIRTUALIZED: u32 = 1 << 7;

const NVIDIA: u16 = 0x10de;
const AMD: u16 = 0x1002;
const INTEL: u16 = 0x8086;

/// The preference's own keys, which change with the card chosen. Every
/// other key in the value is someone else's.
const GPU_PREFERENCE: &str = "GpuPreference";
const SPECIFIC_ADAPTER: &str = "SpecificAdapter";
/// `GpuPreference` for the high-performance GPU.
const HIGH_PERFORMANCE: &str = "2";
/// `GpuPreference` for the adapter `SpecificAdapter` names.
const SPECIFIC: &str = "1073741824";

/// A display adapter, as Windows' kernel graphics interface describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Adapter {
    pub(super) vendor: u16,
    pub(super) device: u16,
    /// The subsystem's device id above its vendor's, as a PCI hardware id
    /// writes it: `0x38841462` for `SUBSYS_38841462`.
    pub(super) subsys: u32,
    /// Its PCI address, `0000:01:00.0`, or empty when Windows did not say.
    pub(super) slot: String,
    /// What its driver calls it, as Device Manager does.
    pub(super) name: String,
    /// The flags of `D3DKMT_ADAPTERTYPE`.
    pub(super) kind: u32,
    /// Whether all its memory is the computer's own (no memory apart from
    /// it, as an integrated GPU's), when Windows said.
    pub(super) shared_memory: Option<bool>,
}

impl Adapter {
    /// A graphics card that draws: not Windows' software renderer, not an
    /// indirect display such as a remote or virtual screen, and not a
    /// virtual machine's share of the host's GPU.
    fn draws(&self) -> bool {
        self.kind & RENDER_SUPPORTED != 0
            && self.kind & (SOFTWARE_DEVICE | INDIRECT_DISPLAY | PARAVIRTUALIZED) == 0
    }

    /// Whether it is a discrete GPU. A laptop's switchable graphics say
    /// which of the pair each is. Otherwise every NVIDIA card counts, as on
    /// Linux, and an AMD or Intel GPU is integrated when it sits on bus 0,
    /// as Intel's and AMD's older ones do, or when its memory is all the
    /// computer's own, as every integrated GPU's is.
    fn is_discrete(&self) -> bool {
        if self.kind & HYBRID_DISCRETE != 0 {
            return true;
        }
        if self.kind & HYBRID_INTEGRATED != 0 {
            return false;
        }
        match self.vendor {
            NVIDIA => true,
            AMD | INTEL => self.bus() != Some(0) && self.shared_memory != Some(true),
            _ => false,
        }
    }

    fn bus(&self) -> Option<u8> {
        let bus = self.slot.split(':').nth(1)?;
        u8::from_str_radix(bus, 16).ok()
    }

    /// What Settings saves for it, as on Linux: `10de:2520@0000:01:00.0`.
    fn id(&self) -> String {
        format!("{:04x}:{:04x}@{}", self.vendor, self.device, self.slot)
    }

    /// The adapter as Specific GPU names it, by its ids in capitals without
    /// leading zeros: `10DE&2204&38841462`.
    fn key(&self) -> String {
        format!("{:X}&{:X}&{:X}", self.vendor, self.device, self.subsys)
    }
}

/// Settings' list: the discrete adapters that draw, in PCI order. Windows'
/// preference tells adapters apart only by their ids, so two cards with the
/// same ones are one choice; two of one name with different ids are told
/// apart by their addresses.
pub(super) fn discrete(adapters: &[Adapter]) -> Vec<Gpu> {
    let mut drawing: Vec<&Adapter> = adapters
        .iter()
        .filter(|adapter| adapter.draws() && adapter.is_discrete())
        .collect();
    drawing.sort_by(|a, b| a.slot.cmp(&b.slot));
    let mut cards: Vec<&Adapter> = Vec::new();
    for adapter in drawing {
        if !cards.iter().any(|card| card.key() == adapter.key()) {
            cards.push(adapter);
        }
    }
    let names: Vec<String> = cards.iter().map(|card| name(card)).collect();
    cards
        .iter()
        .zip(&names)
        .map(|(card, name)| {
            let shared = names.iter().filter(|other| *other == name).count() > 1;
            Gpu {
                id: card.id(),
                name: if shared && !card.slot.is_empty() {
                    format!("{name} ({})", short_slot(&card.slot))
                } else {
                    name.clone()
                },
            }
        })
        .collect()
}

/// The driver's name for the card, or its maker and ids without one.
fn name(card: &Adapter) -> String {
    let name = card.name.trim();
    if !name.is_empty() {
        return name.to_owned();
    }
    let ids = format!("{:04x}:{:04x}", card.vendor, card.device);
    match maker(card.vendor) {
        Some(maker) => format!("{maker} GPU {ids}"),
        None => format!("GPU {ids}"),
    }
}

/// The adapter a saved `id` names: the one at its address with its ids, or
/// else the only adapter with those ids, which has moved to another slot.
pub(super) fn find<'a>(adapters: &'a [Adapter], id: &str) -> Option<&'a Adapter> {
    let (ids, slot) = id.split_once('@')?;
    let (vendor, device) = ids.split_once(':')?;
    let vendor = u16::from_str_radix(vendor, 16).ok()?;
    let device = u16::from_str_radix(device, 16).ok()?;
    let same: Vec<&Adapter> = adapters
        .iter()
        .filter(|card| card.draws() && card.vendor == vendor && card.device == device)
        .collect();
    let moved = match same.as_slice() {
        [only] => Some(*only),
        _ => None,
    };
    same.into_iter().find(|card| card.slot == slot).or(moved)
}

/// The preference that points Windows at `card`, as keys and values.
/// High performance when that can only mean `card`: the one discrete GPU,
/// and a laptop's switchable one, which Windows 10 also understands.
/// Otherwise Windows 11's Specific GPU, by the card's ids.
pub(super) fn preference(card: &Adapter, adapters: &[Adapter]) -> Vec<(&'static str, String)> {
    let discrete = adapters
        .iter()
        .filter(|adapter| adapter.draws() && adapter.is_discrete())
        .count();
    if card.kind & HYBRID_DISCRETE != 0 && discrete == 1 {
        vec![(GPU_PREFERENCE, HIGH_PERFORMANCE.to_owned())]
    } else {
        vec![
            (SPECIFIC_ADAPTER, card.key()),
            (GPU_PREFERENCE, SPECIFIC.to_owned()),
        ]
    }
}

/// The preference value `existing` with the card's keys replaced by
/// `chosen`, first, and every other key kept as it was, in its order. With
/// nothing chosen the value keeps only the other keys, which is Windows'
/// "Let Windows decide"; empty, the value can go.
pub(super) fn edited(existing: &str, chosen: &[(&str, String)]) -> String {
    let others = existing
        .split(';')
        .filter(|entry| !entry.trim().is_empty())
        .filter(|entry| {
            let key = entry.split_once('=').map_or(*entry, |(key, _)| key).trim();
            !key.eq_ignore_ascii_case(GPU_PREFERENCE) && !key.eq_ignore_ascii_case(SPECIFIC_ADAPTER)
        });
    chosen
        .iter()
        .map(|(key, value)| format!("{key}={value};"))
        .chain(others.map(|entry| format!("{entry};")))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter(vendor: u16, device: u16, slot: &str, kind: u32) -> Adapter {
        Adapter {
            vendor,
            device,
            subsys: 0x3884_1462,
            slot: slot.into(),
            name: String::new(),
            kind,
            shared_memory: None,
        }
    }

    const CARD: u32 = RENDER_SUPPORTED;

    /// A laptop's Intel graphics and NVIDIA card, as switchable graphics.
    fn hybrid_laptop() -> Vec<Adapter> {
        vec![
            Adapter {
                name: "Intel(R) UHD Graphics".into(),
                shared_memory: Some(true),
                ..adapter(INTEL, 0x9bc4, "0000:00:02.0", CARD | HYBRID_INTEGRATED)
            },
            Adapter {
                name: "NVIDIA GeForce RTX 3060 Laptop GPU".into(),
                subsys: 0x16a2_1043,
                shared_memory: Some(false),
                ..adapter(NVIDIA, 0x2520, "0000:01:00.0", CARD | HYBRID_DISCRETE)
            },
            // Windows' own software renderer, which every computer lists.
            Adapter {
                name: "Microsoft Basic Render Driver".into(),
                ..adapter(0x1414, 0x008c, "", CARD | SOFTWARE_DEVICE)
            },
        ]
    }

    #[test]
    fn a_laptop_lists_its_switchable_discrete_gpu_by_the_drivers_name() {
        assert_eq!(
            discrete(&hybrid_laptop()),
            [Gpu {
                id: "10de:2520@0000:01:00.0".into(),
                name: "NVIDIA GeForce RTX 3060 Laptop GPU".into(),
            }]
        );
    }

    #[test]
    fn integrated_graphics_beside_cards_are_left_out_by_their_shared_memory() {
        let adapters = vec![
            // A Ryzen desktop's graphics, which share the computer's memory.
            Adapter {
                name: "AMD Radeon(TM) Graphics".into(),
                shared_memory: Some(true),
                ..adapter(AMD, 0x164e, "0000:0e:00.0", CARD)
            },
            Adapter {
                name: "AMD Radeon RX 7800 XT".into(),
                shared_memory: Some(false),
                ..adapter(AMD, 0x747e, "0000:03:00.0", CARD)
            },
            Adapter {
                name: "Intel(R) Arc(TM) A770 Graphics".into(),
                shared_memory: Some(false),
                ..adapter(INTEL, 0x56a0, "0000:07:00.0", CARD)
            },
            // An NVIDIA card counts whatever its memory is said to be.
            Adapter {
                name: "NVIDIA GeForce RTX 4090".into(),
                shared_memory: Some(true),
                ..adapter(NVIDIA, 0x2684, "0000:01:00.0", CARD)
            },
        ];
        let names: Vec<String> = discrete(&adapters)
            .into_iter()
            .map(|gpu| gpu.name)
            .collect();
        assert_eq!(
            names,
            [
                "NVIDIA GeForce RTX 4090",
                "AMD Radeon RX 7800 XT",
                "Intel(R) Arc(TM) A770 Graphics"
            ]
        );
    }

    #[test]
    fn graphics_on_bus_zero_are_integrated_whatever_their_memory() {
        let adapters = vec![
            adapter(INTEL, 0x3e92, "0000:00:02.0", CARD),
            Adapter {
                shared_memory: Some(false),
                ..adapter(AMD, 0x9874, "0000:00:01.0", CARD)
            },
            adapter(AMD, 0x73ff, "0000:03:00.0", CARD),
        ];
        let ids: Vec<String> = discrete(&adapters).into_iter().map(|gpu| gpu.id).collect();
        assert_eq!(ids, ["1002:73ff@0000:03:00.0"]);
    }

    #[test]
    fn virtual_remote_and_software_adapters_are_left_out() {
        let adapters = vec![
            adapter(NVIDIA, 0x2684, "0000:01:00.0", CARD | PARAVIRTUALIZED),
            adapter(NVIDIA, 0x2684, "0000:02:00.0", CARD | INDIRECT_DISPLAY),
            adapter(NVIDIA, 0x2684, "0000:03:00.0", CARD | SOFTWARE_DEVICE),
            // Display only: it cannot draw.
            adapter(NVIDIA, 0x2684, "0000:04:00.0", 0),
        ];
        assert!(discrete(&adapters).is_empty());
    }

    #[test]
    fn cards_with_the_same_ids_are_one_choice_and_names_are_told_apart() {
        let mut adapters = vec![
            adapter(NVIDIA, 0x2204, "0000:02:00.0", CARD),
            adapter(NVIDIA, 0x2204, "0000:01:00.0", CARD),
            Adapter {
                subsys: 0x1234_10de,
                ..adapter(NVIDIA, 0x2204, "0000:03:00.0", CARD)
            },
        ];
        for card in &mut adapters {
            card.name = "NVIDIA GeForce RTX 3090".into();
        }
        assert_eq!(
            discrete(&adapters),
            [
                Gpu {
                    id: "10de:2204@0000:01:00.0".into(),
                    name: "NVIDIA GeForce RTX 3090 (01:00.0)".into(),
                },
                Gpu {
                    id: "10de:2204@0000:03:00.0".into(),
                    name: "NVIDIA GeForce RTX 3090 (03:00.0)".into(),
                },
            ]
        );
        // Without a name from the driver, its maker and ids.
        let unnamed = [adapter(NVIDIA, 0x2204, "0000:01:00.0", CARD)];
        assert_eq!(discrete(&unnamed)[0].name, "NVIDIA GPU 10de:2204");
    }

    #[test]
    fn a_saved_card_is_found_at_its_address_or_alone_in_another_slot() {
        let adapters = vec![
            adapter(NVIDIA, 0x2204, "0000:04:00.0", CARD),
            adapter(NVIDIA, 0x2204, "0000:05:00.0", CARD),
            adapter(AMD, 0x73ff, "0000:03:00.0", CARD),
        ];
        let found = |id| find(&adapters, id).map(|card| card.slot.as_str());
        assert_eq!(found("10de:2204@0000:05:00.0"), Some("0000:05:00.0"));
        assert_eq!(found("1002:73ff@0000:02:00.0"), Some("0000:03:00.0"));
        assert_eq!(found("10de:2204@0000:09:00.0"), None);
        assert_eq!(found("not a card"), None);
    }

    #[test]
    fn a_laptops_one_discrete_gpu_is_high_performance_for_windows_10_too() {
        let adapters = hybrid_laptop();
        let nvidia = find(&adapters, "10de:2520@0000:01:00.0").unwrap();
        assert_eq!(
            preference(nvidia, &adapters),
            [("GpuPreference", "2".to_owned())]
        );
    }

    #[test]
    fn any_other_card_is_named_to_specific_gpu_by_its_ids() {
        let mut adapters = hybrid_laptop();
        // An external card joins the laptop's own.
        adapters.push(Adapter {
            subsys: 0x0e3a_1002,
            shared_memory: Some(false),
            ..adapter(AMD, 0x73ef, "0000:3c:00.0", CARD)
        });
        let nvidia = find(&adapters, "10de:2520@0000:01:00.0").unwrap();
        assert_eq!(
            preference(nvidia, &adapters),
            [
                ("SpecificAdapter", "10DE&2520&16A21043".to_owned()),
                ("GpuPreference", "1073741824".to_owned()),
            ]
        );
        let external = find(&adapters, "1002:73ef@0000:3c:00.0").unwrap();
        // Capitals, and no leading zeros, as Windows writes them.
        assert_eq!(
            preference(external, &adapters)[0],
            ("SpecificAdapter", "1002&73EF&E3A1002".to_owned())
        );
    }

    #[test]
    fn the_preference_changes_only_the_cards_keys() {
        let specific = [
            ("SpecificAdapter", "10DE&2204&38841462".to_owned()),
            ("GpuPreference", "1073741824".to_owned()),
        ];
        assert_eq!(
            edited("", &specific),
            "SpecificAdapter=10DE&2204&38841462;GpuPreference=1073741824;"
        );
        assert_eq!(
            edited(
                "AutoHDREnable=2097;GpuPreference=1;SwapEffectUpgradeEnable=1;",
                &specific
            ),
            "SpecificAdapter=10DE&2204&38841462;GpuPreference=1073741824;AutoHDREnable=2097;SwapEffectUpgradeEnable=1;"
        );
        assert_eq!(
            edited(
                "SpecificAdapter=1002&73EF&E3A1002;GpuPreference=1073741824;",
                &[("GpuPreference", "2".to_owned())]
            ),
            "GpuPreference=2;"
        );
        // Nothing chosen: only the other keys stay, and none leaves nothing.
        assert_eq!(
            edited(
                "SwapEffectUpgradeEnable=1;gpupreference=2;SpecificAdapter=10DE&2204&38841462",
                &[]
            ),
            "SwapEffectUpgradeEnable=1;"
        );
        assert_eq!(edited("GpuPreference=2;", &[]), "");
        // A key Windows writes in some other form stays as it was.
        assert_eq!(edited("Unknown;GpuPreference=2;", &[]), "Unknown;");
    }
}
