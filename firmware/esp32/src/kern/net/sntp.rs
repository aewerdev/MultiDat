//! SNTP-клиент (`ntpdate -b` при получении адреса): узнаём время суток.

use mdat_lang::tr;
use super::{net, net_lock, wait_net, CHAN_NETISR};
use crate::kern::with_kernel;
use alloc::vec;
use smoltcp::socket::udp;
use smoltcp::wire::{IpAddress, IpEndpoint, Ipv4Address};

const NTP_UNIX_DELTA: u64 = 2_208_988_800;

pub extern "C" fn ntpdate_main(_: *mut core::ffi::c_void) {
    for attempt in 0..3 {
        match query() {
            Ok(t) => {
                crate::kern::kern_time::settime(t);
                let (y, mo, d, h, mi, s) = crate::kern::kern_time::civil(t);
                crate::kprintf!("ntpdate: {:04}-{:02}-{:02} {:02}:{:02}:{:02}\n", y, mo, d, h, mi, s);
                return;
            }
            Err(e) => {
                if attempt == 2 {
                    tr!(crate::kprintf, "ntpdate: no response ({})\n", "ntpdate: нет ответа ({})\n", e);
                }
                crate::kern::kern_synch::pause_ms(3000, false);
            }
        }
    }
}

fn query() -> Result<u64, i32> {
    let server = crate::kern::kern_environment::getenv("ntp.server").unwrap_or_else(|| alloc::string::String::from("pool.ntp.org"));
    let ip = super::resolve(&server)?;
    let h = {
        let _g = net_lock();
        let n = net().ok_or(mdat_abi::errno::ENETDOWN)?;
        let rx = udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; 1], vec![0u8; 64]);
        let tx = udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; 1], vec![0u8; 64]);
        let h = n.sockets.add(udp::Socket::new(rx, tx));
        let s = n.sockets.get_mut::<udp::Socket>(h);
        let _ = s.bind(40123);
        let mut pkt = [0u8; 48];
        pkt[0] = 0x23; // LI=0, VN=4, Mode=3 (клиент)
        let ep = IpEndpoint::new(IpAddress::Ipv4(Ipv4Address::new(ip[0], ip[1], ip[2], ip[3])), 123);
        let _ = s.send_slice(&pkt, ep);
        h
    };
    with_kernel(|k| k.wakeup(CHAN_NETISR));
    let r = wait_net(3000, |n| {
        let s = n.sockets.get_mut::<udp::Socket>(h);
        let mut buf = [0u8; 64];
        match s.recv_slice(&mut buf) {
            Ok((len, _)) if len >= 48 => {
                let secs = u32::from_be_bytes([buf[40], buf[41], buf[42], buf[43]]) as u64;
                Some(Ok(secs - NTP_UNIX_DELTA))
            }
            _ => None,
        }
    });
    let _g = net_lock();
    if let Some(n) = net() {
        n.sockets.remove(h);
    }
    r
}
