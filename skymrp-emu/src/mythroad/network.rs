/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
use crate::abi::{CallFromHost, CallResult, GuestFunction};
use crate::libc;
use crate::mem::{ConstPtr, ConstVoidPtr, GuestUSize, MutPtr, MutVoidPtr};
use crate::Environment;
use std::collections::HashMap;
use std::net::{Ipv4Addr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::MrResult;

const DSM_SUPPORT_SOCK_NUM: usize = 16;
const MR_SOCK_STREAM: i32 = 0;
const MR_SOCK_DGRAM: i32 = 1;
const MR_SOCKET_NONBLOCK: i32 = 1;
const CMWAP_PROXY_IP: u32 = 0x0a0000ac;
const DNS_POSITIVE_CACHE_TTL: Duration = Duration::from_secs(300);
const DNS_NEGATIVE_CACHE_TTL: Duration = Duration::from_secs(3);
const DNS_CACHE_MAX_ENTRIES: usize = 64;
const MAX_IN_FLIGHT_DNS: usize = 16;
const MAX_IN_FLIGHT_CONNECT: usize = 16;
const ASYNC_CONNECT_TIMEOUT: Duration = Duration::from_secs(8);

struct DnsCacheEntry {
    ip: Option<[u8; 4]>,
    expires_at: Instant,
}

static DNS_CACHE: OnceLock<Mutex<HashMap<String, DnsCacheEntry>>> = OnceLock::new();
static IN_FLIGHT_DNS: AtomicUsize = AtomicUsize::new(0);
static IN_FLIGHT_CONNECT: AtomicUsize = AtomicUsize::new(0);

struct InFlightDnsGuard;

impl Drop for InFlightDnsGuard {
    fn drop(&mut self) {
        IN_FLIGHT_DNS.fetch_sub(1, Ordering::AcqRel);
    }
}

struct InFlightConnectGuard;

impl Drop for InFlightConnectGuard {
    fn drop(&mut self) {
        IN_FLIGHT_CONNECT.fetch_sub(1, Ordering::AcqRel);
    }
}

fn try_acquire_connect_slot() -> Option<InFlightConnectGuard> {
    let mut cur = IN_FLIGHT_CONNECT.load(Ordering::Acquire);
    loop {
        if cur >= MAX_IN_FLIGHT_CONNECT {
            return None;
        }
        match IN_FLIGHT_CONNECT.compare_exchange_weak(
            cur,
            cur + 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return Some(InFlightConnectGuard),
            Err(next) => cur = next,
        }
    }
}

fn try_acquire_dns_slot() -> Option<InFlightDnsGuard> {
    let mut cur = IN_FLIGHT_DNS.load(Ordering::Acquire);
    loop {
        if cur >= MAX_IN_FLIGHT_DNS {
            return None;
        }
        match IN_FLIGHT_DNS.compare_exchange_weak(
            cur,
            cur + 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return Some(InFlightDnsGuard),
            Err(next) => cur = next,
        }
    }
}

fn dns_cache_lookup(host_lower: &str) -> Option<Option<[u8; 4]>> {
    let cache = DNS_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = cache.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    if let Some(entry) = map.get(host_lower) {
        if now < entry.expires_at {
            return Some(entry.ip);
        }
        map.remove(host_lower);
    }
    None
}

fn dns_cache_store(host_lower: String, ip: Option<[u8; 4]>) {
    let cache = DNS_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = cache.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    map.retain(|_, v| now < v.expires_at);
    if !map.contains_key(&host_lower) && map.len() >= DNS_CACHE_MAX_ENTRIES {
        if let Some(oldest_key) = map
            .iter()
            .min_by_key(|(_, v)| v.expires_at)
            .map(|(k, _)| k.clone())
        {
            map.remove(&oldest_key);
        }
    }
    let ttl = if ip.is_some() {
        DNS_POSITIVE_CACHE_TTL
    } else {
        DNS_NEGATIVE_CACHE_TTL
    };
    map.insert(
        host_lower,
        DnsCacheEntry {
            ip,
            expires_at: now + ttl,
        },
    );
}

struct DnsCompletion {
    host: String,
    callback: GuestFunction,
    ip: Option<[u8; 4]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
enum SocketStatus {
    Close,
    Open,
    Connecting,
    Connected,
    Err,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
enum SocketReadStatus {
    NoRead,
    Readable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
enum SocketWriteStatus {
    NoWrite,
    Writeable,
}

#[derive(Clone, Copy, Debug)]
#[allow(dead_code)]
struct SocketSlot {
    socket_id: i32,
    status: SocketStatus,
    read_status: SocketReadStatus,
    write_status: SocketWriteStatus,
    is_proxy: bool,
    real_socket_id: i32,
    real_connected: bool,
}

impl Default for SocketSlot {
    fn default() -> Self {
        Self {
            socket_id: -1,
            status: SocketStatus::Close,
            read_status: SocketReadStatus::NoRead,
            write_status: SocketWriteStatus::NoWrite,
            is_proxy: false,
            real_socket_id: -1,
            real_connected: false,
        }
    }
}

struct PendingConnect {
    rx: mpsc::Receiver<Result<std::net::TcpStream, String>>,
    ready: Arc<AtomicBool>,
}

struct StateDnsJobGuard(Arc<AtomicUsize>);

impl Drop for StateDnsJobGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

pub struct State {
    pub initialized: bool,
    pub init_callback: GuestFunction,
    pub mode: Option<String>,
    sockets: [SocketSlot; DSM_SUPPORT_SOCK_NUM],
    pending_connects: [Option<PendingConnect>; DSM_SUPPORT_SOCK_NUM],
    dns_tx: mpsc::Sender<DnsCompletion>,
    dns_rx: mpsc::Receiver<DnsCompletion>,
    dns_ready: Arc<AtomicUsize>,
    dns_in_flight: Arc<AtomicUsize>,
}

impl State {
    pub fn new() -> Self {
        let (dns_tx, dns_rx) = mpsc::channel();
        Self {
            initialized: false,
            init_callback: GuestFunction::from_addr_with_thumb_bit(0),
            mode: None,
            sockets: [SocketSlot::default(); DSM_SUPPORT_SOCK_NUM],
            pending_connects: std::array::from_fn(|_| None),
            dns_tx,
            dns_rx,
            dns_ready: Arc::new(AtomicUsize::new(0)),
            dns_in_flight: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn reset_dns_channel(&mut self) {
        let (dns_tx, dns_rx) = mpsc::channel();
        self.dns_tx = dns_tx;
        self.dns_rx = dns_rx;
        self.dns_ready = Arc::new(AtomicUsize::new(0));
        self.dns_in_flight = Arc::new(AtomicUsize::new(0));
    }

    pub(crate) fn has_pending_dns_callbacks(&self) -> bool {
        self.dns_ready.load(Ordering::Acquire) > 0
    }

    pub(crate) fn has_ready_connects(&self) -> bool {
        self.pending_connects
            .iter()
            .any(|slot| slot.as_ref().is_some_and(|c| c.ready.load(Ordering::Acquire)))
    }

    pub(crate) fn has_pending_network_events(&self) -> bool {
        self.has_pending_dns_callbacks() || self.has_ready_connects()
    }

    pub(crate) fn has_in_flight_network(&self) -> bool {
        self.dns_in_flight.load(Ordering::Acquire) > 0
            || self.pending_connects.iter().any(Option::is_some)
    }

    fn reset_sockets(&mut self) {
        self.sockets = [SocketSlot::default(); DSM_SUPPORT_SOCK_NUM];
        self.pending_connects = std::array::from_fn(|_| None);
    }

    fn free_socket_index(&self) -> Option<usize> {
        self.sockets
            .iter()
            .position(|socket| socket.socket_id == -1)
    }

    fn socket_index(&self, socket: i32) -> Option<usize> {
        let index: usize = socket.try_into().ok()?;
        (index < self.sockets.len() && self.sockets[index].socket_id != -1).then_some(index)
    }
}

pub(crate) fn mr_init_network(
    env: &mut Environment,
    callback: GuestFunction,
    mode: ConstPtr<u8>,
) -> i32 {
    let mode_string = if mode.is_null() {
        String::new()
    } else {
        String::from_utf8_lossy(env.mem.cstr_at(mode)).into_owned()
    };

    log_dbg!("Mythroad: mr_initNetwork(callback={callback:?}, mode={mode_string:?})");

    mr_close_network(env);

    let network = &mut env.mythroad.state.network;
    network.reset_sockets();
    network.init_callback = callback;
    network.mode = Some(mode_string.clone());

    if mode_string == "cmwap" {
        network.initialized = false;
        MrResult::Failed as i32
    } else {
        network.initialized = true;
        MrResult::Success as i32
    }
}

pub(crate) fn mr_socket(env: &mut Environment, type_: i32, protocol: i32) -> i32 {
    log_dbg!("Mythroad: mr_socket(type={type_}, protocol={protocol})");

    let Some(index) = env.mythroad.state.network.free_socket_index() else {
        return MrResult::Failed as i32;
    };

    let socket_type = match type_ {
        MR_SOCK_STREAM => libc::sys::socket::SOCK_STREAM,
        MR_SOCK_DGRAM => libc::sys::socket::SOCK_DGRAM,
        _ => {
            log!("Warning: mr_socket unsupported type {type_}, returning MR_FAILED");
            return MrResult::Failed as i32;
        }
    };

    let fd = libc::sys::socket::socket(env, libc::sys::socket::AF_INET, socket_type, 0);
    if fd < 0 {
        log!("Warning: mr_socket failed to create host socket, returning MR_FAILED");
        return MrResult::Failed as i32;
    }

    let (read_status, write_status) = if type_ == MR_SOCK_STREAM {
        (SocketReadStatus::NoRead, SocketWriteStatus::NoWrite)
    } else {
        (SocketReadStatus::Readable, SocketWriteStatus::Writeable)
    };

    env.mythroad.state.network.sockets[index] = SocketSlot {
        socket_id: fd,
        status: SocketStatus::Open,
        read_status,
        write_status,
        ..SocketSlot::default()
    };

    index.try_into().unwrap()
}

pub(crate) fn mr_connect(
    env: &mut Environment,
    socket: i32,
    ip: u32,
    port: u16,
    type_: i32,
) -> i32 {
    log_dbg!("Mythroad: mr_connect(socket={socket}, ip={ip:#010x}, port={port}, type={type_})");

    let Some(index) = env.mythroad.state.network.socket_index(socket) else {
        log!("Warning: mr_connect invalid socket {socket}, returning MR_FAILED");
        return MrResult::Failed as i32;
    };

    poll_pending_connect(env, index);
    match env.mythroad.state.network.sockets[index].status {
        SocketStatus::Connected => return MrResult::Success as i32,
        SocketStatus::Err | SocketStatus::Close => return MrResult::Failed as i32,
        SocketStatus::Connecting => return MrResult::Waiting as i32,
        SocketStatus::Open => {}
    }

    if ip == CMWAP_PROXY_IP {
        log!("Mythroad: mr_connect detected CMWAP proxy socket {socket}");
        set_socket_proxy_connected(env, index);
        return MrResult::Success as i32;
    }

    let fd = env.mythroad.state.network.sockets[index].socket_id;
    let sockaddr = libc::sys::socket::sockaddr::from_ipv4_parts(ip.to_be_bytes(), port);

    if type_ == MR_SOCKET_NONBLOCK {
        let Some(guard) = try_acquire_connect_slot() else {
            log!("Warning: non-blocking mr_connect rejected: {MAX_IN_FLIGHT_CONNECT} connects in flight");
            env.mythroad.state.network.sockets[index].status = SocketStatus::Err;
            return MrResult::Failed as i32;
        };
        let target_addr = std::net::SocketAddrV4::new(
            Ipv4Addr::from(ip.to_be_bytes()),
            port,
        );
        let (tx, rx) = mpsc::channel();
        let ready = Arc::new(AtomicBool::new(false));
        let ready_for_thread = Arc::clone(&ready);
        let spawn = std::thread::Builder::new()
            .name("mrp-connect".into())
            .stack_size(64 * 1024)
            .spawn(move || {
                let _guard = guard;
                let res = libc::sys::socket::connect_tcp_nonblocking(target_addr, ASYNC_CONNECT_TIMEOUT)
                    .map_err(|e| e.to_string());
                let _ = tx.send(res);
                ready_for_thread.store(true, Ordering::Release);
            });
        return match spawn {
            Ok(_) => {
                env.mythroad.state.network.sockets[index].status = SocketStatus::Connecting;
                env.mythroad.state.network.pending_connects[index] = Some(PendingConnect { rx, ready });
                MrResult::Waiting as i32
            }
            Err(e) => {
                log!("Warning: mr_connect failed to spawn async connect thread: {e}");
                env.mythroad.state.network.sockets[index].status = SocketStatus::Err;
                MrResult::Failed as i32
            }
        };
    }

    log!(
        "Mythroad: mr_connect begin backend connect socket={socket}, fd={fd}, ip={ip:#010x}, port={port}"
    );
    let start = Instant::now();
    if libc::sys::socket::connect_sockaddr(env, fd, sockaddr) == 0 {
        log!(
            "Mythroad: mr_connect backend connected socket={socket}, fd={fd}, elapsed={:?}",
            start.elapsed()
        );
        set_socket_connected(env, index);
        MrResult::Success as i32
    } else {
        log!(
            "Mythroad: mr_connect backend failed socket={socket}, fd={fd}, elapsed={:?}",
            start.elapsed()
        );
        env.mythroad.state.network.sockets[index].status = SocketStatus::Err;
        MrResult::Failed as i32
    }
}

/// Query socket connection status for `mr_plat(MR_CONNECT /* 1001 */, socket)` (`mrc_getSocketState`).
/// Matches Android `libmrpoid.so` `mr_getSocketState`:
/// - `SocketStatus::Connected` => `MR_SUCCESS` (`0`)
/// - `SocketStatus::Connecting` => polls pending connect, returning `MR_SUCCESS`, `MR_WAITING` (`2`), or `MR_FAILED` (`-1`)
/// - `Close` / `Open` / `Err` / invalid index => marks `Err` and returns `MR_FAILED` (`-1`)
pub(crate) fn mr_get_socket_state(env: &mut Environment, socket: i32) -> i32 {
    let Some(index) = env.mythroad.state.network.socket_index(socket) else {
        log!("Warning: mr_getSocketState invalid socket {socket}, returning MR_FAILED");
        return MrResult::Failed as i32;
    };
    poll_pending_connect(env, index);
    match env.mythroad.state.network.sockets[index].status {
        SocketStatus::Connected => MrResult::Success as i32,
        SocketStatus::Connecting => MrResult::Waiting as i32,
        SocketStatus::Close | SocketStatus::Open | SocketStatus::Err => {
            env.mythroad.state.network.sockets[index].status = SocketStatus::Err;
            MrResult::Failed as i32
        }
    }
}

pub(crate) fn mr_close_socket(env: &mut Environment, socket: i32) -> i32 {
    log_dbg!("Mythroad: mr_closeSocket(socket={socket})");

    let Some(index) = env.mythroad.state.network.socket_index(socket) else {
        log!("Warning: mr_closeSocket invalid socket {socket}, returning MR_FAILED");
        return MrResult::Failed as i32;
    };

    if close_socket_index(env, index) {
        MrResult::Success as i32
    } else {
        MrResult::Failed as i32
    }
}

pub(crate) fn mr_close_network(env: &mut Environment) -> i32 {
    log_dbg!("Mythroad: mr_closeNetwork()");

    let mut ok = true;
    for index in 0..DSM_SUPPORT_SOCK_NUM {
        if env.mythroad.state.network.sockets[index].socket_id != -1 {
            ok &= close_socket_index(env, index);
        }
    }
    env.mythroad.state.network.initialized = false;
    env.mythroad.state.network.mode = None;
    env.mythroad.state.network.reset_dns_channel();

    if ok {
        MrResult::Success as i32
    } else {
        MrResult::Failed as i32
    }
}

fn mr_get_host_by_name_inner(
    env: &mut Environment,
    name: ConstPtr<u8>,
    callback: GuestFunction,
    resolver: fn(&str) -> Option<[u8; 4]>,
) -> i32 {
    if name.is_null() {
        return MrResult::Failed as i32;
    }
    let host = String::from_utf8_lossy(env.mem.cstr_at(name))
        .trim()
        .to_owned();
    log_dbg!("Mythroad: mr_getHostByName(name={host:?}, callback={callback:?})");
    if host.is_empty() {
        return MrResult::Failed as i32;
    }

    // Fast-path IPv4 literal strings immediately without DNS or a worker thread.
    if let Ok(ipv4) = host.parse::<Ipv4Addr>() {
        return u32::from_be_bytes(ipv4.octets()) as i32;
    }

    let host_lower = host.to_ascii_lowercase();

    // Serve positive (90s) and short negative (3s) results from the bounded TTL cache in 0 ms.
    if let Some(cached) = dns_cache_lookup(&host_lower) {
        return match cached {
            Some(ip) => u32::from_be_bytes(ip) as i32,
            None => MrResult::Failed as i32,
        };
    }

    // Standard Mythroad async DNS API: resolve on a bounded background thread
    // and deliver the result to `callback` on the emulator event loop.
    if callback.addr_without_thumb_bit() != 0 {
        let Some(guard) = try_acquire_dns_slot() else {
            log!(
                "Warning: mr_getHostByName({host:?}) rejected: {} concurrent DNS jobs in flight",
                MAX_IN_FLIGHT_DNS
            );
            return MrResult::Failed as i32;
        };

        let tx = env.mythroad.state.network.dns_tx.clone();
        let ready = Arc::clone(&env.mythroad.state.network.dns_ready);
        let state_dns_counter = Arc::clone(&env.mythroad.state.network.dns_in_flight);
        state_dns_counter.fetch_add(1, Ordering::AcqRel);
        let state_dns_guard = StateDnsJobGuard(state_dns_counter);
        let host_for_thread = host.clone();
        let cache_key = host_lower;

        let spawn_result = std::thread::Builder::new()
            .name("mrp-dns".to_string())
            .stack_size(64 * 1024)
            .spawn(move || {
                let _guard = guard;
                let _state_guard = state_dns_guard;
                let ip = resolver(&host_for_thread);
                if ip.is_none() {
                    log!("Warning: async mr_getHostByName failed to resolve {host_for_thread:?}");
                }
                dns_cache_store(cache_key, ip);
                ready.fetch_add(1, Ordering::Release);
                if tx
                    .send(DnsCompletion {
                        host: host_for_thread,
                        callback,
                        ip,
                    })
                    .is_err()
                {
                    ready.fetch_sub(1, Ordering::AcqRel);
                }
            });

        return match spawn_result {
            Ok(_) => MrResult::Waiting as i32,
            Err(e) => {
                log!("Warning: mr_getHostByName failed to spawn resolver thread: {e}");
                MrResult::Failed as i32
            }
        };
    }

    // Null callback fallback: resolve synchronously and populate the cache.
    let ip = resolver(&host);
    dns_cache_store(host_lower, ip);
    match ip {
        Some(ip) => u32::from_be_bytes(ip) as i32,
        None => {
            log!("Warning: mr_getHostByName failed to resolve {host:?}");
            MrResult::Failed as i32
        }
    }
}

pub(crate) fn mr_get_host_by_name(
    env: &mut Environment,
    name: ConstPtr<u8>,
    callback: GuestFunction,
) -> i32 {
    mr_get_host_by_name_inner(env, name, callback, resolve_host)
}

fn poll_pending_connect(env: &mut Environment, index: usize) {
    let outcome = match env.mythroad.state.network.pending_connects[index].as_ref() {
        Some(pending) => match pending.rx.try_recv() {
            Ok(res) => Some(res),
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err("connect worker disconnected".into())),
        },
        None => return,
    };
    env.mythroad.state.network.pending_connects[index] = None;
    let fd = env.mythroad.state.network.sockets[index].socket_id;
    match outcome {
        Some(Ok(stream)) => {
            if fd >= 0 && libc::sys::socket::install_connected_stream(env, fd, stream) {
                set_socket_connected(env, index);
            } else {
                env.mythroad.state.network.sockets[index].status = SocketStatus::Err;
            }
        }
        Some(Err(err)) => {
            log!("Mythroad: async mr_connect failed socket_index={index} fd={fd}: {err}");
            env.mythroad.state.network.sockets[index].status = SocketStatus::Err;
        }
        None => {}
    }
}

pub(crate) fn poll_dns_callbacks(env: &mut Environment) -> CallResult<()> {
    for index in 0..DSM_SUPPORT_SOCK_NUM {
        if env.mythroad.state.network.pending_connects[index].is_some() {
            poll_pending_connect(env, index);
        }
    }
    if env.dispatching_events {
        return Ok(());
    }
    loop {
        env.check_execution()?;
        if env.mythroad.state.mr_state.get(&env.mem) != super::MrRunState::Run as u32 {
            return Ok(());
        }
        let completion = match env.mythroad.state.network.dns_rx.try_recv() {
            Ok(completion) => {
                env.mythroad
                    .state
                    .network
                    .dns_ready
                    .fetch_sub(1, Ordering::AcqRel);
                completion
            }
            Err(_) => break,
        };
        let arg = match completion.ip {
            Some(ip) => u32::from_be_bytes(ip) as i32,
            None => MrResult::Failed as i32,
        };
        log_dbg!(
            "Mythroad: async DNS callback host={:?} callback={:?} arg={:#x}",
            completion.host,
            completion.callback,
            arg as u32
        );
        let cb = completion.callback;
        env.call_with_deferred_events(|env| {
            let _: i32 = cb.call_from_host(env, (arg,))?;
            Ok(())
        })?;
    }
    Ok(())
}

pub(crate) fn mr_recv(env: &mut Environment, socket: i32, buffer: MutVoidPtr, len: i32) -> i32 {
    log_dbg!(
        "Mythroad: mr_recv(socket={socket}, buffer={:#x}, len={len})",
        buffer.to_bits()
    );

    let Some(length) = len.try_into().ok() else {
        return MrResult::Failed as i32;
    };
    let Some(index) = env.mythroad.state.network.socket_index(socket) else {
        log!("Warning: mr_recv invalid socket {socket}, returning MR_FAILED");
        return MrResult::Failed as i32;
    };
    let Some(index) = recv_socket_index(env, index) else {
        return 0;
    };
    poll_pending_connect(env, index);

    let slot = env.mythroad.state.network.sockets[index];
    if slot.status == SocketStatus::Err {
        return MrResult::Failed as i32;
    }
    if slot.read_status != SocketReadStatus::Readable {
        return 0;
    }

    let ret = libc::sys::socket::recv(env, slot.socket_id, buffer, length, 0);
    if ret < 0 {
        set_socket_read_error(env, index);
    }
    ret
}

pub(crate) fn mr_recvfrom(
    env: &mut Environment,
    socket: i32,
    buffer: MutVoidPtr,
    len: i32,
    ip: MutPtr<i32>,
    port: MutPtr<u16>,
) -> i32 {
    log_dbg!(
        "Mythroad: mr_recvfrom(socket={socket}, buffer={:#x}, len={len}, ip={:#x}, port={:#x})",
        buffer.to_bits(),
        ip.to_bits(),
        port.to_bits()
    );

    let Some(length) = len.try_into().ok() else {
        return MrResult::Failed as i32;
    };
    let Some(index) = env.mythroad.state.network.socket_index(socket) else {
        log!("Warning: mr_recvfrom invalid socket {socket}, returning MR_FAILED");
        return MrResult::Failed as i32;
    };
    if ip.is_null() || port.is_null() {
        return MrResult::Failed as i32;
    }

    let slot = env.mythroad.state.network.sockets[index];
    if slot.status == SocketStatus::Err {
        return MrResult::Failed as i32;
    }
    if slot.read_status != SocketReadStatus::Readable {
        return 0;
    }

    let (ret, address) =
        libc::sys::socket::recvfrom_sockaddr(env, slot.socket_id, buffer, length, 0);
    if ret < 0 {
        set_socket_read_error(env, index);
    } else if let Some(address) = address {
        let (addr_ip, addr_port) = address.to_ipv4_parts();
        env.mem.write(ip, i32::from_be_bytes(addr_ip));
        env.mem.write(port, addr_port);
    }
    ret
}

pub(crate) fn mr_send(env: &mut Environment, socket: i32, buffer: ConstVoidPtr, len: i32) -> i32 {
    log_dbg!(
        "Mythroad: mr_send(socket={socket}, buffer={:#x}, len={len})",
        buffer.to_bits()
    );

    let Some(length) = len.try_into().ok() else {
        return MrResult::Failed as i32;
    };
    let Some(index) = env.mythroad.state.network.socket_index(socket) else {
        log!("Warning: mr_send invalid socket {socket}, returning MR_FAILED");
        return MrResult::Failed as i32;
    };
    let Some(index) = send_socket_index(env, index, buffer, length) else {
        return MrResult::Failed as i32;
    };
    poll_pending_connect(env, index);

    let slot = env.mythroad.state.network.sockets[index];
    if slot.status == SocketStatus::Err {
        return MrResult::Failed as i32;
    }
    if slot.write_status != SocketWriteStatus::Writeable {
        return 0;
    }

    let ret = libc::sys::socket::send(env, slot.socket_id, buffer.cast_mut(), length, 0);
    if ret < 0 {
        set_socket_write_error(env, index);
    }
    ret
}

pub(crate) fn mr_sendto(
    env: &mut Environment,
    socket: i32,
    buffer: ConstVoidPtr,
    len: i32,
    ip: i32,
    port: u16,
) -> i32 {
    log_dbg!(
        "Mythroad: mr_sendto(socket={socket}, buffer={:#x}, len={len}, ip={ip:#010x}, port={port})",
        buffer.to_bits()
    );

    let Some(length) = len.try_into().ok() else {
        return MrResult::Failed as i32;
    };
    let Some(index) = env.mythroad.state.network.socket_index(socket) else {
        log!("Warning: mr_sendto invalid socket {socket}, returning MR_FAILED");
        return MrResult::Failed as i32;
    };

    let slot = env.mythroad.state.network.sockets[index];
    if slot.status == SocketStatus::Err {
        return MrResult::Failed as i32;
    }
    if slot.write_status != SocketWriteStatus::Writeable {
        return 0;
    }

    let address = libc::sys::socket::sockaddr::from_ipv4_parts(ip.to_be_bytes(), port);
    let ret = libc::sys::socket::sendto_sockaddr(env, slot.socket_id, buffer, length, 0, address);
    if ret < 0 {
        set_socket_write_error(env, index);
    }
    ret
}

fn close_socket_index(env: &mut Environment, index: usize) -> bool {
    env.mythroad.state.network.pending_connects[index] = None;
    let slot = env.mythroad.state.network.sockets[index];
    let mut ok = true;

    if slot.is_proxy && slot.real_socket_id != -1 {
        if let Some(real_index) = env.mythroad.state.network.socket_index(slot.real_socket_id) {
            ok &= close_socket_index(env, real_index);
        }
    }

    if libc::posix_io::close(env, slot.socket_id) == 0 {
        env.mythroad.state.network.sockets[index] = SocketSlot::default();
    } else {
        env.mythroad.state.network.sockets[index].status = SocketStatus::Err;
        ok = false;
    }

    ok
}

fn recv_socket_index(env: &mut Environment, index: usize) -> Option<usize> {
    let slot = env.mythroad.state.network.sockets[index];
    if !slot.is_proxy {
        return Some(index);
    }
    if !slot.real_connected {
        return None;
    }
    env.mythroad.state.network.socket_index(slot.real_socket_id)
}

fn send_socket_index(
    env: &mut Environment,
    index: usize,
    buffer: ConstVoidPtr,
    length: GuestUSize,
) -> Option<usize> {
    let slot = env.mythroad.state.network.sockets[index];
    if !slot.is_proxy {
        return Some(index);
    }
    if slot.real_connected {
        return env.mythroad.state.network.socket_index(slot.real_socket_id);
    }

    let target = {
        let bytes = env.mem.bytes_at(buffer.cast(), length);
        log!(
            "Mythroad: CMWAP proxy first send, parsing Host header from {} bytes",
            bytes.len()
        );
        parse_host_header(bytes)
    };
    let Some((host, port)) = target else {
        log!("Warning: CMWAP proxy send failed to parse Host header");
        set_socket_write_error(env, index);
        return None;
    };
    log!("Mythroad: CMWAP proxy Host parsed as {host}:{port}");

    let resolve_start = Instant::now();
    let Some(ip) = resolve_host_cached(&host) else {
        log!(
            "Warning: CMWAP proxy send failed to resolve {host}:{port} after {:?}",
            resolve_start.elapsed()
        );
        set_socket_write_error(env, index);
        return None;
    };
    log!(
        "Mythroad: CMWAP proxy resolved {host}:{port} to {}.{}.{}.{} after {:?}",
        ip[0],
        ip[1],
        ip[2],
        ip[3],
        resolve_start.elapsed()
    );

    let real_socket = mr_socket(env, MR_SOCK_STREAM, libc::netdb::IPPROTO_TCP);
    if real_socket < 0 {
        set_socket_write_error(env, index);
        return None;
    }
    let real_index = env.mythroad.state.network.socket_index(real_socket)?;
    env.mythroad.state.network.sockets[index].real_socket_id = real_socket;
    let fd = env.mythroad.state.network.sockets[real_index].socket_id;
    let sockaddr = libc::sys::socket::sockaddr::from_ipv4_parts(ip, port);
    log!(
        "Mythroad: CMWAP proxy begin real connect proxy_index={index}, real_socket={real_socket}, fd={fd}, target={host}:{port}"
    );
    let connect_start = Instant::now();
    if libc::sys::socket::connect_sockaddr(env, fd, sockaddr) != 0 {
        log!(
            "Mythroad: CMWAP proxy real connect failed target={host}:{port}, elapsed={:?}",
            connect_start.elapsed()
        );
        env.mythroad.state.network.sockets[real_index].status = SocketStatus::Err;
        if !close_socket_index(env, real_index) {
            log!("Warning: CMWAP proxy failed to close real socket {real_socket}");
        }
        let slot = &mut env.mythroad.state.network.sockets[index];
        slot.real_socket_id = -1;
        slot.real_connected = false;
        set_socket_write_error(env, index);
        return None;
    }
    log!(
        "Mythroad: CMWAP proxy real connect succeeded target={host}:{port}, elapsed={:?}",
        connect_start.elapsed()
    );

    set_socket_connected(env, real_index);
    let slot = &mut env.mythroad.state.network.sockets[index];
    slot.real_connected = true;
    Some(real_index)
}

fn parse_host_header(bytes: &[u8]) -> Option<(String, u16)> {
    let pos = find_ascii_case_insensitive(bytes, b"Host:")?;
    let mut value = &bytes[pos + b"Host:".len()..];
    let line_end = value
        .iter()
        .position(|&b| b == b'\r' || b == b'\n')
        .unwrap_or(value.len());
    value = &value[..line_end];
    value = trim_ascii(value);
    let value = std::str::from_utf8(value).ok()?;

    let (host, port) = if let Some((host, port)) = value.rsplit_once(':') {
        (host.trim(), port.trim().parse().ok()?)
    } else {
        (value.trim(), 80)
    };
    (!host.is_empty()).then(|| (host.to_owned(), port))
}

fn find_ascii_case_insensitive(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window.eq_ignore_ascii_case(needle))
}

fn trim_ascii(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map(|pos| pos + 1)
        .unwrap_or(start);
    &bytes[start..end]
}

fn resolve_host(host: &str) -> Option<[u8; 4]> {
    (host, 80)
        .to_socket_addrs()
        .ok()?
        .find_map(|addr| match addr {
            std::net::SocketAddr::V4(addr) => Some(addr.ip().octets()),
            std::net::SocketAddr::V6(_) => None,
        })
}

fn resolve_host_cached(host: &str) -> Option<[u8; 4]> {
    let host = host.trim();
    if host.is_empty() {
        return None;
    }
    if let Ok(ipv4) = host.parse::<Ipv4Addr>() {
        return Some(ipv4.octets());
    }
    let host_lower = host.to_ascii_lowercase();
    if let Some(cached) = dns_cache_lookup(&host_lower) {
        return cached;
    }
    let ip = resolve_host(host);
    dns_cache_store(host_lower, ip);
    ip
}

fn set_socket_connected(env: &mut Environment, index: usize) {
    let slot = &mut env.mythroad.state.network.sockets[index];
    slot.status = SocketStatus::Connected;
    slot.read_status = SocketReadStatus::Readable;
    slot.write_status = SocketWriteStatus::Writeable;
}

fn set_socket_proxy_connected(env: &mut Environment, index: usize) {
    set_socket_connected(env, index);
    let slot = &mut env.mythroad.state.network.sockets[index];
    slot.is_proxy = true;
    slot.real_socket_id = -1;
    slot.real_connected = false;
}

fn set_socket_read_error(env: &mut Environment, index: usize) {
    let slot = &mut env.mythroad.state.network.sockets[index];
    slot.status = SocketStatus::Err;
    slot.read_status = SocketReadStatus::NoRead;
}

fn set_socket_write_error(env: &mut Environment, index: usize) {
    let slot = &mut env.mythroad.state.network.sockets[index];
    slot.status = SocketStatus::Err;
    slot.write_status = SocketWriteStatus::NoWrite;
}

#[cfg(all(test, feature = "embedded"))]
mod tests {
    use super::*;
    use crate::{hosted::Host, mem::MutPtr, options::Options, window::Window};
    use std::sync::atomic::AtomicUsize;

    struct DummyHost;
    impl Host for DummyHost {
        fn present_rgb565(&mut self, _: &[u8], _: u32, _: u32) {}
        fn poll_event(&mut self) -> Option<crate::window_types::Event> {
            None
        }
    }

    fn test_env() -> Environment {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../.work-data/tmp/skymrp-network-tests");
        let dir = root.join(format!(
            "{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut package = b"MRPG".to_vec();
        package.extend_from_slice(&232u32.to_le_bytes());
        package.resize(240, 0);
        package[8..12].copy_from_slice(&240u32.to_le_bytes());
        let path = dir.join("net.mrp");
        std::fs::write(&path, package).unwrap();
        let options = Options::default();
        let window = Window::hosted(Box::new(DummyHost), &options);
        let mut env = Environment::with_window(path, options, window).unwrap();
        env.mythroad
            .state
            .mr_state
            .set(&mut env.mem, super::super::MrRunState::Run as u32);
        env
    }

    fn alloc_cstr(env: &mut Environment, s: &str) -> ConstPtr<u8> {
        let mut bytes = s.as_bytes().to_vec();
        bytes.push(0);
        let ptr: MutPtr<u8> = env.mem.alloc(bytes.len() as u32).cast();
        env.mem
            .bytes_at_mut(ptr, bytes.len() as u32)
            .copy_from_slice(&bytes);
        ptr.cast_const()
    }

    fn make_dns_callback(env: &mut Environment) -> (GuestFunction, MutPtr<u32>, MutPtr<u32>) {
        let arg_slot: MutPtr<u32> = env.mem.alloc(4).cast();
        let count_slot: MutPtr<u32> = env.mem.alloc(4).cast();
        env.mem.write(arg_slot, 0xdead_beef);
        env.mem.write(count_slot, 0);
        let words: [u32; 10] = [
            0xe59f3018, // LDR r3, [pc, #24] -> word 8 (arg_slot)
            0xe5830000, // STR r0, [r3]
            0xe59f3014, // LDR r3, [pc, #20] -> word 9 (count_slot)
            0xe5932000, // LDR r2, [r3]
            0xe2822001, // ADD r2, r2, #1
            0xe5832000, // STR r2, [r3]
            0xe3a00000, // MOV r0, #0
            0xe12fff1e, // BX lr
            arg_slot.to_bits(),
            count_slot.to_bits(),
        ];
        let code_ptr: MutPtr<u32> = env.mem.alloc((words.len() * 4) as u32).cast();
        for (i, w) in words.iter().enumerate() {
            env.mem.write(code_ptr + i as u32, *w);
        }
        (
            GuestFunction::from_addr_with_thumb_bit(code_ptr.to_bits()),
            arg_slot,
            count_slot,
        )
    }

    fn wait_for_dns_poll(env: &mut Environment, count_slot: MutPtr<u32>, expected_count: u32) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            poll_dns_callbacks(env).unwrap();
            if env.mem.read(count_slot) >= expected_count {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!(
            "timed out waiting for async DNS callback (count={}, expected={})",
            env.mem.read(count_slot),
            expected_count
        );
    }

    #[test]
    fn dns_ipv4_literal_async_waiting_poll_and_negative_cache() {
        let mut env = test_env();
        let (cb, arg_slot, count_slot) = make_dns_callback(&mut env);

        // 1. IPv4 literal returns immediately without spawning a thread or invoking callback.
        let ip_str = alloc_cstr(&mut env, "192.168.10.20");
        let ret = mr_get_host_by_name(&mut env, ip_str, cb);
        assert_eq!(ret as u32, u32::from_be_bytes([192, 168, 10, 20]));
        assert_eq!(env.mem.read(count_slot), 0);

        // 2. Async success: returns MR_WAITING immediately, then delivers IP on poll.
        fn ok_resolver(_: &str) -> Option<[u8; 4]> {
            Some([10, 20, 30, 40])
        }
        fn panic_resolver(_: &str) -> Option<[u8; 4]> {
            panic!("resolver must not be called on cache hit");
        }
        let ok_host = format!("ok-{}.example.test", std::process::id());
        let ok_ptr = alloc_cstr(&mut env, &ok_host);
        let ret = mr_get_host_by_name_inner(&mut env, ok_ptr, cb, ok_resolver);
        assert_eq!(ret, MrResult::Waiting as i32);
        wait_for_dns_poll(&mut env, count_slot, 1);
        assert_eq!(env.mem.read(count_slot), 1);
        assert_eq!(env.mem.read(arg_slot), u32::from_be_bytes([10, 20, 30, 40]));

        // Positive cache hit returns IP immediately without invoking resolver or callback.
        let cached_ret = mr_get_host_by_name_inner(&mut env, ok_ptr, cb, panic_resolver);
        assert_eq!(cached_ret as u32, u32::from_be_bytes([10, 20, 30, 40]));
        assert_eq!(env.mem.read(count_slot), 1);

        // 3. Async failure: returns MR_WAITING, delivers MR_FAILED (-1) on poll,
        // and subsequent repeat calls hit negative cache in 0 ms returning MR_FAILED.
        fn fail_resolver(_: &str) -> Option<[u8; 4]> {
            None
        }
        let dead_host = format!("freeads-{}.51mrp.invalid", std::process::id());
        let dead_ptr = alloc_cstr(&mut env, &dead_host);
        let ret = mr_get_host_by_name_inner(&mut env, dead_ptr, cb, fail_resolver);
        assert_eq!(ret, MrResult::Waiting as i32);
        wait_for_dns_poll(&mut env, count_slot, 2);
        assert_eq!(env.mem.read(count_slot), 2);
        assert_eq!(env.mem.read(arg_slot) as i32, MrResult::Failed as i32);

        // Repeat call hits negative cache immediately (panics if resolver were called).
        let neg_ret = mr_get_host_by_name_inner(&mut env, dead_ptr, cb, panic_resolver);
        assert_eq!(neg_ret, MrResult::Failed as i32);
        assert_eq!(env.mem.read(count_slot), 2);

        // 4. Null callback resolves synchronously and populates negative cache.
        let sync_host = format!("sync-dead-{}.51mrp.invalid", std::process::id());
        let sync_ptr = alloc_cstr(&mut env, &sync_host);
        let null_cb = GuestFunction::from_addr_with_thumb_bit(0);
        let sync_ret = mr_get_host_by_name_inner(&mut env, sync_ptr, null_cb, fail_resolver);
        assert_eq!(sync_ret, MrResult::Failed as i32);
        let sync_cached = mr_get_host_by_name_inner(&mut env, sync_ptr, null_cb, panic_resolver);
        assert_eq!(sync_cached, MrResult::Failed as i32);
    }

    #[test]
    fn nonblock_connect_returns_waiting_and_completes_without_blocking() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().unwrap().port();
        let accept_thread = std::thread::spawn(move || {
            let _ = listener.accept();
        });

        let mut env = test_env();
        let sock = mr_socket(&mut env, MR_SOCK_STREAM, libc::netdb::IPPROTO_TCP);
        assert!(sock >= 0);

        let ip = u32::from_be_bytes([127, 0, 0, 1]);
        let started = Instant::now();
        let first = mr_connect(&mut env, sock, ip, port, MR_SOCKET_NONBLOCK);
        assert_eq!(first, MrResult::Waiting as i32, "MR_SOCKET_NONBLOCK must return MR_WAITING");
        assert!(started.elapsed() < Duration::from_millis(200), "non-blocking connect must return immediately");

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut connected = false;
        while Instant::now() < deadline {
            let status = mr_connect(&mut env, sock, ip, port, MR_SOCKET_NONBLOCK);
            if status == MrResult::Success as i32 {
                connected = true;
                break;
            }
            assert_eq!(status, MrResult::Waiting as i32);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(connected, "async non-blocking connect did not complete");
        assert_eq!(mr_close_socket(&mut env, sock), MrResult::Success as i32);
        let _ = accept_thread.join();
    }

    #[test]
    fn mr_get_socket_state_tracks_async_connect_and_mr_recv_detects_eof() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().unwrap().port();
        let accept_thread = std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                drop(stream);
            }
        });

        let mut env = test_env();
        assert_eq!(
            crate::dsm::mr_plat(&mut env, 1001, 99),
            MrResult::Failed as i32
        );

        let sock = mr_socket(&mut env, MR_SOCK_STREAM, libc::netdb::IPPROTO_TCP);
        assert!(sock >= 0);

        let ip = u32::from_be_bytes([127, 0, 0, 1]);
        assert_eq!(
            mr_connect(&mut env, sock, ip, port, MR_SOCKET_NONBLOCK),
            MrResult::Waiting as i32
        );

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut connected = false;
        while Instant::now() < deadline {
            let st = crate::dsm::mr_plat(&mut env, 1001, sock as u32);
            if st == MrResult::Success as i32 {
                connected = true;
                break;
            }
            assert_eq!(st, MrResult::Waiting as i32);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(connected, "mr_plat(1001) did not observe connected state");
        let _ = accept_thread.join();

        let rx_buf = env.mem.alloc(16);
        let eof_deadline = Instant::now() + Duration::from_secs(1);
        let mut saw_eof = false;
        while Instant::now() < eof_deadline {
            let n = mr_recv(&mut env, sock, rx_buf, 16);
            if n == MrResult::Failed as i32 {
                saw_eof = true;
                break;
            }
            assert_eq!(n, 0);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(saw_eof, "mr_recv must return MR_FAILED (-1) on TCP EOF");
        assert_eq!(
            crate::dsm::mr_plat(&mut env, 1001, sock as u32),
            MrResult::Failed as i32
        );
        assert_eq!(mr_close_socket(&mut env, sock), MrResult::Success as i32);
    }

    #[test]
    fn wifi_available_and_expanded_socket_pool_and_connect_wakeup() {
        let mut env = test_env();
        assert_eq!(
            crate::dsm::mr_plat(&mut env, 1327, 0),
            MrResult::Success as i32,
            "MR_WIFI_AVAILABLE must report MR_SUCCESS so games use Wi-Fi throughput"
        );

        let mut socks = Vec::new();
        for _ in 0..12 {
            let s = mr_socket(&mut env, MR_SOCK_STREAM, libc::netdb::IPPROTO_TCP);
            assert!(s >= 0, "socket pool must support >8 concurrent sockets");
            socks.push(s);
        }

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().unwrap().port();
        let accept_thread = std::thread::spawn(move || {
            let _ = listener.accept();
        });

        let sock = socks[0];
        let ip = u32::from_be_bytes([127, 0, 0, 1]);
        assert_eq!(
            mr_connect(&mut env, sock, ip, port, MR_SOCKET_NONBLOCK),
            MrResult::Waiting as i32
        );
        assert!(env.mythroad.state.network.has_in_flight_network());

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && !env.mythroad.state.network.has_pending_network_events() {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            env.mythroad.state.network.has_pending_network_events(),
            "completed async connect must signal immediate event-loop wakeup"
        );
        poll_dns_callbacks(&mut env).unwrap();
        assert!(!env.mythroad.state.network.has_pending_network_events());
        assert!(!env.mythroad.state.network.has_in_flight_network());
        assert_eq!(
            crate::dsm::mr_plat(&mut env, 1001, sock as u32),
            MrResult::Success as i32
        );

        for s in socks {
            assert_eq!(mr_close_socket(&mut env, s), MrResult::Success as i32);
        }
        let _ = accept_thread.join();
    }
}
