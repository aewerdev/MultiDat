//! SSH-2 на TCP/22. Один клиент, отдельный терминал и процесс sh.
//! Закрытый ключ хоста хранится в kenv, ключ пользователя задаётся с UART.

use mdat_lang::tr;
use super::{kern_environment as env, kern_exit, kern_prot, kern_synch, net, tty, with_kernel};
use alloc::vec::Vec;
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use critical_section::Mutex;
use ed25519_dalek::{SigningKey, VerifyingKey};
use mdat_abi::errno::*;
use sunset::{ChanData, ChanHandle, Event, PubKey, Runner, ServEvent as S, Server, SignKey};
use zeroize::{Zeroize, Zeroizing};

const AUTH: &str = "ssh.authorized";
const HOST: &str = "ssh.host";
const PREFIX: &[u8] = b"\0\0\0\x0bssh-ed25519\0\0\0\x20";
const OUT: usize = 1024;
const BLOCKS: usize = 4;
const PACKET_MEMORY: usize = 6144;
static GENERATION: AtomicU32 = AtomicU32::new(0);
static RUNNING: AtomicBool = AtomicBool::new(false);
static LISTEN: AtomicBool = AtomicBool::new(false);
static HUP: AtomicBool = AtomicBool::new(true);
static PTY: AtomicBool = AtomicBool::new(false);
static EXEC: AtomicBool = AtomicBool::new(false);

fn entropy(bytes: &mut [u8]) -> Result<(), getrandom::Error> {
    if !net::radio_enabled() { return Err(getrandom::Error::UNSUPPORTED); }
    esp_hal::rng::Rng::new().read(bytes);
    Ok(())
}
getrandom::register_custom_getrandom!(entropy);

pub fn hung_up() -> bool { HUP.load(SeqCst) }
pub fn single_command() -> bool { EXEC.load(SeqCst) }
pub fn interactive() -> bool { PTY.load(SeqCst) && !single_command() }

struct Queue {
    buf: [u8; OUT],
    start: usize,
    len: usize,
}

impl Queue {
    fn push(&mut self, b: u8) {
        if self.len < OUT {
            self.buf[(self.start + self.len) % OUT] = b;
            self.len += 1;
        }
    }
}
static OUTPUT: Mutex<RefCell<Queue>> = Mutex::new(RefCell::new(Queue {
    buf: [0; OUT], start: 0, len: 0,
}));

fn queue<R>(f: impl FnOnce(&mut Queue) -> R) -> R {
    critical_section::with(|cs| f(&mut OUTPUT.borrow_ref_mut(cs)))
}

// Вызывается из обработки входных данных sshd, спать здесь нельзя.
pub fn echo(bytes: &[u8]) {
    queue(|q| { for &b in bytes { q.push(b); } });
}

pub fn write(mut bytes: &[u8]) {
    while !bytes.is_empty() && !hung_up() {
        let n = queue(|q| {
            let mut n = 0;
            for &b in bytes.iter().take(128) {
                if OUT - q.len < 2 { break; }
                if b == b'\n' && PTY.load(SeqCst) { q.push(b'\r'); }
                q.push(b);
                n += 1;
            }
            n
        });
        if n == 0 { kern_synch::pause_ms(5, true); }
        bytes = &bytes[n..];
    }
}

fn decode(s: &str) -> Option<[u8; 32]> {
    let raw = B64.decode(s).ok()?;
    let key: [u8; 32] = raw.strip_prefix(PREFIX)?.try_into().ok()?;
    let vk = VerifyingKey::from_bytes(&key).ok()?;
    (!vk.is_weak()).then_some(key)
}

fn host_key() -> Result<SigningKey, i32> {
    let mut seed = Zeroizing::new([0; 32]);
    if let Some(value) = env::getenv(HOST) {
        let value = Zeroizing::new(value.into_bytes());
        if B64.decode_slice(&*value, seed.as_mut()).map_err(|_| EINVAL)? != 32 { return Err(EINVAL); }
    } else {
        entropy(seed.as_mut()).map_err(|_| ENETDOWN)?;
        let mut encoded = B64.encode(&*seed);
        let result = env::setenv(HOST, Some(&encoded));
        encoded.zeroize();
        result?;
    }
    Ok(SigningKey::from_bytes(&seed))
}

pub fn command(args: &[&str]) {
    use crate::printf;
    match args {
        [] | ["status"] => {}
        _ if tty::remote() => return tr!(printf, "sshd: configuration requires the USB console\n", "sshd: настройка только с USB-консоли\n"),
        ["authorize", "ssh-ed25519", key, ..] if decode(key).is_some() => {
            if let Err(e) = env::setenv(AUTH, Some(key)) {
                return printf!("sshd: {}\n", crate::sh::strerror(e));
            }
            GENERATION.fetch_add(1, SeqCst);
            start();
        }
        ["off"] => {
            if let Err(e) = env::setenv(AUTH, None) {
                return printf!("sshd: {}\n", crate::sh::strerror(e));
            }
            GENERATION.fetch_add(1, SeqCst);
        }
        _ => return printf!("usage: sshd [status|authorize ssh-ed25519 KEY|off]\n"),
    }
    let auth = env::getenv(AUTH).is_some();
    let state = if !auth { tr!("disabled", "выключен") } else if LISTEN.load(SeqCst) { tr!("listening", "слушает") }
        else if !net::online() { tr!("waiting for network", "ожидание сети") } else { tr!("starting", "запуск") };
    printf!("sshd: {}, user, TCP/22\n", state);
    if let Some(pk) = env::getenv("ssh.public") { printf!("host key: ssh-ed25519 {}\n", pk); }
}

pub fn start() {
    if !net::online() || env::getenv(AUTH).is_none() || RUNNING.swap(true, SeqCst) { return; }
    let r = with_kernel(|k| k.pooled_task("sshd", daemon, 1, BLOCKS));
    if let Err(e) = r {
        RUNNING.store(false, SeqCst);
        tr!(crate::kprintf, "sshd: no stack available, errno {}\n", "sshd: нет стека, errno {}\n", e);
    }
}

extern "C" fn daemon(_: u32) -> ! {
    while net::online() {
        let generation = GENERATION.load(SeqCst);
        let Some(key) = env::getenv(AUTH).and_then(|s| decode(&s)) else { break };
        if let Err(e) = listen(generation, key) {
            crate::kprintf!("sshd: errno {}\n", e);
            kern_synch::pause_ms(2000, false);
        }
    }
    RUNNING.store(false, SeqCst);
    kern_exit::exit(0)
}

fn listen(generation: u32, key: [u8; 32]) -> Result<(), i32> {
    let signing = host_key()?;
    let public = B64.encode([PREFIX, signing.verifying_key().as_bytes()].concat());
    if env::getenv("ssh.public").as_ref() != Some(&public) {
        env::setenv("ssh.public", Some(&public))?;
    }
    let host = SignKey::Ed25519(signing);
    let listener = net::so_listen(22)?;
    LISTEN.store(true, SeqCst);

    while net::online() && GENERATION.load(SeqCst) == generation {
        let sd = match net::so_accept(listener, 300) {
            Ok(sd) => sd,
            Err(ETIMEDOUT) => continue,
            Err(_) => break,
        };
        // Большой стек нужен Ed25519. Пакетные буферы занимаем только на время сеанса.
        let mut buf = Vec::new();
        if net::kmem_free() < PACKET_MEMORY + 8192 || buf.try_reserve_exact(PACKET_MEMORY).is_err() {
            net::so_close(sd);
            continue;
        }
        buf.resize(PACKET_MEMORY, 0);
        let mut shell = None;
        let (rx, tx) = buf.split_at_mut(4096);
        let result = session(sd, Runner::new_server(rx, tx), &host, &key, generation, &mut shell);
        if let Err(e) = result { crate::kprintf!("sshd: {:?}\n", e); }
        if let Some(pid) = shell { hangup(pid); }
        buf.zeroize();
        net::so_close(sd);
    }
    LISTEN.store(false, SeqCst);
    net::so_close(listener);
    Ok(())
}

fn open_shell(pty: bool, cmd: Option<&str>) -> Result<u16, i32> {
    PTY.store(pty, SeqCst);
    EXEC.store(cmd.is_some(), SeqCst);
    tty::pty_reset(pty && cmd.is_none());
    queue(|q| { q.len = 0; q.start = 0; });
    let pid = with_kernel(|k| {
        let i = k.pooled_task("ssh-sh", crate::sh::sh_main, k.cur().pid, 1)?;
        k.procs[i].remote = true;
        k.procs[i].uid = kern_prot::UID_USER;
        HUP.store(false, SeqCst);
        Ok::<_, i32>(k.procs[i].pid)
    })?;
    if let Some(s) = cmd {
        tty::pty_input(s.as_bytes(), pid);
        tty::pty_input(b"\n", pid);
    }
    Ok(pid)
}

fn hangup(pid: u16) {
    HUP.store(true, SeqCst);
    with_kernel(|k| {
        for i in 1..k.procs.len() {
            if k.procs[i].remote && k.procs[i].stat != super::proc::Stat::Free {
                let sig = if k.procs[i].is_system() { mdat_abi::sig::SIGINT } else { mdat_abi::sig::SIGKILL };
                k.psignal(i, sig);
            }
        }
        k.wakeup(super::proc::CHAN_TTYIN);
    });
    let _ = kern_exit::wait(pid as i32, false);
    tty::pty_reset(false);
    queue(|q| q.buf.zeroize());
}

fn flush(r: &mut Runner<Server>, sd: i32) -> bool {
    let bytes = r.output_buf();
    let len = bytes.len();
    if len == 0 { return true; }
    if net::so_send(sd, bytes, 5000) != Ok(len) { return false; }
    r.consume_output(len);
    true
}

fn now() -> u64 { with_kernel(|k| k.uptime_ms()) }

fn session(sd: i32, mut r: Runner<Server>, host: &SignKey, key: &[u8; 32],
           generation: u32, shell: &mut Option<u16>) -> sunset::Result<()> {
    let mut chan: Option<ChanHandle> = None;
    let mut pty = false;
    let mut eof = false;
    let mut authenticated = false;
    let mut input = [0; 512];
    let mut pending = 0..0;
    let mut data = [0; 512];
    let mut deadline = now() + 30_000;
    while generation == GENERATION.load(SeqCst) && now() < deadline && net::online() {
        let mut again = true;
        match r.progress()? {
            Event::Serv(ev) => match ev {
                S::Hostkeys(h) => h.hostkeys(&[host])?,
                S::FirstAuth(mut a) => { a.set_auth_methods(false, true)?; a.reject()?; }
                S::PasswordAuth(a) => a.reject()?,
                S::PubkeyAuth(a) => {
                    if a.username()? == "user" && matches!(a.pubkey()?, PubKey::Ed25519(p) if p.key.0 == *key) {
                        let signed = a.real();
                        a.allow()?;
                        authenticated |= signed;
                    } else { a.reject()?; }
                }
                S::OpenSession(o) if authenticated && chan.is_none() => chan = Some(o.accept()?),
                S::OpenSession(o) => o.reject(sunset::ChanFail::SSH_OPEN_ADMINISTRATIVELY_PROHIBITED)?,
                S::SessionPty(p) if shell.is_none() && !pty => { pty = true; p.succeed()?; }
                S::SessionPty(p) => p.fail()?,
                S::SessionEnv(e) => e.fail()?,
                S::SessionSubsystem(s) => s.fail()?,
                S::SessionShell(s) => {
                    if shell.is_some() || chan.as_ref().map(|c| c.num()) != Some(s.channel()) {
                        s.fail()?;
                    } else if let Ok(pid) = open_shell(pty, None) {
                        *shell = Some(pid);
                        deadline = now() + 900_000;
                        s.succeed()?;
                    } else { s.fail()?; }
                }
                S::SessionExec(s) => {
                    let cmd = s.command()?;
                    if shell.is_some() || chan.as_ref().map(|c| c.num()) != Some(s.channel())
                        || cmd.len() > 255 || cmd.trim().is_empty() || cmd.chars().any(char::is_control) {
                        s.fail()?;
                    } else if let Ok(pid) = open_shell(pty, Some(cmd)) {
                        *shell = Some(pid);
                        deadline = now() + 900_000;
                        s.succeed()?;
                    } else { s.fail()?; }
                }
                S::Defunct => break,
                S::PollAgain => {}
            },
            Event::Progressed => {}
            Event::None => again = false,
            Event::Cli(_) => break,
        }
        if !flush(&mut r, sd) { break; }
        if let (Some(c), Some(pid)) = (chan.as_ref(), *shell) {
            if r.is_channel_closed(c) { break; }
            if r.read_channel_ready().is_some() {
                let n = r.read_channel(c, ChanData::Normal, &mut data)?;
                if n == 0 { break; }
                tty::pty_input(&data[..n], pid);
                deadline = now() + 900_000;
                again = true;
            }
            if !eof && r.is_channel_eof(c) {
                tty::pty_input(&[tty::EOF_MARK], pid);
                eof = true;
            }
            let exit = with_kernel(|k| k.pfind(pid).and_then(|i| {
                let p = &k.procs[i];
                (p.stat == super::proc::Stat::Zomb).then_some(p.xstat)
            }));
            let n = queue(|q| {
                let n = q.len.min(OUT - q.start).min(data.len());
                data[..n].copy_from_slice(&q.buf[q.start..q.start+n]);
                n
            });
            if n > 0 {
                let sent = r.write_channel(c, ChanData::Normal, &data[..n])?;
                if sent > 0 {
                    queue(|q| { q.len -= sent; q.start = (q.start + sent) % OUT; });
                    deadline = now() + 900_000;
                    if !flush(&mut r, sd) { break; }
                    again = true;
                }
            } else if let Some(status) = exit {
                r.finish_session(chan.take().unwrap(), status as u32)?;
                flush(&mut r, sd);
                break;
            }
        } else if r.read_channel_ready().is_some() { break; }
        if again { continue; }
        if pending.is_empty() {
            match net::so_recv(sd, &mut input, if shell.is_some() { 10 } else { 500 }) {
                Ok(0) => break,
                Ok(n) => pending = 0..n,
                Err(ETIMEDOUT) => continue,
                Err(_) => break,
            }
        }
        let n = r.input(&input[pending.clone()])?;
        if n == 0 { break; }
        pending.start += n;
    }
    Ok(())
}
