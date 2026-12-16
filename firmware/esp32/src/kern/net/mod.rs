//! Сеть: поток `netisr`, стек TCP/IP (smoltcp) и таблица сокетов ядра.
//!
//! Устройство как в BSD: один поток ядра (`netisr`) владеет интерфейсом
//! и периодически «прокручивает» стек (`ip_input`/`tcp_output` здесь —
//! это `iface.poll`). Процессы работают с сокетами через функции `so_*`:
//! они берут спящую блокировку сети (`net_lock`), трогают сокет smoltcp и
//! засыпают на канале `CHAN_NET`, который netisr будит после каждого прохода.
//!
//! Управление Wi-Fi (скан, подключение) — тоже в netisr: команды приходят
//! через почтовый ящик, потому что драйверу радио нужен большой стек.

use mdat_lang::tr;
pub mod if_wlan;
mod sntp;

use crate::kern::kern_synch::{tsleep, tsleep_unless};
use crate::kern::param::*;
use crate::kern::with_kernel;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use critical_section::Mutex;
use if_wlan::{ScanEnt, Wlan, WlanDev};
use mdat_abi::errno::*;
use smoltcp::iface::{Config as IfConfig, Interface, SocketHandle, SocketSet, SocketStorage};
use smoltcp::socket::{dhcpv4, dns, icmp, tcp};
use smoltcp::time::{Duration, Instant};
use smoltcp::wire::{EthernetAddress, HardwareAddress, IpAddress, IpCidr, IpEndpoint, Ipv4Address};

/// Каналы сна.
pub const CHAN_NET: usize = 0x2000;
pub const CHAN_NETISR: usize = 0x2001;
const CHAN_NETLOCK: usize = 0x2002;
const CHAN_NETREQ: usize = 0x2003;

pub const NSOCK: usize = 8;
const TCP_RX: usize = 1536;
const TCP_TX: usize = 1536;
const NETISR_STACK: usize = 10 * 1024;

// ---------------------------------------------------------------- блокировка

static LOCKED: AtomicBool = AtomicBool::new(false);

/// Спящая блокировка сети (`lockmgr` в миниатюре). Только из контекста процесса.
pub struct NetGuard;

pub fn net_lock() -> NetGuard {
    loop {
        if LOCKED.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_ok() {
            return NetGuard;
        }
        tsleep_unless(CHAN_NETLOCK, "netlck", false, 2, |_| !LOCKED.load(Ordering::Relaxed));
    }
}

impl Drop for NetGuard {
    fn drop(&mut self) {
        LOCKED.store(false, Ordering::Release);
        with_kernel(|k| k.wakeup(CHAN_NETLOCK));
    }
}

// ---------------------------------------------------------------- состояние

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Слушающий сокет на порту.
    Listen(u16),
    /// Принятое соединение, ждёт accept() слушателя с этим номером.
    Pending(u8),
    /// Обычное соединение.
    Conn,
    Closing(u64),
}

#[derive(Clone, Copy)]
struct Sock {
    h: SocketHandle,
    kind: Kind,
    owner: u16,
}

pub struct Net {
    wlan: Wlan,
    iface: Interface,
    sockets: SocketSet<'static>,
    dhcp: SocketHandle,
    dns: SocketHandle,
    icmp: SocketHandle,
    tab: [Option<Sock>; NSOCK],
    pub ip: Option<(Ipv4Address, u8)>,
    pub gw: Option<Ipv4Address>,
    pub dns_servers: Vec<Ipv4Address>,
    link_up: bool,
}

/// Состояние сети — только под `net_lock`.
static mut NET: Option<Net> = None;

fn net() -> Option<&'static mut Net> {
    // SAFETY: вызывается только под net_lock.
    unsafe { (*(&raw mut NET)).as_mut() }
}

/// Сводка для `wli`/`fastfetch` — доступна без блокировки.
#[derive(Clone, Default)]
pub struct Status {
    pub radio: bool,
    pub connected: bool,
    pub ssid: String,
    pub rssi: i32,
    pub channel: u8,
    pub ip: Option<([u8; 4], u8)>,
    pub gw: Option<[u8; 4]>,
    pub dns: Option<[u8; 4]>,
    pub mac: [u8; 6],
}

static STATUS: Mutex<RefCell<Option<Status>>> = Mutex::new(RefCell::new(None));

pub fn status() -> Status {
    critical_section::with(|cs| STATUS.borrow_ref(cs).clone()).unwrap_or_default()
}

fn set_status(f: impl FnOnce(&mut Status)) {
    critical_section::with(|cs| {
        let mut s = STATUS.borrow_ref_mut(cs);
        f(s.get_or_insert_with(Status::default))
    });
}

// ---------------------------------------------------------------- команды netisr

pub enum Req {
    On,
    Scan,
    Connect(String, String),
    Disconnect,
}

pub enum Resp {
    Ok,
    Scan(Vec<ScanEnt>),
    Err(String),
}

struct Mailbox {
    req: Option<Req>,
    resp: Option<Resp>,
    busy: bool,
}

static MBOX: Mutex<RefCell<Mailbox>> = Mutex::new(RefCell::new(Mailbox { req: None, resp: None, busy: false }));
static WIFI_DEV: Mutex<RefCell<Option<esp_hal::peripherals::WIFI<'static>>>> = Mutex::new(RefCell::new(None));
static NETISR_PID: AtomicU32 = AtomicU32::new(0);

/// Отдать периферию Wi-Fi сетевой подсистеме (при загрузке) и запустить netisr.
pub fn net_attach(dev: esp_hal::peripherals::WIFI<'static>) {
    critical_section::with(|cs| *WIFI_DEV.borrow_ref_mut(cs) = Some(dev));
    let r = with_kernel(|k| {
        let idx = k.kthread_create("netisr", netisr_main as usize, 0, 2, NETISR_STACK)?;
        Ok::<_, i32>(k.procs[idx].pid)
    });
    match r {
        Ok(pid) => NETISR_PID.store(pid as u32, Ordering::Relaxed),
        Err(e) => tr!(crate::kprintf, "net: failed to start netisr: errno {}\n", "net: не удалось запустить netisr: errno {}\n", e),
    }
}

/// Выполнить команду в netisr и дождаться ответа (^C — EINTR).
pub fn request(r: Req) -> Result<Resp, i32> {
    loop {
        let ok = critical_section::with(|cs| {
            let mut m = MBOX.borrow_ref_mut(cs);
            if m.busy {
                return false;
            }
            m.busy = true;
            m.req = Some(r);
            m.resp = None;
            true
        });
        if ok {
            break;
        }
        // Чужая команда ещё выполняется.
        if tsleep(CHAN_NETREQ, "netreq", true, HZ) == EINTR {
            return Err(EINTR);
        }
        return Err(EBUSY);
    }
    with_kernel(|k| k.wakeup(CHAN_NETISR));
    loop {
        if let Some(resp) = critical_section::with(|cs| {
            let mut m = MBOX.borrow_ref_mut(cs);
            let r = m.resp.take();
            if r.is_some() {
                m.busy = false;
            }
            r
        }) {
            with_kernel(|k| k.wakeup(CHAN_NETREQ));
            return Ok(resp);
        }
        // Сигнал не отменяет уже начатую команду — ждём её конца.
        tsleep(CHAN_NETREQ, "netreq", false, HZ / 2);
    }
}

fn take_req() -> Option<Req> {
    critical_section::with(|cs| MBOX.borrow_ref_mut(cs).req.take())
}

fn put_resp(r: Resp) {
    critical_section::with(|cs| MBOX.borrow_ref_mut(cs).resp = Some(r));
    with_kernel(|k| k.wakeup(CHAN_NETREQ));
}

fn now() -> Instant {
    Instant::from_micros(crate::kern::kern_kthread::now_us() as i64)
}

fn radio_on() -> Result<(), String> {
    if net().is_some() {
        return Ok(());
    }
    let dev = critical_section::with(|cs| WIFI_DEV.borrow_ref_mut(cs).take()).ok_or_else(|| String::from(tr!("device unavailable", "нет устройства")))?;
    let free0 = esp_alloc::HEAP.free();
    let mut wlan = if_wlan::attach(dev)?;
    let mac = wlan.mac;
    let mut cfg = IfConfig::new(HardwareAddress::Ethernet(EthernetAddress(mac)));
    cfg.random_seed = esp_hal::rng::Rng::new().random() as u64;
    let iface = {
        let mut d = WlanDev { sta: &mut wlan.sta };
        Interface::new(cfg, &mut d, now())
    };
    let storage: &'static mut [SocketStorage<'static>] = Vec::leak((0..NSOCK + 4).map(|_| SocketStorage::EMPTY).collect());
    let mut sockets = SocketSet::new(storage);
    let dhcp = sockets.add(dhcpv4::Socket::new());
    let dns_q: &'static mut [Option<dns::DnsQuery>] = Vec::leak((0..1).map(|_| None).collect());
    let dns = sockets.add(dns::Socket::new(&[], dns_q));
    let icmp_rx = icmp::PacketBuffer::new(vec![icmp::PacketMetadata::EMPTY; 2], vec![0u8; 256]);
    let icmp_tx = icmp::PacketBuffer::new(vec![icmp::PacketMetadata::EMPTY; 2], vec![0u8; 256]);
    let icmp = sockets.add(icmp::Socket::new(icmp_rx, icmp_tx));
    let n = Net { wlan, iface, sockets, dhcp, dns, icmp, tab: [None; NSOCK], ip: None, gw: None, dns_servers: Vec::new(), link_up: false };
    // SAFETY: под net_lock (вызывающий — netisr).
    unsafe { *(&raw mut NET) = Some(n) };
    set_status(|s| {
        s.radio = true;
        s.mac = mac;
    });
    tr!(crate::kprintf,
        "wlan0: radio on, MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, {} B of kmem used\n",
        "wlan0: радио включено, MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, kmem занято {} Б\n",
        mac[0],
        mac[1],
        mac[2],
        mac[3],
        mac[4],
        mac[5],
        free0.saturating_sub(esp_alloc::HEAP.free())
    );
    Ok(())
}

fn handle(req: Req) -> Resp {
    let r = (|| -> Result<Resp, String> {
        {
            let _g = net_lock();
            radio_on()?;
        }
        match req {
            Req::On => Ok(Resp::Ok),
            Req::Scan => {
                let _g = net_lock();
                Ok(Resp::Scan(net().unwrap().wlan.scan()?))
            }
            Req::Connect(ssid, pwd) => {
                let _g = net_lock();
                let n = net().unwrap();
                if n.wlan.connected() {
                    let _ = n.wlan.disconnect();
                    link_down(n);
                }
                n.wlan.connect(&ssid, &pwd)?;
                tr!(crate::kprintf, "wlan0: connected to '{}'\n", "wlan0: подключено к «{}»\n", ssid);
                set_status(|s| {
                    s.connected = true;
                    s.ssid = ssid.clone();
                });
                Ok(Resp::Ok)
            }
            Req::Disconnect => {
                let _g = net_lock();
                let n = net().unwrap();
                n.wlan.disconnect()?;
                link_down(n);
                Ok(Resp::Ok)
            }
        }
    })();
    r.unwrap_or_else(Resp::Err)
}

fn link_down(n: &mut Net) {
    n.link_up = false;
    n.iface.update_ip_addrs(|a| a.clear());
    n.iface.routes_mut().remove_default_ipv4_route();
    n.ip = None;
    n.gw = None;
    n.sockets.get_mut::<dhcpv4::Socket>(n.dhcp).reset();
    for i in 0..NSOCK {
        if let Some(e) = n.tab[i] {
            let s = n.sockets.get_mut::<tcp::Socket>(e.h);
            s.abort();
            if let Kind::Listen(port) = e.kind {
                let _ = s.listen(port);
            }
        }
    }
    set_status(|s| {
        s.connected = false;
        s.ip = None;
        s.gw = None;
        s.dns = None;
    });
}

extern "C" fn netisr_main(_: *mut core::ffi::c_void) {
    let mut tick: u32 = 0;
    // После потери связи повторяем попытку, но уважаем ручное отключение.
    let mut auto = true;
    let mut retry = 0;
    loop {
        if let Some(req) = take_req() {
            match &req {
                Req::Disconnect => auto = false,
                Req::Connect(..) => auto = true,
                _ => {}
            }
            let r = handle(req);
            put_resp(r);
            continue;
        }
        let ms = with_kernel(|k| k.uptime_ms());
        if auto && ms >= retry && !critical_section::with(|cs| STATUS.borrow_ref(cs).as_ref().is_some_and(|s| s.connected)) {
            if let Some(ssid) = crate::kern::kern_environment::getenv("wifi.ssid") {
                let psk = crate::kern::kern_environment::getenv("wifi.psk").unwrap_or_default();
                if let Resp::Err(e) = handle(Req::Connect(ssid, psk)) {
                    crate::kprintf!("wlan0: {}\n", e);
                }
                retry = with_kernel(|k| k.uptime_ms()) + 15_000;
            } else {
                auto = false;
            }
        }
        let delay_ticks = {
            let _g = net_lock();
            match net() {
                None => 0,
                Some(n) => {
                    netisr_poll(n, tick);
                    let d = n.iface.poll_delay(now(), &n.sockets).unwrap_or(Duration::from_millis(100));
                    let ms = d.total_millis().min(100) as u32;
                    (ms * HZ / 1000).max(1)
                }
            }
        };
        with_kernel(|k| k.wakeup(CHAN_NET));
        tick = tick.wrapping_add(1);
        tsleep(CHAN_NETISR, "netisr", false, delay_ticks);
    }
}

fn netisr_poll(n: &mut Net, tick: u32) {
    // Связь: Wi-Fi подключён → DHCP.
    let up = n.wlan.connected();
    if up != n.link_up {
        if up {
            n.link_up = true;
        } else {
            tr!(crate::kprintf, "wlan0: connection lost\n", "wlan0: связь потеряна\n");
            link_down(n);
        }
    }
    if tick % 16 == 0 && up {
        if let Some((_, rssi, ch)) = n.wlan.link() {
            set_status(|s| {
                s.rssi = rssi;
                s.channel = ch;
            });
        }
    }
    {
        let mut d = WlanDev { sta: &mut n.wlan.sta };
        n.iface.poll(now(), &mut d, &mut n.sockets);
    }
    dhcp_poll(n);
    accept_poll(n);
    reap_orphans(n);
    gc_closing(n);
}

struct Cfg {
    address: smoltcp::wire::Ipv4Cidr,
    router: Option<Ipv4Address>,
    dns_servers: Vec<Ipv4Address>,
}

fn dhcp_poll(n: &mut Net) {
    let ev = n.sockets.get_mut::<dhcpv4::Socket>(n.dhcp).poll().map(|e| match e {
        dhcpv4::Event::Configured(c) => Some((c.address, c.router, c.dns_servers.iter().copied().collect::<Vec<_>>())),
        dhcpv4::Event::Deconfigured => None,
    });
    match ev.map(|e| e.map(|(address, router, dns_servers)| Cfg { address, router, dns_servers })) {
        None => {}
        Some(Some(c)) => {
            n.iface.update_ip_addrs(|a| {
                a.clear();
                let _ = a.push(IpCidr::Ipv4(c.address));
            });
            if let Some(gw) = c.router {
                let _ = n.iface.routes_mut().add_default_ipv4_route(gw);
            }
            n.ip = Some((c.address.address(), c.address.prefix_len()));
            n.gw = c.router;
            n.dns_servers = c.dns_servers.clone();
            let servers: Vec<IpAddress> = n.dns_servers.iter().map(|a| IpAddress::Ipv4(*a)).collect();
            n.sockets.get_mut::<dns::Socket>(n.dns).update_servers(&servers);
            let a = c.address.address().octets();
            crate::kprintf!("wlan0: DHCP {}.{}.{}.{}/{}\n", a[0], a[1], a[2], a[3], c.address.prefix_len());
            let gw = c.router.map(|g| g.octets());
            let dns = n.dns_servers.first().map(|d| d.octets());
            set_status(|s| {
                s.ip = Some((a, c.address.prefix_len()));
                s.gw = gw;
                s.dns = dns;
            });
            super::sshd::start();
            // Время суток — отдельным потоком (он ждёт сеть, а сеть — это мы).
            if crate::kern::kern_time::time_secs().is_none() {
                let _ = with_kernel(|k| k.kthread_create("ntpdate", sntp::ntpdate_main as usize, 0, 6, 4096));
            }
        }
        Some(None) => {
            n.iface.update_ip_addrs(|a| a.clear());
            n.iface.routes_mut().remove_default_ipv4_route();
            n.ip = None;
            set_status(|s| s.ip = None);
        }
    }
}

fn new_tcp(n: &mut Net) -> Result<SocketHandle, i32> {
    // Не отдаём последнее место в куче буферам TCP. Оставляем запас для радио.
    if kmem_free() < TCP_RX + TCP_TX + 8192 { return Err(ENOBUFS); }
    let s = tcp::Socket::new(tcp::SocketBuffer::new(vec![0u8; TCP_RX]), tcp::SocketBuffer::new(vec![0u8; TCP_TX]));
    Ok(n.sockets.add(s))
}

fn free_slot(n: &Net) -> Option<usize> {
    n.tab.iter().position(|e| e.is_none())
}

/// Слушатель принял соединение → оно становится Pending, на порт — новый слушатель.
fn accept_poll(n: &mut Net) {
    for i in 0..NSOCK {
        let Some(e) = n.tab[i] else { continue };
        let Kind::Listen(port) = e.kind else { continue };
        let st = n.sockets.get::<tcp::Socket>(e.h).state();
        if st == tcp::State::Listen { continue; }
        if matches!(st, tcp::State::Closed | tcp::State::TimeWait) {
            let s = n.sockets.get_mut::<tcp::Socket>(e.h);
            s.abort();
            let _ = s.listen(port);
            continue;
        }
        if n.tab.iter().flatten().any(|p| p.kind == Kind::Pending(i as u8)) { continue; }
        let Some(j) = free_slot(n) else { continue };
        // Старый сокет-соединение — в Pending, в слот i — новый слушатель.
        let Ok(h) = new_tcp(n) else { continue };
        n.tab[j] = Some(Sock { h: e.h, kind: Kind::Pending(i as u8), owner: e.owner });
        let _ = n.sockets.get_mut::<tcp::Socket>(h).listen(port);
        n.tab[i] = Some(Sock { h, kind: Kind::Listen(port), owner: e.owner });
    }
}

/// Сокеты завершившихся процессов закрываются (как `fdfree` при exit).
fn reap_orphans(n: &mut Net) {
    for i in 0..NSOCK {
        let Some(e) = n.tab[i] else { continue };
        if matches!(e.kind, Kind::Closing(_)) { continue; }
        let alive = with_kernel(|k| k.pfind(e.owner).is_some_and(|x| k.procs[x].stat != crate::kern::proc::Stat::Zomb));
        if !alive {
            drop_sock(n, i);
        }
    }
}

fn drop_sock(n: &mut Net, i: usize) {
    if let Some(e) = n.tab[i].take() {
        n.sockets.get_mut::<tcp::Socket>(e.h).abort();
        n.sockets.remove(e.h);
        // Ожидающие accept() соединения слушателя тоже закрываются.
        if matches!(e.kind, Kind::Listen(_)) {
            for j in 0..NSOCK {
                if matches!(n.tab[j], Some(Sock { kind: Kind::Pending(l), .. }) if l as usize == i) {
                    drop_sock(n, j);
                }
            }
        }
    }
}

// ---------------------------------------------------------------- сокеты

fn cur() -> (u16, u16) {
    with_kernel(|k| (k.cur().pid, k.cur().uid))
}

/// Ждать, пока `f` не вернёт Some, с таймаутом в мс (0 — без таймаута).
fn wait_net<R>(timeout_ms: u32, mut f: impl FnMut(&mut Net) -> Option<Result<R, i32>>) -> Result<R, i32> {
    let t0 = with_kernel(|k| k.uptime_ms());
    loop {
        {
            let _g = net_lock();
            let Some(n) = net() else { return Err(ENETDOWN) };
            if let Some(r) = f(n) {
                drop(_g);
                with_kernel(|k| k.wakeup(CHAN_NETISR));
                return r;
            }
        }
        if timeout_ms != 0 && with_kernel(|k| k.uptime_ms()) - t0 >= timeout_ms as u64 {
            return Err(ETIMEDOUT);
        }
        if tsleep(CHAN_NET, "sbwait", true, 4) == EINTR {
            return Err(EINTR);
        }
    }
}

fn sock(n: &mut Net, sd: i32) -> Result<Sock, i32> {
    let (pid, _) = cur();
    let e = n.tab.get(sd as usize).copied().flatten().ok_or(EBADF)?;
    if e.owner != pid || matches!(e.kind, Kind::Closing(_) | Kind::Pending(_)) {
        return Err(EBADF);
    }
    Ok(e)
}

pub fn so_listen(port: u16) -> Result<i32, i32> {
    let (pid, uid) = cur();
    if port == 0 {
        return Err(EINVAL);
    }
    // Привилегированные порты — только root (как в BSD).
    if port < 1024 && uid != 0 {
        return Err(EACCES);
    }
    let _g = net_lock();
    let n = net().ok_or(ENETDOWN)?;
    if n.tab.iter().flatten().any(|e| e.kind == Kind::Listen(port)) {
        return Err(EADDRINUSE);
    }
    let i = free_slot(n).ok_or(EMFILE)?;
    let h = new_tcp(n)?;
    n.sockets.get_mut::<tcp::Socket>(h).listen(port).map_err(|_| EINVAL)?;
    n.tab[i] = Some(Sock { h, kind: Kind::Listen(port), owner: pid });
    Ok(i as i32)
}

pub fn so_accept(sd: i32, timeout_ms: u32) -> Result<i32, i32> {
    wait_net(timeout_ms, |n| {
        let e = match sock(n, sd) {
            Ok(e) => e,
            Err(x) => return Some(Err(x)),
        };
        if !matches!(e.kind, Kind::Listen(_)) {
            return Some(Err(EINVAL));
        }
        // Отдаём только установленные соединения: в SYN-RECEIVED smoltcp ещё не
        // даёт ни читать, ни писать. Сброшенные на рукопожатии — выбрасываем.
        let mut ready = None;
        for j in 0..NSOCK {
            let Some(Sock { h, kind: Kind::Pending(l), .. }) = n.tab[j] else { continue };
            if l as usize != sd as usize {
                continue;
            }
            match n.sockets.get::<tcp::Socket>(h).state() {
                tcp::State::SynReceived | tcp::State::SynSent | tcp::State::Listen => {}
                tcp::State::Closed | tcp::State::TimeWait => drop_sock(n, j),
                _ => {
                    ready = Some(j);
                    break;
                }
            }
        }
        let j = ready?;
        let mut c = n.tab[j].unwrap();
        c.kind = Kind::Conn;
        n.tab[j] = Some(c);
        Some(Ok(j as i32))
    })
}

pub fn so_connect(ip: [u8; 4], port: u16, timeout_ms: u32) -> Result<i32, i32> {
    let (pid, _) = cur();
    let i = {
        let _g = net_lock();
        let n = net().ok_or(ENETDOWN)?;
        if n.ip.is_none() {
            return Err(ENETUNREACH);
        }
        let i = free_slot(n).ok_or(EMFILE)?;
        let h = new_tcp(n)?;
        let lport = 49152 + (esp_hal::rng::Rng::new().random() % 16000) as u16;
        let remote = IpEndpoint::new(IpAddress::Ipv4(Ipv4Address::new(ip[0], ip[1], ip[2], ip[3])), port);
        let cx = n.iface.context();
        if n.sockets.get_mut::<tcp::Socket>(h).connect(cx, remote, lport).is_err() {
            n.sockets.remove(h);
            return Err(EINVAL);
        }
        n.tab[i] = Some(Sock { h, kind: Kind::Conn, owner: pid });
        i
    };
    with_kernel(|k| k.wakeup(CHAN_NETISR));
    let r = wait_net(timeout_ms, |n| {
        let e = n.tab[i]?;
        match n.sockets.get::<tcp::Socket>(e.h).state() {
            tcp::State::Established => Some(Ok(())),
            tcp::State::Closed | tcp::State::TimeWait => Some(Err(ECONNREFUSED)),
            _ => None,
        }
    });
    match r {
        Ok(()) => Ok(i as i32),
        Err(e) => {
            so_close(i as i32);
            Err(e)
        }
    }
}

pub fn so_send(sd: i32, buf: &[u8], timeout_ms: u32) -> Result<usize, i32> {
    let mut done = 0;
    while done < buf.len() {
        let k = wait_net(timeout_ms, |n| {
            let e = match sock(n, sd) {
                Ok(e) => e,
                Err(x) => return Some(Err(x)),
            };
            let s = n.sockets.get_mut::<tcp::Socket>(e.h);
            if !s.may_send() {
                return Some(Err(EPIPE));
            }
            if s.can_send() {
                return Some(s.send_slice(&buf[done..]).map_err(|_| EPIPE));
            }
            None
        })?;
        done += k;
    }
    Ok(done)
}

/// Принять данные. Ok(0) — собеседник закрыл соединение.
pub fn so_recv(sd: i32, buf: &mut [u8], timeout_ms: u32) -> Result<usize, i32> {
    wait_net(timeout_ms, |n| {
        let e = match sock(n, sd) {
            Ok(e) => e,
            Err(x) => return Some(Err(x)),
        };
        let s = n.sockets.get_mut::<tcp::Socket>(e.h);
        if s.can_recv() {
            return Some(s.recv_slice(buf).map_err(|_| EIO));
        }
        if !s.may_recv() {
            return Some(Ok(0));
        }
        None
    })
}

/// Закрыть сокет: дождаться отправки буфера (до 2 с), затем FIN.
pub fn so_close(sd: i32) {
    let _ = wait_net(2000, |n| {
        let Ok(e) = sock(n, sd) else { return Some(Err(EBADF)) };
        let s = n.sockets.get_mut::<tcp::Socket>(e.h);
        if s.send_queue() == 0 || !s.may_send() {
            Some(Ok(()))
        } else {
            None
        }
    });
    let _g = net_lock();
    if let Some(n) = net() {
        if let Ok(e) = sock(n, sd) {
            if matches!(e.kind, Kind::Listen(_)) {
                drop_sock(n, sd as usize);
            } else {
                n.sockets.get_mut::<tcp::Socket>(e.h).close();
                // Сохраняем дескриптор до FIN, чтобы SocketSet не переполнялся.
                let deadline = with_kernel(|k| k.uptime_ms()) + 5000;
                n.tab[sd as usize] = Some(Sock { kind: Kind::Closing(deadline), ..e });
            }
        }
    }
    drop(_g);
    with_kernel(|k| k.wakeup(CHAN_NETISR));
}

/// Адрес собеседника.
pub fn so_peer(sd: i32) -> Option<([u8; 4], u16)> {
    let _g = net_lock();
    let n = net()?;
    let e = sock(n, sd).ok()?;
    let ep = n.sockets.get::<tcp::Socket>(e.h).remote_endpoint()?;
    match ep.addr {
        IpAddress::Ipv4(a) => Some((a.octets(), ep.port)),
    }
}

/// DNS: имя → IPv4.
pub fn resolve(name: &str) -> Result<[u8; 4], i32> {
    if let Some(ip) = parse_ip(name) {
        return Ok(ip);
    }
    let q = {
        let _g = net_lock();
        let n = net().ok_or(ENETDOWN)?;
        if n.ip.is_none() {
            return Err(ENETUNREACH);
        }
        let cx = n.iface.context();
        n.sockets
            .get_mut::<dns::Socket>(n.dns)
            .start_query(cx, name, smoltcp::wire::DnsQueryType::A)
            .map_err(|_| EINVAL)?
    };
    with_kernel(|k| k.wakeup(CHAN_NETISR));
    wait_net(5000, |n| match n.sockets.get_mut::<dns::Socket>(n.dns).get_query_result(q) {
        Ok(addrs) => Some(
            addrs
                .iter()
                .map(|a| match a {
                    IpAddress::Ipv4(v) => v.octets(),
                })
                .next()
                .ok_or(ENOENT),
        ),
        Err(dns::GetQueryResultError::Pending) => None,
        Err(_) => Some(Err(ENOENT)),
    })
}

pub fn parse_ip(s: &str) -> Option<[u8; 4]> {
    let mut o = [0u8; 4];
    let mut it = s.split('.');
    for b in o.iter_mut() {
        *b = it.next()?.parse().ok()?;
    }
    if it.next().is_some() {
        return None;
    }
    Some(o)
}

/// ICMP echo: время ответа в мкс.
pub fn ping(ip: [u8; 4], seq: u16, timeout_ms: u32) -> Result<u32, i32> {
    use smoltcp::wire::{Icmpv4Packet, Icmpv4Repr};
    let ident = 0x4d44;
    let t0 = crate::kern::kern_kthread::now_us();
    {
        let _g = net_lock();
        let n = net().ok_or(ENETDOWN)?;
        if n.ip.is_none() {
            return Err(ENETUNREACH);
        }
        let s = n.sockets.get_mut::<icmp::Socket>(n.icmp);
        if !s.is_open() {
            s.bind(icmp::Endpoint::Ident(ident)).map_err(|_| EINVAL)?;
        }
        let data = b"MultiDat ping";
        let repr = Icmpv4Repr::EchoRequest { ident, seq_no: seq, data };
        let buf = s.send(repr.buffer_len(), IpAddress::Ipv4(Ipv4Address::new(ip[0], ip[1], ip[2], ip[3]))).map_err(|_| ENOBUFS)?;
        let mut pkt = Icmpv4Packet::new_unchecked(buf);
        repr.emit(&mut pkt, &smoltcp::phy::ChecksumCapabilities::default());
    }
    with_kernel(|k| k.wakeup(CHAN_NETISR));
    wait_net(timeout_ms, |n| {
        let s = n.sockets.get_mut::<icmp::Socket>(n.icmp);
        while s.can_recv() {
            let Ok((payload, _)) = s.recv() else { break };
            let Ok(pkt) = Icmpv4Packet::new_checked(payload) else { continue };
            if pkt.msg_type() == smoltcp::wire::Icmpv4Message::EchoReply && pkt.echo_ident() == ident && pkt.echo_seq_no() == seq {
                return Some(Ok((crate::kern::kern_kthread::now_us() - t0) as u32));
            }
        }
        None
    })
}

/// Удалить закрывшиеся сокеты (вызывает netisr).
fn gc_closing(n: &mut Net) {
    let ms = with_kernel(|k| k.uptime_ms());
    for i in 0..NSOCK {
        if let Some(Sock { kind: Kind::Closing(deadline), h, .. }) = n.tab[i] {
            let st = n.sockets.get::<tcp::Socket>(h).state();
            if matches!(st, tcp::State::Closed | tcp::State::TimeWait) || ms >= deadline {
                drop_sock(n, i);
            }
        }
    }
}

/// Свободно в куче ядра.
pub fn kmem_free() -> usize {
    esp_alloc::HEAP.free()
}

pub fn radio_enabled() -> bool {
    critical_section::with(|cs| STATUS.borrow_ref(cs).as_ref().is_some_and(|s| s.radio))
}

pub fn online() -> bool {
    critical_section::with(|cs| STATUS.borrow_ref(cs).as_ref().is_some_and(|s| s.connected && s.ip.is_some()))
}
