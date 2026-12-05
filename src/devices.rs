use std::collections::HashMap;
use std::fs;
use std::path::Path;

const PROC_INPUT_DEVICES: &str = "/proc/bus/input/devices";
const BY_PATH_DIR: &str = "/dev/input/by-path";

// Linux input event type bits (B: EV=)
const EV_KEY: usize = 0x01;
const EV_REL: usize = 0x02;
const EV_ABS: usize = 0x03;

// Linux input property bits (B: PROP=)
const INPUT_PROP_BUTTONPAD: usize = 0x02;
const INPUT_PROP_POINTING_STICK: usize = 0x05;

// Linux key/button codes (B: KEY=)
const KEY_Q: usize = 16;
const KEY_W: usize = 17;
const KEY_E: usize = 18;
const KEY_ENTER: usize = 28;
const KEY_A: usize = 30;
const KEY_S: usize = 31;
const KEY_SPACE: usize = 57;
const BTN_LEFT: usize = 0x110;
const BTN_TOOL_PEN: usize = 0x140;
const BTN_TOOL_FINGER: usize = 0x145;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceKind {
    Keyboard,
    Touchpad,
    TrackPoint,
    Mouse,
    Tablet,
    Other,
}

impl DeviceKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Keyboard => "keyboard",
            Self::Touchpad => "touchpad",
            Self::TrackPoint => "trackpoint",
            Self::Mouse => "mouse",
            Self::Tablet => "tablet",
            Self::Other => "other",
        }
    }

    pub fn is_interactive(self) -> bool {
        !matches!(self, Self::Other)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BusKind {
    BuiltIn,
    Usb,
    Bluetooth,
    Virtual,
    Other(u16),
}

impl BusKind {
    fn from_bus_id(bus: u16) -> Self {
        match bus {
            0x0011 | 0x0018 | 0x0019 | 0x001c => Self::BuiltIn,
            0x0003 => Self::Usb,
            0x0005 => Self::Bluetooth,
            0x0006 => Self::Virtual,
            other => Self::Other(other),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::BuiltIn => "built-in",
            Self::Usb => "USB",
            Self::Bluetooth => "Bluetooth",
            Self::Virtual => "virtual",
            Self::Other(_) => "other",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputDeviceInfo {
    pub name: String,
    pub phys: String,
    pub bus: BusKind,
    pub vendor: u16,
    pub product: u16,
    pub event_path: String,
    pub by_path: Option<String>,
    pub kind: DeviceKind,
}

impl InputDeviceInfo {
    /// Returns the stable `/dev/input/by-path/...` symlink when available,
    /// falling back to `/dev/input/eventX`.
    pub fn preferred_path(&self) -> &str {
        self.by_path.as_deref().unwrap_or(&self.event_path)
    }
}

fn has_bitmap_bit(bitmap: &str, bit: usize, word_bits: usize) -> bool {
    let words: Vec<&str> = bitmap.split_whitespace().collect();
    if words.is_empty() {
        return false;
    }
    let word_from_right = bit / word_bits;
    let bit_in_word = bit % word_bits;
    if word_from_right >= words.len() {
        return false;
    }
    let word_str = words[words.len() - 1 - word_from_right];
    u64::from_str_radix(word_str, 16)
        .map(|val| (val & (1u64 << bit_in_word)) != 0)
        .unwrap_or(false)
}

fn classify_device(
    name: &str,
    ev_bitmap: &str,
    key_bitmap: &str,
    prop_bitmap: &str,
    word_bits: usize,
) -> DeviceKind {
    let has_ev_key = has_bitmap_bit(ev_bitmap, EV_KEY, word_bits);
    let has_ev_rel = has_bitmap_bit(ev_bitmap, EV_REL, word_bits);
    let has_ev_abs = has_bitmap_bit(ev_bitmap, EV_ABS, word_bits);
    let name_lower = name.to_ascii_lowercase();

    let has_qwerty = has_ev_key
        && [KEY_Q, KEY_W, KEY_E, KEY_A, KEY_S, KEY_ENTER, KEY_SPACE]
            .into_iter()
            .all(|k| has_bitmap_bit(key_bitmap, k, word_bits));

    if has_qwerty {
        return DeviceKind::Keyboard;
    }

    let is_pointing_stick = has_bitmap_bit(prop_bitmap, INPUT_PROP_POINTING_STICK, word_bits)
        || name_lower.contains("trackpoint");
    if is_pointing_stick {
        return DeviceKind::TrackPoint;
    }

    if has_ev_abs && has_ev_key && has_bitmap_bit(key_bitmap, BTN_TOOL_PEN, word_bits) {
        return DeviceKind::Tablet;
    }

    let is_touchpad = has_ev_abs
        && (has_bitmap_bit(key_bitmap, BTN_TOOL_FINGER, word_bits)
            || has_bitmap_bit(prop_bitmap, INPUT_PROP_BUTTONPAD, word_bits)
            || name_lower.contains("touchpad"));
    if is_touchpad {
        return DeviceKind::Touchpad;
    }

    if has_ev_rel && has_ev_key && has_bitmap_bit(key_bitmap, BTN_LEFT, word_bits) {
        return DeviceKind::Mouse;
    }

    DeviceKind::Other
}

fn parse_id_field(line: &str, prefix: &str) -> u16 {
    line.split_whitespace()
        .find_map(|tok| tok.strip_prefix(prefix))
        .and_then(|hex| u16::from_str_radix(hex, 16).ok())
        .unwrap_or(0)
}

pub fn parse_proc_input_devices(contents: &str) -> Vec<InputDeviceInfo> {
    parse_proc_input_devices_with_word_bits(contents, usize::BITS as usize)
}

fn parse_proc_input_devices_with_word_bits(
    contents: &str,
    word_bits: usize,
) -> Vec<InputDeviceInfo> {
    let mut devices = Vec::new();

    for block in contents.split("\n\n") {
        if block.trim().is_empty() {
            continue;
        }

        let mut bus_id = 0u16;
        let mut vendor = 0u16;
        let mut product = 0u16;
        let mut name = String::new();
        let mut phys = String::new();
        let mut event_name: Option<String> = None;
        let mut ev_bitmap = String::new();
        let mut key_bitmap = String::new();
        let mut prop_bitmap = String::new();

        for line in block.lines() {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("I:") {
                bus_id = parse_id_field(rest, "Bus=");
                vendor = parse_id_field(rest, "Vendor=");
                product = parse_id_field(rest, "Product=");
            } else if let Some(rest) = line.strip_prefix("N: Name=") {
                name = rest.trim_matches('"').to_string();
            } else if let Some(rest) = line.strip_prefix("P: Phys=") {
                phys = rest.trim().to_string();
            } else if let Some(rest) = line.strip_prefix("H: Handlers=") {
                event_name = rest
                    .split_whitespace()
                    .find(|tok| tok.starts_with("event"))
                    .map(ToString::to_string);
            } else if let Some(rest) = line.strip_prefix("B: EV=") {
                ev_bitmap = rest.trim().to_string();
            } else if let Some(rest) = line.strip_prefix("B: KEY=") {
                key_bitmap = rest.trim().to_string();
            } else if let Some(rest) = line.strip_prefix("B: PROP=") {
                prop_bitmap = rest.trim().to_string();
            }
        }

        let Some(event_name) = event_name else {
            continue;
        };

        let kind = classify_device(&name, &ev_bitmap, &key_bitmap, &prop_bitmap, word_bits);

        devices.push(InputDeviceInfo {
            name,
            phys,
            bus: BusKind::from_bus_id(bus_id),
            vendor,
            product,
            event_path: format!("/dev/input/{event_name}"),
            by_path: None,
            kind,
        });
    }

    devices
}

fn collect_by_path_symlinks(dir: &Path) -> HashMap<String, String> {
    let mut map: HashMap<String, String> = HashMap::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return map;
    };

    let mut paths: Vec<_> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    paths.sort();

    for link_path in paths {
        let Some(link_name) = link_path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !link_name.contains("-event") {
            continue;
        }
        let Ok(target) = fs::read_link(&link_path) else {
            continue;
        };
        let Some(target_file) = target.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !target_file.starts_with("event") {
            continue;
        }

        let event_path = format!("/dev/input/{target_file}");
        let link_str = link_path.to_string_lossy().into_owned();

        // Prefer non-usbv2 symlinks when multiple symlinks point to the same event node
        match map.get(&event_path) {
            Some(existing) if !existing.contains("usbv2") => {}
            _ => {
                map.insert(event_path, link_str);
            }
        }
    }

    map
}

pub fn discover_input_devices() -> Result<Vec<InputDeviceInfo>, String> {
    let contents = fs::read_to_string(PROC_INPUT_DEVICES)
        .map_err(|e| format!("Failed to read '{PROC_INPUT_DEVICES}': {e}"))?;
    let mut devices = parse_proc_input_devices(&contents);
    let symlinks = collect_by_path_symlinks(Path::new(BY_PATH_DIR));

    for dev in &mut devices {
        if let Some(link) = symlinks.get(&dev.event_path) {
            dev.by_path = Some(link.clone());
        }
    }

    Ok(devices)
}

/// Selects the best default keyboard device from discovered input devices.
/// Prefers built-in keyboards (e.g. i8042 / AT Translated Set 2), then
/// external physical keyboards, then virtual keyboards.
pub fn select_default_keyboard(devices: &[InputDeviceInfo]) -> Option<&InputDeviceInfo> {
    let keyboards: Vec<&InputDeviceInfo> = devices
        .iter()
        .filter(|d| d.kind == DeviceKind::Keyboard)
        .collect();

    keyboards
        .iter()
        .copied()
        .find(|d| d.bus == BusKind::BuiltIn && d.phys.starts_with("isa0060/"))
        .or_else(|| {
            keyboards
                .iter()
                .copied()
                .find(|d| d.bus == BusKind::BuiltIn)
        })
        .or_else(|| {
            keyboards
                .iter()
                .copied()
                .find(|d| d.bus != BusKind::Virtual)
        })
        .or_else(|| keyboards.first().copied())
}

pub fn resolve_device_specs(specs: &[String]) -> Result<Vec<String>, String> {
    let mut resolved = Vec::new();
    let mut discovered: Option<Vec<InputDeviceInfo>> = None;

    for spec in specs {
        let path = if spec.eq_ignore_ascii_case("auto") {
            let devs = match discovered {
                Some(ref devs) => devs,
                None => {
                    discovered = Some(discover_input_devices()?);
                    discovered.as_ref().unwrap()
                }
            };
            let kbd = select_default_keyboard(devs).ok_or_else(|| {
                "Could not auto-detect a keyboard input device; run 'tp-auto-kbbl --test' to list devices and set -d DEVICE"
                    .to_string()
            })?;
            kbd.event_path.clone()
        } else {
            spec.clone()
        };

        if !resolved.iter().any(|existing| existing == &path) {
            resolved.push(path);
        }
    }

    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_PROC_DEVICES: &str = "\
I: Bus=0011 Vendor=0001 Product=0001 Version=ab83
N: Name=\"AT Translated Set 2 keyboard\"
P: Phys=isa0060/serio0/input0
H: Handlers=sysrq kbd leds event0
B: PROP=0
B: EV=120013
B: KEY=402000007 ff803078f800d001 feffffdfffcfffff fffffffffffffffe

I: Bus=0019 Vendor=0000 Product=0006 Version=0000
N: Name=\"Video Bus\"
P: Phys=LNXVIDEO/video/input0
H: Handlers=kbd event1
B: PROP=0
B: EV=3
B: KEY=3e000b00000000 0 0 0

I: Bus=0018 Vendor=04f3 Product=3195 Version=0100
N: Name=\"ELAN0676:00 04F3:3195 Touchpad\"
P: Phys=i2c-ELAN0676:00
H: Handlers=mouse1 event3
B: PROP=5
B: EV=1b
B: KEY=e520 10000 0 0 0 0
B: ABS=2e0800000000003

I: Bus=0011 Vendor=0002 Product=000a Version=0063
N: Name=\"TPPS/2 Elan TrackPoint\"
P: Phys=isa0060/serio1/input0
H: Handlers=mouse2 event4
B: PROP=21
B: EV=7
B: KEY=70000 0 0 0 0
B: REL=3

I: Bus=0003 Vendor=3434 Product=d028 Version=0110
N: Name=\"Keychron Ultra-Link 8K\"
P: Phys=usb-0000:c4:00.3-2.1.1/input0
H: Handlers=mouse3 event17
B: PROP=0
B: EV=17
B: KEY=1f0000 0 0 0 0
B: REL=1943

I: Bus=0003 Vendor=05ac Product=024f Version=0111
N: Name=\"Keychron K3\"
P: Phys=usb-0000:c4:00.3-2.1.2/input0
H: Handlers=sysrq kbd leds event19
B: PROP=0
B: EV=120013
B: KEY=1000000000007 ff9f207ac14057ff febeffdfffefffff fffffffffffffffe

I: Bus=0006 Vendor=2333 Product=6666 Version=0001
N: Name=\"ydotoold virtual device\"
P: Phys=
H: Handlers=sysrq kbd mouse5 event22
B: PROP=0
B: EV=7
B: KEY=ffffffffffffffff ffffffffffffffff ffffffffffffffff fffffffffffffffe
B: REL=3

I: Bus=0003 Vendor=056a Product=037b Version=0110
N: Name=\"Wacom One by Wacom M Pen\"
P: Phys=usb-0000:c4:00.3-2.1.3/input0
H: Handlers=mouse4 event23
B: PROP=1
B: EV=1b
B: KEY=1c01 0 0 0 0 0
B: ABS=1000003
";

    #[test]
    fn classifies_thinkpad_and_external_devices_accurately() {
        let devices = parse_proc_input_devices_with_word_bits(SAMPLE_PROC_DEVICES, 64);
        let by_event: HashMap<&str, (DeviceKind, BusKind)> = devices
            .iter()
            .map(|d| (d.event_path.as_str(), (d.kind, d.bus)))
            .collect();

        assert_eq!(
            by_event["/dev/input/event0"],
            (DeviceKind::Keyboard, BusKind::BuiltIn)
        );
        assert_eq!(
            by_event["/dev/input/event1"],
            (DeviceKind::Other, BusKind::BuiltIn)
        );
        assert_eq!(
            by_event["/dev/input/event3"],
            (DeviceKind::Touchpad, BusKind::BuiltIn)
        );
        assert_eq!(
            by_event["/dev/input/event4"],
            (DeviceKind::TrackPoint, BusKind::BuiltIn)
        );
        assert_eq!(
            by_event["/dev/input/event17"],
            (DeviceKind::Mouse, BusKind::Usb)
        );
        assert_eq!(
            by_event["/dev/input/event19"],
            (DeviceKind::Keyboard, BusKind::Usb)
        );
        assert_eq!(
            by_event["/dev/input/event22"],
            (DeviceKind::Keyboard, BusKind::Virtual)
        );
        assert_eq!(
            by_event["/dev/input/event23"],
            (DeviceKind::Tablet, BusKind::Usb)
        );
    }

    #[test]
    fn select_default_keyboard_prefers_builtin_over_usb_and_virtual() {
        let devices = parse_proc_input_devices_with_word_bits(SAMPLE_PROC_DEVICES, 64);
        let chosen = select_default_keyboard(&devices).unwrap();
        assert_eq!(chosen.event_path, "/dev/input/event0");
        assert_eq!(chosen.name, "AT Translated Set 2 keyboard");

        // Without built-in keyboard, prefers USB over virtual
        let without_builtin: Vec<_> = devices
            .into_iter()
            .filter(|d| d.event_path != "/dev/input/event0")
            .collect();
        let chosen_usb = select_default_keyboard(&without_builtin).unwrap();
        assert_eq!(chosen_usb.event_path, "/dev/input/event19");
    }
}
