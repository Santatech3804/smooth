//! Paired Bluetooth devices, and connecting them.
//!
//! Windows has no public call for "connect". What its own settings do for headphones and speakers is ask the audio
//! driver, and anybody may do that. Keyboards, mice and controllers have nobody to ask: they call the computer when
//! they are switched on. Letting go works for every device but the low-energy ones, whose connection Windows keeps to itself.
use crate::util::take;
use windows::core::*;
use windows::Devices::Bluetooth::*;
use windows::Devices::Enumeration::*;
use windows::Foundation::IReference;
use windows::Win32::Devices::Bluetooth::{BluetoothFindFirstRadio, BluetoothFindNextRadio, BluetoothFindRadioClose, BLUETOOTH_FIND_RADIO_PARAMS};
use windows::Win32::Devices::Properties::DEVPKEY_Device_ContainerId;
use windows::Win32::Foundation::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::KernelStreaming::*;
use windows::Win32::System::Com::StructuredStorage::PropVariantToGUID;
use windows::Win32::System::Com::*;
use windows::Win32::System::IO::DeviceIoControl;

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Bluetooth {
    pub id: String,
    pub name: String,
    pub connected: bool,
    pub battery: Option<u8>,
    /// It plays or records, so the audio driver can connect it.
    pub audio: bool,
    /// Zero for devices that only speak the low-energy kind.
    pub address: u64,
    /// What all parts of one device have in common.
    pub container: GUID,
}

impl Bluetooth {
    /// Can the state it is in be changed from here?
    pub fn can_link(&self) -> bool {
        self.audio || self.connected && self.address != 0
    }
    /// Ask for it to be connected or disconnected. Whether it obeys shows later. Slow.
    pub(crate) fn link(&self, on: bool) -> bool {
        let id = if on { KSPROPERTY_ONESHOT_RECONNECT } else { KSPROPERTY_ONESHOT_DISCONNECT };
        let mut asked = false;
        for (at, d) in filters().unwrap_or_default() {
            if self.owns(&at) {
                asked |= unsafe { d.Activate::<IKsControl>(CLSCTX_ALL, None) }.and_then(|k| press(&k, id.0 as u32)).is_ok();
            }
        }
        // Otherwise remote control of the player, or a keyboard, would hold on to the connection.
        if !on && self.address != 0 {
            asked |= hang_up(self.address);
        }
        asked
    }
    fn owns(&self, f: &Filter) -> bool {
        self.container != GUID::zeroed() && self.container == f.container || self.address != 0 && f.id.contains(&format!("{:012x}", self.address))
    }
}

pub(crate) struct Filter {
    /// Path of the driver's part, in small letters.
    id: String,
    /// The same as Windows wrote it.
    path: String,
    pub container: GUID,
}
impl Filter {
    pub fn bluetooth(&self) -> bool {
        self.id.contains("bth")
    }
}

/// The driver behind a sound device.
pub(crate) fn behind(d: &IMMDevice) -> Result<Filter> {
    unsafe {
        let id = take(d.Activate::<IDeviceTopology>(CLSCTX_ALL, None)?.GetConnector(0)?.GetDeviceIdConnectedTo()?);
        let key = PROPERTYKEY { fmtid: DEVPKEY_Device_ContainerId.fmtid, pid: DEVPKEY_Device_ContainerId.pid };
        let container = d.OpenPropertyStore(STGM_READ).and_then(|p| p.GetValue(&key)).and_then(|v| PropVariantToGUID(&v)).unwrap_or_default();
        Ok(Filter { id: id.to_lowercase(), path: id, container })
    }
}

/// The Bluetooth drivers behind all sound devices, also those that are not connected.
fn filters() -> Result<Vec<(Filter, IMMDevice)>> {
    let mut out: Vec<(Filter, IMMDevice)> = vec![];
    unsafe {
        let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let all = e.EnumAudioEndpoints(eAll, DEVICE_STATE(DEVICE_STATEMASK_ALL))?;
        for i in 0..all.GetCount()? {
            let one = || -> Result<(Filter, IMMDevice)> {
                let f = behind(&all.Item(i)?)?;
                let driver = e.GetDevice(&HSTRING::from(&f.path))?;
                Ok((f, driver))
            };
            // One endpoint that cannot be read says nothing about the others.
            if let Ok(f) = one() {
                // The computer's own sound card is a device as well.
                if f.0.bluetooth() && !out.iter().any(|o| o.0.id == f.0.id) {
                    out.push(f);
                }
            }
        }
    }
    Ok(out)
}

fn press(k: &IKsControl, id: u32) -> Result<()> {
    let p = KSIDENTIFIER { Anonymous: KSIDENTIFIER_0 { Anonymous: KSIDENTIFIER_0_0 { Set: KSPROPSETID_BtAudio, Id: id, Flags: KSPROPERTY_TYPE_GET } } };
    let mut n = 0;
    unsafe { k.KsProperty(&p, size_of::<KSIDENTIFIER>() as u32, std::ptr::null_mut(), 0, &mut n) }
}

/// End the connection to an address, on whichever radio has it.
fn hang_up(address: u64) -> bool {
    /// `IOCTL_BTH_DISCONNECT_DEVICE`; not in the metadata.
    const DISCONNECT: u32 = 0x0041_000c;
    let mut done = false;
    unsafe {
        let mut radio = HANDLE::default();
        let p = BLUETOOTH_FIND_RADIO_PARAMS { dwSize: size_of::<BLUETOOTH_FIND_RADIO_PARAMS>() as u32 };
        let Ok(find) = BluetoothFindFirstRadio(&p, &mut radio) else { return false };
        loop {
            let mut n = 0;
            done |= DeviceIoControl(radio, DISCONNECT, Some(&address as *const u64 as _), 8, None, 0, Some(&mut n), None).is_ok();
            let _ = CloseHandle(radio);
            if BluetoothFindNextRadio(find, &mut radio).is_err() {
                break;
            }
        }
        let _ = BluetoothFindRadioClose(find);
    }
    done
}

/// `aa:bb:cc:dd:ee:ff` as a number.
fn address(s: &str) -> u64 {
    let hex: String = s.chars().filter(|c| *c != ':').collect();
    if hex.len() == 12 {
        u64::from_str_radix(&hex, 16).unwrap_or(0)
    } else {
        0
    }
}

pub(crate) fn paired() -> Vec<Bluetooth> {
    const CONNECTED: &HSTRING = h!("System.Devices.Aep.IsConnected");
    const ADDRESS: &HSTRING = h!("System.Devices.Aep.DeviceAddress");
    const CONTAINER: &HSTRING = h!("System.Devices.Aep.ContainerId");
    const BATTERY: &HSTRING = h!("{104EA319-6EE2-4701-BD47-8DDBF425BBE5} 2");
    let ask = |selector: Result<HSTRING>, classic: bool| -> Result<Vec<Bluetooth>> {
        let props: windows_collections::IIterable<HSTRING> = vec![CONNECTED.clone(), ADDRESS.clone(), CONTAINER.clone()].into();
        let all = DeviceInformation::FindAllAsyncAqsFilterAndAdditionalProperties(&selector?, &props)?.join()?;
        Ok(all
            .into_iter()
            .filter_map(|d| {
                let p = d.Properties().ok()?;
                let get = |k: &HSTRING| p.Lookup(k).ok();
                let connected = get(CONNECTED).and_then(|v| v.cast::<IReference<bool>>().ok()?.Value().ok()).unwrap_or(false);
                let container = get(CONTAINER).and_then(|v| v.cast::<IReference<GUID>>().ok()?.Value().ok()).unwrap_or_default();
                let at = get(ADDRESS).filter(|_| classic).and_then(|v| v.cast::<IReference<HSTRING>>().ok()?.Value().ok()).map_or(0, |s| address(&s.to_string()));
                Some(Bluetooth { id: d.Id().ok()?.to_string(), name: d.Name().ok()?.to_string(), connected, address: at, container, ..Default::default() })
            })
            .collect())
    };
    let mut out = ask(BluetoothDevice::GetDeviceSelectorFromPairingState(true), true).unwrap_or_default();
    for d in ask(BluetoothLEDevice::GetDeviceSelectorFromPairingState(true), false).unwrap_or_default() {
        match out.iter_mut().find(|o| o.name == d.name) {
            Some(o) => o.connected |= d.connected,
            None => out.push(d),
        }
    }
    if !out.is_empty() {
        let sound = filters().unwrap_or_default();
        for d in &mut out {
            d.audio = sound.iter().any(|f| d.owns(&f.0));
        }
    }
    // Battery levels hang on a driver-level device with a similar name.
    if out.iter().any(|d| d.connected) {
        let levels = || -> Result<Vec<(String, u8)>> {
            let props: windows_collections::IIterable<HSTRING> = vec![BATTERY.clone()].into();
            let all = DeviceInformation::FindAllAsyncWithKindAqsFilterAndAdditionalProperties(h!("System.Devices.DeviceInstanceId:~<\"BTH\""), &props, DeviceInformationKind::Device)?.join()?;
            Ok(all
                .into_iter()
                .filter_map(|d| {
                    let v = d.Properties().ok()?.Lookup(BATTERY).ok()?.cast::<IReference<u8>>().ok()?.Value().ok()?;
                    Some((d.Name().ok()?.to_string(), v))
                })
                .collect())
        };
        for (name, v) in levels().unwrap_or_default() {
            if let Some(d) = out.iter_mut().find(|d| d.connected && name.starts_with(&d.name)) {
                d.battery = Some(v.min(100));
            }
        }
    }
    out.retain(|d| !d.name.is_empty());
    out.sort_by_key(|d| (!d.connected, d.name.to_lowercase()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert_eq!(address("00:1a:7d:da:71:13"), 0x001a_7dda_7113);
        assert_eq!((address(""), address("00:1a"), address("zz:1a:7d:da:71:13")), (0, 0, 0));
    }
    #[test]
    fn a_driver_belongs_to_one_device() {
        let d = Bluetooth { address: 0x001a_7dda_7113, container: GUID::from_u128(7), ..Default::default() };
        let f = |id: &str, c| Filter { id: id.into(), path: id.into(), container: GUID::from_u128(c) };
        assert!(d.owns(&f(r"{2}.\\?\bthenum#{0000110b}#7&0&001a7dda7113_c00000000#", 0)));
        assert!(d.owns(&f(r"{2}.\\?\bthhfenum#bthhfpaudio#8&", 7)));
        assert!(!d.owns(&f(r"{2}.\\?\bthhfenum#bthhfpaudio#8&", 8)));
        // Nothing known on either side is no match.
        assert!(!Bluetooth::default().owns(&f(r"{2}.\\?\bthhfenum#", 0)));
    }
    #[test]
    fn what_can_be_done() {
        let d = |audio, connected, address| Bluetooth { audio, connected, address, ..Default::default() }.can_link();
        assert!(d(true, false, 0) && d(true, true, 0) && d(false, true, 5));
        assert!(!d(false, false, 5) && !d(false, true, 0));
    }
}
