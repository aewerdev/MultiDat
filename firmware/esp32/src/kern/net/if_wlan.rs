//! Драйвер WLAN (`net80211` + `if_wlan` в миниатюре) поверх esp-radio.
//!
//! Контроллер Wi-Fi живёт только в потоке `netisr` (см. `net/mod.rs`): там
//! выполняются и управляющие команды (scan/connect/disconnect), и приём/
//! передача кадров для smoltcp. Асинхронные функции esp-radio исполняются
//! простейшим `block_on`: опрос future, между опросами — сон на канале
//! `netisr`, который будит waker драйвера.

use mdat_lang::tr;
use super::CHAN_NETISR;
use crate::kern::{kern_synch, with_kernel};
use alloc::string::String;
use alloc::vec::Vec;
use core::future::Future;
use core::pin::pin;
use core::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};
use embassy_net_driver::Driver;
use esp_radio::wifi::ap::AccessPointInfo;
use esp_radio::wifi::{self, AuthenticationMethod, Config, Interface, WifiController};
use smoltcp::phy::{self, Device, DeviceCapabilities, Medium};
use smoltcp::time::Instant;

// ---------------------------------------------------------------- waker

unsafe fn w_clone(_: *const ()) -> RawWaker {
    RawWaker::new(core::ptr::null(), &VTABLE)
}
unsafe fn w_wake(_: *const ()) {
    with_kernel(|k| k.wakeup(CHAN_NETISR));
}
unsafe fn w_drop(_: *const ()) {}
static VTABLE: RawWakerVTable = RawWakerVTable::new(w_clone, w_wake, w_wake, w_drop);

pub fn waker() -> Waker {
    // SAFETY: vtable не использует указатель данных.
    unsafe { Waker::from_raw(RawWaker::new(core::ptr::null(), &VTABLE)) }
}

/// Выполнить future до конца с таймаутом (мс). None — таймаут.
pub fn block_on<F: Future>(f: F, timeout_ms: u32) -> Option<F::Output> {
    let w = waker();
    let mut cx = Context::from_waker(&w);
    let mut f = pin!(f);
    let t0 = with_kernel(|k| k.uptime_ms());
    loop {
        if let Poll::Ready(r) = f.as_mut().poll(&mut cx) {
            return Some(r);
        }
        if with_kernel(|k| k.uptime_ms()) - t0 > timeout_ms as u64 {
            return None;
        }
        kern_synch::tsleep(CHAN_NETISR, "wlanio", false, 2);
    }
}

// ---------------------------------------------------------------- состояние

pub struct Wlan {
    pub ctl: WifiController<'static>,
    pub sta: Interface<'static>,
    pub mac: [u8; 6],
}

pub fn attach(dev: esp_hal::peripherals::WIFI<'static>) -> Result<Wlan, String> {
    let cfg = wifi::ControllerConfig::default()
        .with_static_rx_buf_num(4)
        .with_dynamic_rx_buf_num(8)
        .with_dynamic_tx_buf_num(8)
        .with_rx_queue_size(4)
        .with_tx_queue_size(3);
    let (ctl, ifs) = wifi::new(dev, cfg).map_err(|e| alloc::format!("{:?}", e))?;
    let sta = ifs.station;
    let mac = sta.mac_address();
    Ok(Wlan { ctl, sta, mac })
}

pub struct ScanEnt {
    pub ssid: String,
    pub rssi: i8,
    pub channel: u8,
    pub auth: &'static str,
}

pub fn auth_str(a: Option<AuthenticationMethod>) -> &'static str {
    match a {
        None | Some(AuthenticationMethod::None) => "open",
        Some(AuthenticationMethod::Wep) => "WEP",
        Some(AuthenticationMethod::Wpa) => "WPA",
        Some(AuthenticationMethod::Wpa2Personal) => "WPA2",
        Some(AuthenticationMethod::WpaWpa2Personal) => "WPA/WPA2",
        Some(AuthenticationMethod::Wpa2Enterprise) => "WPA2-EAP",
        Some(AuthenticationMethod::Wpa3Personal) => "WPA3",
        Some(AuthenticationMethod::Wpa2Wpa3Personal) => "WPA2/WPA3",
        Some(_) => "?",
    }
}

impl Wlan {
    pub fn scan(&mut self) -> Result<Vec<ScanEnt>, String> {
        let cfg = wifi::scan::ScanConfig::default();
        let r = block_on(self.ctl.scan_async(&cfg), 15_000).ok_or_else(|| String::from(tr!("scan timed out", "таймаут сканирования")))?;
        let list: Vec<AccessPointInfo> = r.map_err(|e| alloc::format!("{:?}", e))?;
        let mut out: Vec<ScanEnt> = list
            .into_iter()
            .map(|ap| ScanEnt {
                ssid: String::from(ap.ssid.as_str()),
                rssi: ap.signal_strength,
                channel: ap.channel,
                auth: auth_str(ap.auth_method),
            })
            .collect();
        out.sort_by(|a, b| b.rssi.cmp(&a.rssi));
        Ok(out)
    }

    pub fn connect(&mut self, ssid: &str, pwd: &str) -> Result<(), String> {
        let auth = if pwd.is_empty() { AuthenticationMethod::None } else { AuthenticationMethod::Wpa2Personal };
        let sta = wifi::sta::StationConfig::default()
            .with_ssid(ssid)
            .with_password(String::from(pwd))
            .with_auth_method(auth);
        self.ctl.set_config(&Config::Station(sta)).map_err(|e| alloc::format!("{:?}", e))?;
        match block_on(self.ctl.connect_async(), 20_000) {
            None => Err(String::from(tr!("connection timed out", "таймаут подключения"))),
            Some(Ok(_)) => Ok(()),
            Some(Err(wifi::WifiError::Disconnected(d))) => Err(tr!(alloc::format, "access point rejected connection: {:?}", "отказ точки доступа: {:?}", d.reason)),
            Some(Err(e)) => Err(alloc::format!("{:?}", e)),
        }
    }

    pub fn disconnect(&mut self) -> Result<(), String> {
        match block_on(self.ctl.disconnect_async(), 5_000) {
            None => Err(String::from(tr!("timed out", "таймаут"))),
            Some(Ok(_)) => Ok(()),
            Some(Err(e)) => Err(alloc::format!("{:?}", e)),
        }
    }

    pub fn connected(&self) -> bool {
        self.ctl.is_connected()
    }

    /// (SSID, RSSI, канал) текущей точки доступа.
    pub fn link(&self) -> Option<(String, i32, u8)> {
        let ap = self.ctl.ap_info().ok()?;
        Some((String::from(ap.ssid.as_str()), ap.signal_strength as i32, ap.channel))
    }
}

// ---------------------------------------------------------------- smoltcp

/// Устройство smoltcp поверх станции Wi-Fi.
pub struct WlanDev<'a> {
    pub sta: &'a mut Interface<'static>,
}

pub struct Rx<T>(T);
pub struct Tx<T>(T);

impl<'a> Device for WlanDev<'a> {
    type RxToken<'b>
        = Rx<<Interface<'static> as Driver>::RxToken<'b>>
    where
        Self: 'b;
    type TxToken<'b>
        = Tx<<Interface<'static> as Driver>::TxToken<'b>>
    where
        Self: 'b;

    fn receive(&mut self, _ts: Instant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let w = waker();
        let mut cx = Context::from_waker(&w);
        Driver::receive(self.sta, &mut cx).map(|(r, t)| (Rx(r), Tx(t)))
    }

    fn transmit(&mut self, _ts: Instant) -> Option<Self::TxToken<'_>> {
        let w = waker();
        let mut cx = Context::from_waker(&w);
        Driver::transmit(self.sta, &mut cx).map(Tx)
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut c = DeviceCapabilities::default();
        c.medium = Medium::Ethernet;
        // Буфер передачи esp-radio — `wifi_mtu` (1492 по умолчанию) на весь
        // кадр Ethernet; больше — паника в драйвере.
        c.max_transmission_unit = 1492;
        c.max_burst_size = Some(1);
        c
    }
}

impl<T: embassy_net_driver::RxToken> phy::RxToken for Rx<T> {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        self.0.consume(|b| f(b))
    }
}

impl<T: embassy_net_driver::TxToken> phy::TxToken for Tx<T> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        self.0.consume(len, f)
    }
}
