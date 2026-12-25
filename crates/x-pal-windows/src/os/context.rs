//! 네트워크와 주변 장치 (specs/09 §4.2).

use windows::Devices::Bluetooth::{BluetoothConnectionStatus, BluetoothDevice, BluetoothLEDevice};
use windows::Devices::Enumeration::{DeviceInformation, DeviceInformationUpdate, DeviceWatcher};
use windows::Foundation::TypedEventHandler;
use windows::Networking::Connectivity::{NetworkInformation, NetworkStatusChangedEventHandler};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Devices::Usb::GUID_DEVINTERFACE_USB_DEVICE;
use windows::Win32::Foundation::{E_ACCESSDENIED, PROPERTYKEY};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, STGM_READ};
use windows::core::{HSTRING, PCWSTR, implement};
use x_pal::network::{Network, NetworkKind};
use x_pal::peripherals::{PeripheralKind, Peripherals};
use x_pal::{Capability, Listener, PalError, PalResult, Permission, Remedy};

use super::{com, hub, os_err, power};
use crate::values::vid_pid;

pub struct WinNetwork;

impl Network for WinNetwork {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn kind(&self) -> PalResult<NetworkKind> {
        com();
        // 인터넷 연결이 없으면 오류나 빈 값이 온다.
        let Ok(p) = NetworkInformation::GetInternetConnectionProfile() else { return Ok(NetworkKind::None) };
        if p.IsWlanConnectionProfile().unwrap_or(false) {
            return Ok(NetworkKind::Wifi);
        }
        // IANA 6번이 이더넷이다.
        let t = p.NetworkAdapter().and_then(|a| a.IanaInterfaceType()).map_err(os_err("NetworkAdapter"))?;
        Ok(if t == 6 { NetworkKind::Ethernet } else { NetworkKind::Other })
    }

    fn ssid(&self) -> PalResult<Option<String>> {
        com();
        let Ok(p) = NetworkInformation::GetInternetConnectionProfile() else { return Ok(None) };
        if !p.IsWlanConnectionProfile().unwrap_or(false) {
            return Ok(None);
        }
        match p.WlanConnectionProfileDetails().and_then(|d| d.GetConnectedSsid()) {
            Ok(s) => Ok(Some(s.to_string()).filter(|s| !s.is_empty())),
            // Windows 11 24H2부터 위치 접근이 꺼져 있으면 거부된다.
            Err(e) if e.code() == E_ACCESSDENIED => Err(PalError::Blocked {
                reason: x_i18n::LocalizedText::new("pal.win.ssid_location"),
                remedy: Remedy::GrantPermission(Permission::Location),
            }),
            Err(e) => Err(os_err("GetConnectedSsid")(e)),
        }
    }

    fn watch(&self, listener: Listener<()>) {
        com();
        let h = NetworkStatusChangedEventHandler::new(move |_| {
            listener(());
            Ok(())
        });
        if let Err(e) = NetworkInformation::NetworkStatusChanged(&h) {
            tracing::warn!(code = e.code().0, "네트워크 변화를 구독하지 못함");
        }
    }
}

// ───────────────────────────── 주변 장치 ─────────────────────────────

/// 기본 출력 장치. 부르기 전에 이 스레드에서 COM을 초기화해야 한다.
pub fn default_output() -> windows::core::Result<IMMDevice> {
    // SAFETY: 호출자가 COM을 초기화했다.
    unsafe {
        let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        e.GetDefaultAudioEndpoint(eRender, eMultimedia)
    }
}

/// 기본 출력 장치가 바뀔 때만 알린다.
#[implement(IMMNotificationClient)]
struct AudioEvents(Listener<()>);

impl IMMNotificationClient_Impl for AudioEvents_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnDeviceAdded(&self, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnDeviceRemoved(&self, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _: &PCWSTR) -> windows::core::Result<()> {
        if flow == eRender && role == eMultimedia {
            (self.0)(());
        }
        Ok(())
    }
    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> windows::core::Result<()> {
        Ok(())
    }
}

/// 연결된 장치를 고르는 질의: 클래식과 저전력.
fn bluetooth_selectors() -> windows::core::Result<[HSTRING; 2]> {
    let on = BluetoothConnectionStatus::Connected;
    Ok([
        BluetoothDevice::GetDeviceSelectorFromConnectionStatus(on)?,
        BluetoothLEDevice::GetDeviceSelectorFromConnectionStatus(on)?,
    ])
}

/// 처음 훑는 동안의 추가 알림은 "바뀜"이 아니므로 훑기가 끝난 뒤부터 알린다.
fn watch_bluetooth(selector: &HSTRING, f: std::sync::Arc<Listener<()>>) -> windows::core::Result<DeviceWatcher> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let w = DeviceInformation::CreateWatcherAqsFilter(selector)?;
    let ready = std::sync::Arc::new(AtomicBool::new(false));
    let (r, g) = (ready.clone(), f.clone());
    w.Added(&TypedEventHandler::<DeviceWatcher, DeviceInformation>::new(move |_, _| {
        if r.load(Ordering::Acquire) {
            g(());
        }
        Ok(())
    }))?;
    w.Removed(&TypedEventHandler::<DeviceWatcher, DeviceInformationUpdate>::new(move |_, _| {
        f(());
        Ok(())
    }))?;
    w.EnumerationCompleted(&TypedEventHandler::new(move |_, _| {
        ready.store(true, Ordering::Release);
        Ok(())
    }))?;
    w.Start()?;
    Ok(w)
}

pub struct WinPeripherals;

impl Peripherals for WinPeripherals {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn usb(&self) -> PalResult<Vec<(u16, u16)>> {
        Ok(power::interfaces(&GUID_DEVINTERFACE_USB_DEVICE).iter().filter_map(|p| vid_pid(p)).collect())
    }

    fn bluetooth(&self) -> PalResult<Vec<String>> {
        com();
        let e = os_err("Bluetooth");
        let mut out = Vec::new();
        for s in bluetooth_selectors().map_err(&e)? {
            let list = DeviceInformation::FindAllAsyncAqsFilter(&s).and_then(|o| o.join()).map_err(&e)?;
            out.extend(list.into_iter().filter_map(|d| Some(d.Name().ok()?.to_string())).filter(|n| !n.is_empty()));
        }
        // 두 방식으로 함께 연결된 장치는 두 번 나온다.
        out.sort();
        out.dedup();
        Ok(out)
    }

    fn audio_output(&self) -> PalResult<Option<String>> {
        com();
        // 출력 장치가 없으면 찾지 못했다는 오류다.
        let Ok(d) = default_output() else { return Ok(None) };
        // SAFETY: 살아 있는 COM 객체. 값은 PROPVARIANT가 스스로 푼다.
        let v = unsafe { d.OpenPropertyStore(STGM_READ).and_then(|s| s.GetValue(&PKEY_Device_FriendlyName)) }
            .map_err(os_err("IPropertyStore"))?;
        Ok(Some(v.to_string()).filter(|s| !s.is_empty()))
    }

    fn watch(&self, kind: PeripheralKind, listener: Listener<()>) {
        let r = match kind {
            PeripheralKind::Usb => {
                hub::subscribe(move |e| {
                    if e == hub::Event::Usb {
                        listener(());
                    }
                });
                Ok(())
            }
            PeripheralKind::Bluetooth => {
                com();
                let f = std::sync::Arc::new(listener);
                bluetooth_selectors().and_then(|s| {
                    for s in &s {
                        // 감시는 프로세스 수명 동안 산다.
                        std::mem::forget(watch_bluetooth(s, f.clone())?);
                    }
                    Ok(())
                })
            }
            PeripheralKind::AudioOutput => watch_audio(listener),
        };
        if let Err(e) = r {
            tracing::warn!(code = e.code().0, ?kind, "주변 장치 변화를 구독하지 못함");
        }
    }
}

fn watch_audio(listener: Listener<()>) -> windows::core::Result<()> {
    com();
    let c: IMMNotificationClient = AudioEvents(listener).into();
    // SAFETY: 열거자와 콜백 객체를 프로세스 수명 동안 살려 둔다.
    unsafe {
        let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        e.RegisterEndpointNotificationCallback(&c)?;
        std::mem::forget((e, c));
    }
    Ok(())
}
