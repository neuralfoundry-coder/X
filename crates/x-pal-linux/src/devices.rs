//! 입력 장치 목록 (FR-INP-003). `/proc/bus/input/devices`는 권한 없이 읽힌다.

use std::time::Duration;

use x_pal::*;

use crate::util::{Roots, read, watch_dirs};

pub struct LinuxDevices {
    roots: Roots,
}

impl LinuxDevices {
    pub fn new(roots: Roots) -> Self {
        Self { roots }
    }
}

const KEY_A: usize = 30;
const REL_X: usize = 0;
const ABS_X: usize = 0;

/// 커널의 비트맵 표기. 가장 높은 낱말이 먼저 온다.
fn bit(map: &str, n: usize) -> bool {
    let word = usize::BITS as usize;
    map.split_whitespace()
        .rev()
        .nth(n / word)
        .and_then(|w| u64::from_str_radix(w, 16).ok())
        .is_some_and(|w| w >> (n % word) & 1 == 1)
}

/// 장치 목록과 이벤트 노드. 마우스와 키보드가 아닌 것(전원 단추, 스피커)은 뺀다.
pub fn parse(text: &str) -> Vec<(InputDevice, Option<String>)> {
    text.split("\n\n").filter_map(parse_one).collect()
}

fn parse_one(block: &str) -> Option<(InputDevice, Option<String>)> {
    let line = |p: &str| block.lines().find_map(|l| l.strip_prefix(p)).map(str::trim);
    let map = |k: &str| line(&format!("B: {k}=")).unwrap_or("");
    let ids = line("I: ")?;
    let id =
        |k: &str| ids.split_whitespace().find_map(|w| w.strip_prefix(k)).and_then(|v| u16::from_str_radix(v, 16).ok());
    let (bus, vendor, product) = (id("Bus=")?, id("Vendor=")?, id("Product=")?);
    let name = line("N: Name=")?.trim_matches('"').to_string();
    if name == x_ipc::inputd::VIRTUAL_NAME {
        return None;
    }
    let handlers = line("H: Handlers=").unwrap_or("");
    let lower = name.to_lowercase();
    let class = if bit(map("KEY"), KEY_A) {
        DeviceClass::Keyboard
    } else if handlers.split(' ').any(|h| h.starts_with("mouse")) {
        if lower.contains("trackball") {
            DeviceClass::Trackball
        } else if bit(map("ABS"), ABS_X) && !bit(map("REL"), REL_X) {
            DeviceClass::Trackpad
        } else {
            DeviceClass::Mouse
        }
    } else {
        return None;
    };
    let phys = line("P: Phys=").unwrap_or("");
    let node = handlers.split(' ').find(|h| h.starts_with("event")).map(String::from);
    let d = InputDevice {
        id: x_ipc::inputd::device_id(vendor, product, phys),
        class,
        vendor_id: Some(vendor),
        product_id: Some(product),
        name,
        // i8042, I2C, 호스트 버스에 붙은 것은 떼어 낼 수 없다.
        builtin: matches!(bus, 0x11 | 0x18 | 0x19),
        serial: line("U: Uniq=").filter(|s| !s.is_empty()).map(String::from),
    };
    Some((d, node))
}

impl Devices for LinuxDevices {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn list(&self) -> PalResult<Vec<InputDevice>> {
        let text =
            read(self.roots.proc.join("bus/input/devices")).ok_or(PalError::unsupported("pal.linux.no_input_list"))?;
        Ok(parse(&text).into_iter().map(|d| d.0).collect())
    }

    fn watch(&self, listener: Listener<()>) {
        watch_dirs(vec![self.roots.dev.join("input")], false, Duration::from_millis(300), move || listener(()));
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub const SAMPLE: &str = r#"I: Bus=0003 Vendor=046d Product=c08b Version=0111
N: Name="Logitech G502"
P: Phys=usb-0000:00:14.0-1/input0
S: Sysfs=/devices/x
U: Uniq=0F72
H: Handlers=mouse0 event3
B: PROP=0
B: EV=17
B: KEY=ffff0000 0 0 0 0
B: REL=1943
B: MSC=10

I: Bus=0011 Vendor=0001 Product=0001 Version=ab41
N: Name="AT Translated Set 2 keyboard"
P: Phys=isa0060/serio0/input0
S: Sysfs=/devices/y
U: Uniq=
H: Handlers=sysrq kbd event2 leds
B: PROP=0
B: EV=120013
B: KEY=402000000 3803078f800d001 feffffdfffefffff fffffffffffffffe

I: Bus=0018 Vendor=04f3 Product=311c Version=0100
N: Name="ELAN Touchpad"
P: Phys=i2c-ELAN
S: Sysfs=/devices/z
U: Uniq=
H: Handlers=mouse1 event5
B: PROP=5
B: EV=b
B: KEY=e520 10000 0 0 0 0
B: ABS=2e0800000000003

I: Bus=0019 Vendor=0000 Product=0001 Version=0000
N: Name="Power Button"
P: Phys=PNP0C0C/button/input0
S: Sysfs=/devices/w
U: Uniq=
H: Handlers=kbd event0
B: PROP=0
B: EV=3
B: KEY=10000000000000 0
"#;

    #[test]
    fn fr_inp_003_lists_pointing_devices_and_keyboards() {
        let d = parse(SAMPLE);
        let got: Vec<_> = d.iter().map(|(d, n)| (d.class, d.builtin, n.as_deref())).collect();
        assert_eq!(
            got,
            [
                (DeviceClass::Mouse, false, Some("event3")),
                (DeviceClass::Keyboard, true, Some("event2")),
                (DeviceClass::Trackpad, true, Some("event5")),
            ]
        );
        assert_eq!(d[0].0.key(), "046d:c08b:0F72");
        // 꽂는 자리가 다른 같은 제품은 식별자가 다르다.
        assert_ne!(d[0].0.id, x_ipc::inputd::device_id(0x046d, 0xc08b, "usb-0000:00:14.0-2/input0"));
    }
}
