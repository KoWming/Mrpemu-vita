/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! - [Beej's Guide to Network Programming](https://beej.us/guide/bgnet/html/index-wide.html)

use crate::libc::posix_io::{close, find_or_create_socket, is_socket, FileDescriptor};
use crate::libc::time::timeval;
use crate::mem::{
    guest_size_of, ConstPtr, ConstVoidPtr, GuestUSize, MutPtr, MutVoidPtr, Ptr, SafeRead,
};
use crate::Environment;

use crate::abi::DotDotDot;
use crate::libc::netdb::{socklen_t, IPPROTO_TCP, IPPROTO_UDP};
use std::collections::{HashMap, HashSet};
use std::io;
use std::io::{Read, Write};
use std::net::{SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::time::{Duration, Instant};

pub const AF_INET: i32 = 2;
pub const SOCK_STREAM: i32 = 1;
pub const SOCK_DGRAM: i32 = 2;

const SOL_SOCKET: i32 = 0xffff;
const SO_DEBUG: i32 = 0x1;
const SO_REUSEADDR: i32 = 0x4;
const SO_KEEPALIVE: i32 = 0x8;
const SO_BROADCAST: i32 = 0x20;
const SO_ERROR: i32 = 0x1007;
const TCP_NODELAY: i32 = 1;
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const MAX_EINTR_RETRIES: usize = 3;

#[allow(non_camel_case_types)]
pub type sa_family_t = u8;

const FD_SETSIZE: i32 = 1024;

#[derive(Copy, Clone, Debug)]
#[repr(C, packed)]
#[allow(non_camel_case_types)]
pub struct sockaddr {
    sa_len: u8,
    sa_family: sa_family_t,
    sa_data: [u8; 14],
}
unsafe impl SafeRead for sockaddr {}
impl sockaddr {
    /// Makes an IPv4 sockaddr from 4 bytes for ip and a port.
    ///
    /// Port is expected to be native endian and
    /// will be converted to big endian internally.
    pub fn from_ipv4_parts(octets: [u8; 4], port: u16) -> Self {
        let mut addr = sockaddr {
            sa_len: 16,
            sa_family: AF_INET as u8,
            sa_data: [0; 14],
        };
        addr.sa_data[0..2].copy_from_slice(&port.to_be_bytes());
        addr.sa_data[2..6].copy_from_slice(&octets);
        addr
    }
    /// Returns 4 bytes for ip and a port.
    ///
    /// Port is returned in the native endian format.
    pub fn to_ipv4_parts(self) -> ([u8; 4], u16) {
        if (self.sa_len != 16 && self.sa_len != 0) || self.sa_family != AF_INET as u8 {
            log!(
                "Warning: sockaddr unexpected sa_len={} sa_family={}, decoding IPv4 best-effort",
                self.sa_len,
                self.sa_family
            );
        }
        let port = u16::from_be_bytes([self.sa_data[0], self.sa_data[1]]);
        let ip = [
            self.sa_data[2],
            self.sa_data[3],
            self.sa_data[4],
            self.sa_data[5],
        ];
        (ip, port)
    }
    fn try_from_sockaddr_v4(addr: &SocketAddr) -> Option<Self> {
        match addr {
            SocketAddr::V4(ipv4addr) => {
                Some(sockaddr::from_ipv4_parts(ipv4addr.ip().octets(), ipv4addr.port()))
            }
            SocketAddr::V6(_) => {
                log!("Warning: non-IPv4 socket address {addr:?} is unsupported");
                None
            }
        }
    }
    pub fn to_sockaddr_v4(self) -> SocketAddrV4 {
        let (ip, port) = self.to_ipv4_parts();
        SocketAddrV4::new(ip.into(), port)
    }
}

#[derive(Copy, Clone, Debug)]
#[repr(C, packed)]
#[allow(non_camel_case_types)]
pub struct fd_set {
    // 32 4-byte ints should be enough for 1024 file descriptors
    fds_bits: [i32; 32],
}
unsafe impl SafeRead for fd_set {}

struct SocketHostObject {
    /// Type of the socket, [SOCK_STREAM] for TCP or [SOCK_DGRAM] for UDP
    type_: i32,
    /// Set of options
    options: HashSet<i32>,
    /// TCP socket which is yet to be connected
    tcp_listener: Option<TcpListener>,
    /// TCP socket which was connected on host, but not (yet) on the guest side
    pending_tcp_stream: Option<TcpStream>,
    /// Already connected TCP socket
    tcp_stream: Option<TcpStream>,
    /// UDP socket
    udp_socket: Option<UdpSocket>,
}

#[derive(Default)]
pub struct State {
    sockets: HashMap<i32, SocketHostObject>,
}
impl State {
    fn get(env: &Environment) -> &Self {
        &env.libc_state.socket
    }
    fn get_mut(env: &mut Environment) -> &mut Self {
        &mut env.libc_state.socket
    }
}

pub(crate) fn socket(
    env: &mut Environment,
    domain: i32,
    type_: i32,
    protocol: i32,
) -> FileDescriptor {
    if domain != AF_INET {
        log!("Warning: socket() unsupported domain={domain}, returning -1");
        return -1;
    }
    if type_ != SOCK_STREAM && type_ != SOCK_DGRAM {
        log!("Warning: socket() unsupported type={type_}, returning -1");
        return -1;
    }
    if protocol != IPPROTO_TCP && protocol != IPPROTO_UDP && protocol != 0 {
        log!("Warning: socket() unsupported protocol={protocol}, returning -1");
        return -1;
    }

    let fd = find_or_create_socket(env);
    if fd < 0 {
        log!("Warning: socket() failed to allocate guest descriptor");
        return -1;
    }
    if State::get(env).sockets.contains_key(&fd) {
        log!("Warning: socket() reused existing socket fd={fd}, overwriting slot");
    }
    let host_object = SocketHostObject {
        type_,
        options: Default::default(),
        tcp_listener: None,
        pending_tcp_stream: None,
        tcp_stream: None,
        udp_socket: None,
    };
    State::get_mut(env).sockets.insert(fd, host_object);

    log_dbg!("socket({}, {}, {}) => {}", domain, type_, protocol, fd);
    fd
}

fn ioctl(env: &mut Environment, fd: i32, request: u32, _args: DotDotDot) -> i32 {
    if !is_socket(env, fd) {
        log!("Warning: ioctl({fd}, {request:#x}) on non-socket => -1");
        return -1;
    }
    log!("TODO: ioctl({} (socket), {:#x?}, ...) => -1", fd, request);
    -1
}

fn getsockopt(
    env: &mut Environment,
    socket: i32,
    level: i32,
    option_name: i32,
    option_value: MutVoidPtr,
    option_len: MutPtr<socklen_t>,
) -> i32 {
    log_dbg!(
        "getsockopt({}, {:#x}, {:#x}, {:?}, {:?})",
        socket,
        level,
        option_name,
        option_value,
        option_len
    );

    if option_value.is_null() || option_len.is_null() {
        log!("Warning: getsockopt({socket}) null pointer argument => -1");
        return -1;
    }
    if level != SOL_SOCKET || option_name != SO_ERROR {
        log!(
            "Warning: getsockopt({socket}, level={level:#x}, opt={option_name:#x}) unsupported => -1"
        );
        return -1;
    }

    let option_len_val = env.mem.read(option_len);
    if option_len_val < 4 {
        log!("Warning: getsockopt({socket}) option_len={option_len_val} < 4 => -1");
        return -1;
    }

    let err_code = State::get(env)
        .sockets
        .get(&socket)
        .and_then(|s| s.tcp_stream.as_ref())
        .and_then(|stream| stream.take_error().ok().flatten())
        .map(|err| err.raw_os_error().unwrap_or(54))
        .unwrap_or(0);

    let option_value: MutPtr<i32> = option_value.cast();
    env.mem.write(option_value, err_code);
    env.mem.write(option_len, 4);

    0 // Success
}

fn setsockopt(
    env: &mut Environment,
    socket: i32,
    level: i32,
    option_name: i32,
    option_value: ConstVoidPtr,
    option_len: socklen_t,
) -> i32 {
    log_dbg!(
        "setsockopt({}, {:#x}, {:#x}, {:?}, {})",
        socket,
        level,
        option_name,
        option_value,
        option_len
    );

    if option_name == SO_DEBUG {
        log!(
            "Warning: Ignore setsockopt SO_DEBUG at level {} for socket {} => -1",
            level,
            socket
        );
        return -1;
    }

    if option_value.is_null() || option_len < guest_size_of::<i32>() {
        log!("Warning: setsockopt({socket}) invalid option buffer/len={option_len} => -1");
        return -1;
    }

    let Some(type_) = State::get(env).sockets.get(&socket).map(|s| s.type_) else {
        return -1;
    };
    if type_ != SOCK_STREAM && type_ != SOCK_DGRAM {
        log!("Warning: setsockopt({socket}) invalid socket type={type_} => -1");
        return -1;
    }

    let tmp: ConstPtr<i32> = option_value.cast();
    let val = env.mem.read(tmp);

    if level == IPPROTO_TCP && option_name == TCP_NODELAY {
        if let Some(sock) = State::get_mut(env).sockets.get_mut(&socket) {
            if let Some(ref stream) = sock.tcp_stream {
                let _ = stream.set_nodelay(val != 0);
            }
        }
        return 0;
    }

    if level != SOL_SOCKET {
        log!(
            "Warning: setsockopt({socket}, level={level:#x}, opt={option_name:#x}) unsupported => -1"
        );
        return -1;
    }

    match option_name {
        SO_REUSEADDR | SO_BROADCAST | SO_KEEPALIVE => {
            if let Some(sock) = State::get_mut(env).sockets.get_mut(&socket) {
                if val != 0 {
                    sock.options.insert(option_name);
                } else {
                    sock.options.remove(&option_name);
                }
                if option_name == SO_BROADCAST {
                    if let Some(ref udp) = sock.udp_socket {
                        let _ = udp.set_broadcast(val != 0);
                    }
                }
            }
            0
        }
        _ => {
            log!(
                "Warning: setsockopt({socket}, SOL_SOCKET, opt={option_name:#x}, val={val}) unsupported => -1"
            );
            -1
        }
    }
}

fn getsockname(
    env: &mut Environment,
    socket: i32,
    address: MutPtr<sockaddr>,
    address_len: MutPtr<socklen_t>,
) -> i32 {
    if address.is_null() || address_len.is_null() {
        return -1;
    }
    if env.mem.read(address_len) < guest_size_of::<sockaddr>() {
        return -1;
    }
    let Some(socket_host_object) = State::get(env).sockets.get(&socket) else {
        return -1;
    };

    let local_addr = match socket_host_object.type_ {
        SOCK_DGRAM => socket_host_object
            .udp_socket
            .as_ref()
            .and_then(|u| u.local_addr().ok()),
        SOCK_STREAM => socket_host_object
            .tcp_stream
            .as_ref()
            .and_then(|s| s.local_addr().ok())
            .or_else(|| {
                socket_host_object
                    .tcp_listener
                    .as_ref()
                    .and_then(|l| l.local_addr().ok())
            }),
        other => {
            log!("Warning: getsockname({socket}) unsupported socket type={other}");
            None
        }
    };
    let Some(local_guest_addr) = local_addr.and_then(|a| sockaddr::try_from_sockaddr_v4(&a)) else {
        return -1;
    };
    env.mem.write(address, local_guest_addr);
    env.mem.write(address_len, guest_size_of::<sockaddr>());

    0 // Success
}

fn bind(
    env: &mut Environment,
    socket: i32,
    address: ConstPtr<sockaddr>,
    address_len: socklen_t,
) -> i32 {
    if address.is_null() || address_len < guest_size_of::<sockaddr>() {
        log!("Warning: bind({socket}) invalid address or len={address_len} => -1");
        return -1;
    }
    let Some((type_, options, has_listener, has_udp)) =
        State::get(env).sockets.get(&socket).map(|s| {
            (
                s.type_,
                s.options.clone(),
                s.tcp_listener.is_some(),
                s.udp_socket.is_some(),
            )
        })
    else {
        return -1;
    };
    if type_ != SOCK_STREAM && type_ != SOCK_DGRAM {
        log!("Warning: bind({socket}) unsupported socket type={type_} => -1");
        return -1;
    }

    let sockaddr_val = env.mem.read(address);
    log_dbg!(
        "bind({}, {:?} ({:?}), {})",
        socket,
        address,
        sockaddr_val,
        address_len
    );

    let socket_address = sockaddr_val.to_sockaddr_v4();
    let type_str = if type_ == SOCK_STREAM { "TCP" } else { "UDP" };
    log_dbg!("bind: {} socket address {:?}", type_str, socket_address);

    match type_ {
        SOCK_STREAM => {
            if has_listener {
                log!("Warning: bind({socket}) TCP listener already bound => -1");
                return -1;
            }
            let Ok(host_socket) = TcpListener::bind(socket_address) else {
                log!("Warning: bind({socket}) TcpListener::bind({socket_address:?}) failed => -1");
                return -1;
            };
            if let Err(e) = host_socket.set_nonblocking(true) {
                log!("Warning: bind({socket}) TCP set_nonblocking failed: {e} => -1");
                return -1;
            }
            if let Some(sock) = State::get_mut(env).sockets.get_mut(&socket) {
                sock.tcp_listener = Some(host_socket);
            } else {
                return -1;
            }
        }
        SOCK_DGRAM => {
            if has_udp {
                log!("Warning: bind({socket}) UDP socket already bound => -1");
                return -1;
            }
            let Ok(host_socket) = UdpSocket::bind(socket_address) else {
                log!("Warning: bind({socket}) UdpSocket::bind({socket_address:?}) failed => -1");
                return -1;
            };
            if let Err(e) = host_socket.set_nonblocking(true) {
                log!("Warning: bind({socket}) UDP set_nonblocking failed: {e} => -1");
                return -1;
            }
            for option in options {
                if option == SO_BROADCAST {
                    let _ = host_socket.set_broadcast(true);
                }
            }
            if let Some(sock) = State::get_mut(env).sockets.get_mut(&socket) {
                sock.udp_socket = Some(host_socket);
            } else {
                return -1;
            }
        }
        _ => return -1,
    }

    0 // Success
}

fn listen(env: &mut Environment, socket: i32, backlog: i32) -> i32 {
    let Some(socket_host_object) = State::get(env).sockets.get(&socket) else {
        return -1;
    };
    let type_ = socket_host_object.type_;
    if type_ != SOCK_STREAM {
        log!("Warning: listen({socket}) on non-SOCK_STREAM socket (type={type_}) => -1");
        return -1;
    }

    log!(
        "Warning: listen(socket: {}, backlog: {}), ignoring",
        socket,
        backlog
    );
    0 // Success
}

fn connect(
    env: &mut Environment,
    socket: i32,
    address: ConstPtr<sockaddr>,
    address_len: socklen_t,
) -> i32 {
    if address.is_null() || address_len < guest_size_of::<sockaddr>() {
        log!("Warning: connect({socket}) invalid address or len={address_len} => -1");
        return -1;
    }
    let sockaddr_val = env.mem.read(address);
    log_dbg!(
        "connect({:?} ({:?}), {})",
        address,
        sockaddr_val,
        address_len
    );

    connect_sockaddr(env, socket, sockaddr_val)
}

/// Apply low-latency / throughput socket options (`TCP_NODELAY`, and larger
/// receive/send buffers on PS Vita `SceNet`) to a connected TCP stream.
pub(crate) fn configure_connected_tcp_stream(stream: &TcpStream) {
    if let Err(e) = stream.set_nodelay(true) {
        log_dbg!("socket: set_nodelay(true) ignored: {e}");
    }
    #[cfg(target_os = "vita")]
    {
        use std::ffi::{c_int, c_uint, c_void};
        use std::os::fd::AsRawFd;

        const VITA_SOL_SOCKET: c_int = 0xffff;
        const VITA_SO_SNDBUF: c_int = 0x1001;
        const VITA_SO_RCVBUF: c_int = 0x1002;
        const RCVBUF_BYTES: c_int = 32 * 1024;
        const SNDBUF_BYTES: c_int = 16 * 1024;

        extern "C" {
            fn setsockopt(
                sockfd: c_int,
                level: c_int,
                optname: c_int,
                optval: *const c_void,
                optlen: c_uint,
            ) -> c_int;
        }
        let fd = stream.as_raw_fd();
        unsafe {
            let _ = setsockopt(
                fd,
                VITA_SOL_SOCKET,
                VITA_SO_RCVBUF,
                (&RCVBUF_BYTES as *const c_int).cast(),
                std::mem::size_of::<c_int>() as c_uint,
            );
            let _ = setsockopt(
                fd,
                VITA_SOL_SOCKET,
                VITA_SO_SNDBUF,
                (&SNDBUF_BYTES as *const c_int).cast(),
                std::mem::size_of::<c_int>() as c_uint,
            );
        }
    }
}

pub(crate) fn connect_sockaddr(env: &mut Environment, socket: i32, sockaddr_val: sockaddr) -> i32 {
    let Some(socket_host_object) = State::get(env).sockets.get(&socket) else {
        return -1;
    };
    let type_ = socket_host_object.type_;
    if type_ != SOCK_STREAM {
        log!("Warning: connect({socket}) called on non-SOCK_STREAM socket (type={type_}), returning -1");
        return -1;
    }

    let socket_address = sockaddr_val.to_sockaddr_v4();
    log_dbg!("connect: socket address {:?}", socket_address);

    if socket_host_object.tcp_stream.is_some() {
        log!("Warning: connect({socket}) called on already-connected socket, returning -1");
        return -1;
    }
    log!(
        "connect: begin blocking connect to {:?}, timeout {:?}",
        socket_address,
        DEFAULT_CONNECT_TIMEOUT
    );
    let start = Instant::now();
    let host_stream = match connect_tcp_nonblocking(socket_address, DEFAULT_CONNECT_TIMEOUT) {
        Ok(stream) => {
            log!(
                "connect: connected to {:?} after {:?}",
                socket_address,
                start.elapsed()
            );
            stream
        }
        Err(error) => {
            log!(
                "connect: failed to connect to {:?} after {:?}: {}",
                socket_address,
                start.elapsed(),
                error
            );
            return -1;
        }
    };
    let Some(sock) = State::get_mut(env).sockets.get_mut(&socket) else {
        return -1;
    };
    sock.tcp_stream = Some(host_stream);

    0 // Success
}

/// Install an already-connected non-blocking host `TcpStream` completed by an
/// asynchronous Mythroad `MR_SOCKET_NONBLOCK` connect worker.
pub(crate) fn install_connected_stream(
    env: &mut Environment,
    socket: i32,
    host_stream: TcpStream,
) -> bool {
    let Some(obj) = State::get_mut(env).sockets.get_mut(&socket) else {
        return false;
    };
    obj.tcp_stream = Some(host_stream);
    true
}

/// Connect an IPv4 TCP socket with an explicit timeout, returning it ready for
/// non-blocking `mr_send`/`mr_recv` with `TCP_NODELAY` and tuned buffers.
#[cfg(not(target_os = "vita"))]
pub(crate) fn connect_tcp_nonblocking(addr: SocketAddrV4, timeout: Duration) -> io::Result<TcpStream> {
    let stream = TcpStream::connect_timeout(&SocketAddr::V4(addr), timeout)?;
    configure_connected_tcp_stream(&stream);
    stream.set_nonblocking(true)?;
    Ok(stream)
}

#[cfg(target_os = "vita")]
pub(crate) fn connect_tcp_nonblocking(addr: SocketAddrV4, timeout: Duration) -> io::Result<TcpStream> {
    use std::ffi::{c_int, c_short, c_uint, c_void};
    use std::os::fd::FromRawFd;

    const VITA_AF_INET: c_int = 2;
    const VITA_SOCK_STREAM: c_int = 1;
    const VITA_SOL_SOCKET: c_int = 0xffff;
    const VITA_SO_KEEPALIVE: c_int = 0x0008;
    const VITA_SO_SNDBUF: c_int = 0x1001;
    const VITA_SO_RCVBUF: c_int = 0x1002;
    const VITA_SO_ERROR: c_int = 0x1007;
    const VITA_SO_NBIO: c_int = 0x1100;
    const VITA_RCVBUF_BYTES: c_int = 32 * 1024;
    const VITA_SNDBUF_BYTES: c_int = 16 * 1024;
    const VITA_POLLOUT: c_short = 4;
    const VITA_POLLERR: c_short = 8;
    const VITA_POLLHUP: c_short = 16;
    const VITA_EINTR: i32 = 4;
    const VITA_EAGAIN: i32 = 11;
    const VITA_EINPROGRESS: i32 = 119;
    const VITA_EALREADY: i32 = 120;
    const VITA_EISCONN: i32 = 127;
    const BSD_EAGAIN: i32 = 35;
    const BSD_EINPROGRESS: i32 = 36;
    const BSD_EISCONN: i32 = 56;

    #[repr(C)]
    struct VitaSockAddrIn {
        sin_len: u8,
        sin_family: u8,
        sin_port: u16,
        sin_addr: [u8; 4],
        sin_vport: u16,
        sin_zero: [u8; 6],
    }

    #[repr(C)]
    struct VitaPollFd {
        fd: c_int,
        events: c_short,
        revents: c_short,
    }

    extern "C" {
        fn socket(domain: c_int, type_: c_int, protocol: c_int) -> c_int;
        fn connect(sockfd: c_int, addr: *const c_void, addrlen: c_uint) -> c_int;
        fn setsockopt(
            sockfd: c_int,
            level: c_int,
            optname: c_int,
            optval: *const c_void,
            optlen: c_uint,
        ) -> c_int;
        fn getsockopt(
            sockfd: c_int,
            level: c_int,
            optname: c_int,
            optval: *mut c_void,
            optlen: *mut c_uint,
        ) -> c_int;
        fn poll(fds: *mut VitaPollFd, nfds: c_uint, timeout: c_int) -> c_int;
        fn close(fd: c_int) -> c_int;
    }

    struct FdGuard(c_int);
    impl FdGuard {
        fn into_raw(self) -> c_int {
            let fd = self.0;
            std::mem::forget(self);
            fd
        }
    }
    impl Drop for FdGuard {
        fn drop(&mut self) {
            if self.0 >= 0 {
                unsafe {
                    let _ = close(self.0);
                }
            }
        }
    }

    if timeout.is_zero() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cannot set a 0 duration timeout",
        ));
    }

    let raw_fd = unsafe { socket(VITA_AF_INET, VITA_SOCK_STREAM, 0) };
    if raw_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let guard = FdGuard(raw_fd);

    let set_nbio = |fd: c_int, enabled: bool| -> io::Result<()> {
        let val: c_int = if enabled { 1 } else { 0 };
        let rc = unsafe {
            setsockopt(
                fd,
                VITA_SOL_SOCKET,
                VITA_SO_NBIO,
                (&val as *const c_int).cast(),
                std::mem::size_of::<c_int>() as c_uint,
            )
        };
        if rc < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    };

    let enable_keepalive = |fd: c_int| {
        let val: c_int = 1;
        unsafe {
            let _ = setsockopt(
                fd,
                VITA_SOL_SOCKET,
                VITA_SO_KEEPALIVE,
                (&val as *const c_int).cast(),
                std::mem::size_of::<c_int>() as c_uint,
            );
        }
    };

    let finish_connected = |guard: FdGuard| -> TcpStream {
        enable_keepalive(guard.0);
        // Socket is already non-blocking (`SO_NBIO=1`); keep it non-blocking to avoid a
        // redundant `SO_NBIO=0 -> SO_NBIO=1` setsockopt round-trip.
        let stream = unsafe { TcpStream::from_raw_fd(guard.into_raw()) };
        if let Err(e) = stream.set_nodelay(true) {
            log_dbg!("socket: set_nodelay(true) ignored: {e}");
        }
        stream
    };

    // Tune receive/send buffer sizes before SYN handshake so the advertised TCP window
    // starts large for in-game asset downloads while staying well inside SceNet's pool.
    unsafe {
        let _ = setsockopt(
            guard.0,
            VITA_SOL_SOCKET,
            VITA_SO_RCVBUF,
            (&VITA_RCVBUF_BYTES as *const c_int).cast(),
            std::mem::size_of::<c_int>() as c_uint,
        );
        let _ = setsockopt(
            guard.0,
            VITA_SOL_SOCKET,
            VITA_SO_SNDBUF,
            (&VITA_SNDBUF_BYTES as *const c_int).cast(),
            std::mem::size_of::<c_int>() as c_uint,
        );
    }

    set_nbio(guard.0, true)?;

    let sin = VitaSockAddrIn {
        sin_len: std::mem::size_of::<VitaSockAddrIn>() as u8,
        sin_family: VITA_AF_INET as u8,
        sin_port: addr.port().to_be(),
        sin_addr: addr.ip().octets(),
        sin_vport: 0,
        sin_zero: [0; 6],
    };

    let rc = unsafe {
        connect(
            guard.0,
            (&sin as *const VitaSockAddrIn).cast(),
            std::mem::size_of::<VitaSockAddrIn>() as c_uint,
        )
    };
    if rc == 0 {
        return Ok(finish_connected(guard));
    }

    let err = io::Error::last_os_error();
    match err.raw_os_error() {
        Some(VITA_EAGAIN | VITA_EINPROGRESS | VITA_EALREADY) => {}
        Some(VITA_EISCONN) => {
            return Ok(finish_connected(guard));
        }
        _ => return Err(err),
    }

    let start = Instant::now();
    loop {
        let elapsed = start.elapsed();
        if elapsed >= timeout {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "connection timed out",
            ));
        }
        let rem_ms = (timeout - elapsed)
            .as_millis()
            .clamp(1, c_int::MAX as u128) as c_int;
        let mut pfd = VitaPollFd {
            fd: guard.0,
            events: VITA_POLLOUT,
            revents: 0,
        };
        let prc = unsafe { poll(&mut pfd, 1, rem_ms) };
        if prc < 0 {
            let perr = io::Error::last_os_error();
            if perr.raw_os_error() == Some(VITA_EINTR) {
                continue;
            }
            return Err(perr);
        }
        if prc == 0 {
            continue;
        }

        let mut so_err: c_int = 0;
        let mut optlen: c_uint = std::mem::size_of::<c_int>() as c_uint;
        let grc = unsafe {
            getsockopt(
                guard.0,
                VITA_SOL_SOCKET,
                VITA_SO_ERROR,
                (&mut so_err as *mut c_int).cast(),
                &mut optlen,
            )
        };
        if grc < 0 {
            return Err(io::Error::last_os_error());
        }

        if so_err == 0 || so_err == VITA_EISCONN || so_err == BSD_EISCONN {
            if pfd.revents & (VITA_POLLERR | VITA_POLLHUP) != 0 && so_err == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionRefused,
                    "socket hung up during TCP handshake",
                ));
            }
            return Ok(finish_connected(guard));
        }
        if matches!(
            so_err,
            VITA_EAGAIN | VITA_EINPROGRESS | BSD_EAGAIN | BSD_EINPROGRESS
        ) {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        return Err(io::Error::new(
            io::ErrorKind::ConnectionRefused,
            format!("TCP connect failed (SO_ERROR={so_err})"),
        ));
    }
}

fn select(
    env: &mut Environment,
    n_fds: i32,
    read_fds: MutPtr<fd_set>,
    write_fds: MutPtr<fd_set>,
    error_fds: MutPtr<fd_set>,
    timeout: MutPtr<timeval>,
) -> crate::abi::CallResult<i32> {
    if !(0..=FD_SETSIZE).contains(&n_fds) {
        return Ok(-1);
    }

    if n_fds == 0 {
        if timeout.is_null() {
            return Ok(0);
        }
        let timeval = env.mem.read(timeout);
        let secs = u64::try_from(timeval.tv_sec).unwrap_or(0);
        let micros = u64::try_from(timeval.tv_usec).unwrap_or(0);
        let duration = Duration::from_secs(secs) + Duration::from_micros(micros);
        log_dbg!("select() used as sleep for {:?}", duration);
        env.sleep(duration)?;
        return Ok(0);
    }

    let _should_block = if !timeout.is_null() {
        let timeval = env.mem.read(timeout);
        let tv_sec = timeval.tv_sec;
        let tv_usec = timeval.tv_usec;
        if tv_sec == 0 && tv_usec == 0 {
            false
        } else {
            log_dbg!("TODO: Ignore non-zero timeout {:?} in select()", timeval);
            true
        }
    } else {
        true
    };

    let mut count = 0;

    if !read_fds.is_null() {
        let mut read_set = env.mem.read(read_fds);
        log_dbg!("select: read_set before {:?}", read_set);
        count += process_set(env, &mut read_set, n_fds, |env, fd, bits, bit_index| {
            log_dbg!("select: bit set in read_set at fd: {}", fd);
            *bits &= !(1 << bit_index);
            if !is_socket(env, fd) {
                return false;
            }
            let Some(socket_host_object) = State::get(env).sockets.get(&fd) else {
                return false;
            };
            let type_ = socket_host_object.type_;
            match type_ {
                SOCK_DGRAM => {
                    let Some(udp_socket) = socket_host_object.udp_socket.as_ref() else {
                        return false;
                    };
                    let mut buf = [0; 1];
                    match udp_socket.peek(&mut buf) {
                        Ok(received) => {
                            log_dbg!("select: Socket {} peeked {} bytes", fd, received);
                            *bits |= 1 << bit_index;
                            true
                        }
                        Err(ref e)
                            if cfg!(target_os = "windows") && e.raw_os_error() == Some(10040) =>
                        {
                            *bits |= 1 << bit_index;
                            true
                        }
                        Err(ref e)
                            if e.kind() == io::ErrorKind::WouldBlock
                                || e.kind() == io::ErrorKind::Interrupted =>
                        {
                            false
                        }
                        Err(e) => {
                            log!("Warning: select: UDP peek for socket {fd} failed: {e:?}");
                            *bits |= 1 << bit_index;
                            true
                        }
                    }
                }
                SOCK_STREAM => {
                    if socket_host_object.tcp_stream.is_none() {
                        let Some(listener) = socket_host_object.tcp_listener.as_ref() else {
                            return false;
                        };
                        match listener.accept() {
                            Ok((stream, addr)) => {
                                log!("select: New client: {}", addr);
                                if stream.set_nonblocking(true).is_err() {
                                    return false;
                                }
                                if let Some(sock) = State::get_mut(env).sockets.get_mut(&fd) {
                                    sock.pending_tcp_stream = Some(stream);
                                }
                                *bits |= 1 << bit_index;
                                return true;
                            }
                            Err(ref e)
                                if e.kind() == io::ErrorKind::WouldBlock
                                    || e.kind() == io::ErrorKind::Interrupted =>
                            {
                                return false;
                            }
                            Err(e) => {
                                log!("Warning: select: TCP listener accept for {fd} failed: {e}");
                                return false;
                            }
                        }
                    }
                    let Some(stream) = socket_host_object.tcp_stream.as_ref() else {
                        return false;
                    };
                    let mut buf = [0; 1];
                    match stream.peek(&mut buf) {
                        Ok(received) => {
                            log_dbg!("select: received {} bytes (at least)", received);
                            *bits |= 1 << bit_index;
                            true
                        }
                        Err(ref e)
                            if cfg!(target_os = "windows") && e.raw_os_error() == Some(10040) =>
                        {
                            *bits |= 1 << bit_index;
                            true
                        }
                        Err(ref e) if e.kind() == io::ErrorKind::ConnectionReset => {
                            log!("select: Peek for socket {}: ConnectionReset", fd);
                            *bits |= 1 << bit_index;
                            true
                        }
                        Err(ref e)
                            if e.kind() == io::ErrorKind::WouldBlock
                                || e.kind() == io::ErrorKind::Interrupted =>
                        {
                            false
                        }
                        Err(e) => {
                            log!("Warning: select: TCP peek for socket {fd} failed: {e}");
                            *bits |= 1 << bit_index;
                            true
                        }
                    }
                }
                _ => false,
            }
        });
        log_dbg!("select: read_set after {:?}", read_set);
        env.mem.write(read_fds, read_set);
    }

    if !write_fds.is_null() {
        let mut write_set = env.mem.read(write_fds);
        log_dbg!("select: write_set before {:?}", write_set);
        count += process_set(env, &mut write_set, n_fds, |env, fd, bits, bit_index| {
            *bits &= !(1 << bit_index);
            if !is_socket(env, fd) {
                return false;
            }
            let Some(socket_host_object) = State::get(env).sockets.get(&fd) else {
                return false;
            };
            match socket_host_object.type_ {
                SOCK_STREAM => {
                    if socket_host_object.tcp_stream.is_some() {
                        *bits |= 1 << bit_index;
                        true
                    } else {
                        false
                    }
                }
                SOCK_DGRAM => {
                    if socket_host_object.udp_socket.is_some() {
                        *bits |= 1 << bit_index;
                        true
                    } else {
                        false
                    }
                }
                _ => false,
            }
        });
        log_dbg!("select: write_set after {:?}", write_set);
        env.mem.write(write_fds, write_set);
    }

    if !error_fds.is_null() {
        let mut error_set = env.mem.read(error_fds);
        log_dbg!("select: error_set before {:?}", error_set);
        count += process_set(env, &mut error_set, n_fds, |env, fd, bits, bit_index| {
            *bits &= !(1 << bit_index);
            if !is_socket(env, fd) {
                return false;
            }
            let Some(socket_host_object) = State::get(env).sockets.get(&fd) else {
                return false;
            };
            match socket_host_object.type_ {
                SOCK_STREAM => {
                    let Some(stream) = socket_host_object.tcp_stream.as_ref() else {
                        return false;
                    };
                    match stream.take_error() {
                        Ok(None) => false,
                        Ok(Some(error)) => {
                            log!("select: TCP socket {fd} error: {error:?}");
                            *bits |= 1 << bit_index;
                            true
                        }
                        Err(error) => {
                            log!("Warning: select: TCP socket {fd} take_error failed: {error:?}");
                            *bits |= 1 << bit_index;
                            true
                        }
                    }
                }
                SOCK_DGRAM => {
                    let Some(udp) = socket_host_object.udp_socket.as_ref() else {
                        return false;
                    };
                    match udp.take_error() {
                        Ok(None) => false,
                        Ok(Some(_)) | Err(_) => {
                            *bits |= 1 << bit_index;
                            true
                        }
                    }
                }
                _ => false,
            }
        });
        log_dbg!("select: error_set after {:?}", error_set);
        env.mem.write(error_fds, error_set);
    }

    Ok(count)
}

fn process_set<F: Fn(&mut Environment, FileDescriptor, &mut i32, i32) -> bool>(
    env: &mut Environment,
    set: &mut fd_set,
    n_fds: i32,
    process_bit: F,
) -> i32 {
    let mut fds_bits = set.fds_bits;
    let mut count = 0;
    'outer: for (i, bits) in fds_bits.iter_mut().enumerate() {
        for bit_index in 0..32i32 {
            let fd: FileDescriptor = (i as i32) * 32 + bit_index;
            if fd > n_fds {
                break 'outer;
            }
            if (*bits & (1 << bit_index)) != 0 && process_bit(env, fd, bits, bit_index) {
                count += 1;
            }
        }
    }
    set.fds_bits = fds_bits;
    count
}

fn accept(
    env: &mut Environment,
    socket: i32,
    address: MutPtr<sockaddr>,
    address_len: MutPtr<socklen_t>,
) -> FileDescriptor {
    let Some(type_) = State::get(env).sockets.get(&socket).map(|s| s.type_) else {
        return -1;
    };
    if type_ != SOCK_STREAM {
        return -1;
    }

    let pending = State::get_mut(env)
        .sockets
        .get_mut(&socket)
        .and_then(|s| s.pending_tcp_stream.take());
    let accepted = match pending {
        Some(stream) => stream.peer_addr().ok().map(|addr| (stream, addr)),
        None => {
            let Some(listener) = State::get(env)
                .sockets
                .get(&socket)
                .and_then(|s| s.tcp_listener.as_ref())
            else {
                return -1;
            };
            match listener.accept() {
                Ok((stream, addr)) => {
                    if stream.set_nonblocking(true).is_err() {
                        return -1;
                    }
                    configure_connected_tcp_stream(&stream);
                    Some((stream, addr))
                }
                Err(ref e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        || e.kind() == io::ErrorKind::Interrupted =>
                {
                    return -1;
                }
                Err(e) => {
                    log!("Warning: accept({socket}) error: {e}");
                    return -1;
                }
            }
        }
    };

    let Some((stream, addr)) = accepted else {
        return -1;
    };
    let new_fd = find_or_create_socket(env);
    if new_fd < 0 {
        return -1;
    }
    let host_object = SocketHostObject {
        type_: SOCK_STREAM,
        options: Default::default(),
        tcp_listener: None,
        pending_tcp_stream: None,
        tcp_stream: Some(stream),
        udp_socket: None,
    };
    State::get_mut(env).sockets.insert(new_fd, host_object);
    if !address.is_null() && !address_len.is_null() {
        if let Some(peer_guest_addr) = sockaddr::try_from_sockaddr_v4(&addr) {
            if env.mem.read(address_len) >= guest_size_of::<sockaddr>() {
                env.mem.write(address, peer_guest_addr);
                env.mem.write(address_len, guest_size_of::<sockaddr>());
            }
        }
    }
    new_fd
}

pub(crate) fn recv(
    env: &mut Environment,
    socket: i32,
    buffer: MutVoidPtr,
    length: GuestUSize,
    flags: i32,
) -> i32 {
    recvfrom_sockaddr_inner(env, socket, buffer, length, flags, false).0
}

pub(crate) fn recvfrom(
    env: &mut Environment,
    socket: i32,
    buffer: MutVoidPtr,
    length: GuestUSize,
    flags: i32,
    address: MutPtr<sockaddr>,
    address_len: MutPtr<socklen_t>,
) -> i32 {
    log_dbg!(
        "recvfrom({}, {:?}, {}, {}, {:?}, {:?})",
        socket,
        buffer,
        length,
        flags,
        address,
        address_len
    );

    let need_peer = !address.is_null() && !address_len.is_null();
    let (ret, addr) = recvfrom_sockaddr_inner(env, socket, buffer, length, flags, need_peer);
    if ret >= 0 && need_peer {
        if let Some(addr) = addr {
            if env.mem.read(address_len) >= guest_size_of::<sockaddr>() {
                env.mem.write(address, addr);
                env.mem.write(address_len, guest_size_of::<sockaddr>());
            }
        }
    }
    ret
}

pub(crate) fn recvfrom_sockaddr(
    env: &mut Environment,
    socket: i32,
    buffer: MutVoidPtr,
    length: GuestUSize,
    flags: i32,
) -> (i32, Option<sockaddr>) {
    recvfrom_sockaddr_inner(env, socket, buffer, length, flags, true)
}

fn recvfrom_sockaddr_inner(
    env: &mut Environment,
    socket: i32,
    buffer: MutVoidPtr,
    length: GuestUSize,
    flags: i32,
    need_peer_addr: bool,
) -> (i32, Option<sockaddr>) {
    let Some(type_) = State::get(env).sockets.get(&socket).map(|s| s.type_) else {
        log!(
            "Warning: recvfrom({}, ...) failed for unknown socket, returning -1",
            socket
        );
        return (-1, None);
    };
    if type_ != SOCK_STREAM && type_ != SOCK_DGRAM {
        log!("Warning: recvfrom({socket}) unsupported socket type {type_}");
        return (-1, None);
    }

    if flags != 0 {
        log_dbg!("recvfrom: ignoring unsupported flags={flags:#x} on socket {socket}");
    }
    if length == 0 {
        return (0, None);
    }
    if buffer.is_null()
        || buffer
            .to_bits()
            .checked_add(length)
            .is_none_or(|end| end > crate::mem::LINEAR_MEMORY_SIZE)
    {
        log!("Warning: recvfrom({socket}) out-of-bounds buffer ({:?}, {length:#x})", buffer);
        return (-1, None);
    }

    let (num_bytes_read, addr) = match type_ {
        SOCK_DGRAM => {
            if !ensure_udp_bound(env, socket) {
                return (-1, None);
            }
            let Some(udp_socket) = env
                .libc_state
                .socket
                .sockets
                .get(&socket)
                .and_then(|s| s.udp_socket.as_ref())
            else {
                return (-1, None);
            };
            let buf = env.mem.bytes_at_mut(buffer.cast(), length);
            let mut attempt = 0usize;
            let (read, addr) = loop {
                match udp_socket.recv_from(buf) {
                    Ok(n) => break n,
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                        log_dbg!("recvfrom: UDP socket {} would block on receiving.", socket);
                        return (0, None);
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::Interrupted => {
                        attempt += 1;
                        if attempt >= MAX_EINTR_RETRIES {
                            return (0, None);
                        }
                    }
                    Err(e) => {
                        log!("recvfrom: UDP socket {socket} encountered IO error: {e}");
                        return (-1, None);
                    }
                }
            };
            (read, sockaddr::try_from_sockaddr_v4(&addr))
        }
        SOCK_STREAM => {
            let Some(mut tcp_stream) = env
                .libc_state
                .socket
                .sockets
                .get(&socket)
                .and_then(|s| s.tcp_stream.as_ref())
            else {
                log!("Warning: recvfrom({socket}) on unconnected TCP socket, returning -1");
                return (-1, None);
            };
            let buf = env.mem.bytes_at_mut(buffer.cast(), length);
            let mut attempt = 0usize;
            let read = loop {
                match tcp_stream.read(buf) {
                    Ok(0) => {
                        log_dbg!("recvfrom: TCP socket {socket} peer closed connection (EOF) => -1");
                        return (-1, None);
                    }
                    Ok(n) => break n,
                    Err(ref e) if e.kind() == io::ErrorKind::ConnectionReset => {
                        log!("recvfrom: TCP socket {}: ConnectionReset => -1", socket);
                        return (-1, None);
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                        log_dbg!("recvfrom: TCP socket {} would block on receiving.", socket);
                        return (0, None);
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::Interrupted => {
                        attempt += 1;
                        if attempt >= MAX_EINTR_RETRIES {
                            return (0, None);
                        }
                    }
                    Err(e) => {
                        log!("recvfrom: TCP socket {socket} encountered IO error: {e}");
                        return (-1, None);
                    }
                }
            };
            let peer = if need_peer_addr {
                tcp_stream
                    .peer_addr()
                    .ok()
                    .and_then(|addr| sockaddr::try_from_sockaddr_v4(&addr))
            } else {
                None
            };
            (read, peer)
        }
        _ => {
            log!("Warning: recvfrom({socket}) unsupported socket type {type_}");
            return (-1, None);
        }
    };
    log_dbg!(
        "recvfrom: Socket {} received {} bytes from addr {:?}",
        socket,
        num_bytes_read,
        addr
    );
    (num_bytes_read.try_into().unwrap_or(i32::MAX), addr)
}

fn ensure_udp_bound(env: &mut Environment, socket: i32) -> bool {
    let Some(sock) = State::get(env).sockets.get(&socket) else {
        return false;
    };
    if sock.udp_socket.is_some() {
        return true;
    }
    let options = sock.options.clone();
    let Ok(host_socket) = UdpSocket::bind("0.0.0.0:0") else {
        log!("Warning: UdpSocket::bind failed for socket {socket}");
        return false;
    };
    if let Err(e) = host_socket.set_nonblocking(true) {
        log!("Warning: UDP set_nonblocking failed for socket {socket}: {e}");
        return false;
    }
    for option in options {
        if option == SO_BROADCAST {
            let _ = host_socket.set_broadcast(true);
        }
    }
    if let Some(sock) = State::get_mut(env).sockets.get_mut(&socket) {
        sock.udp_socket = Some(host_socket);
        true
    } else {
        false
    }
}

pub(crate) fn send(
    env: &mut Environment,
    socket: i32,
    buffer: MutVoidPtr,
    length: GuestUSize,
    flags: i32,
) -> i32 {
    let Some(type_) = State::get(env).sockets.get(&socket).map(|s| s.type_) else {
        return -1;
    };
    if type_ != SOCK_STREAM {
        log!("Warning: send({socket}) called on non-SOCK_STREAM socket (type={type_}), returning -1");
        return -1;
    }
    if flags != 0 {
        log_dbg!("send: ignoring unsupported flags={flags:#x} on socket {socket}");
    }
    if length == 0 {
        return 0;
    }
    if buffer.is_null()
        || buffer
            .to_bits()
            .checked_add(length)
            .is_none_or(|end| end > crate::mem::LINEAR_MEMORY_SIZE)
    {
        log!("Warning: send({socket}) out-of-bounds buffer ({:?}, {length:#x})", buffer);
        return -1;
    }

    let num_bytes_written = match type_ {
        SOCK_STREAM => {
            let Some(mut tcp_stream) = env
                .libc_state
                .socket
                .sockets
                .get(&socket)
                .and_then(|s| s.tcp_stream.as_ref())
            else {
                log!("Warning: send({socket}) on unconnected TCP socket, returning -1");
                return -1;
            };
            let buf = env.mem.bytes_at(buffer.cast(), length);
            let mut attempt = 0usize;
            loop {
                match tcp_stream.write(buf) {
                    Ok(written) => break written,
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                        log_dbg!("send: TCP socket {} would block on sending.", socket);
                        return 0;
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::Interrupted => {
                        attempt += 1;
                        if attempt >= MAX_EINTR_RETRIES {
                            return 0;
                        }
                    }
                    Err(e) => {
                        log!("send: Socket {socket} encountered IO error: {e}");
                        return -1;
                    }
                }
            }
        }
        _ => return -1,
    };
    log_dbg!(
        "send: written {} bytes to TCP socket {}",
        num_bytes_written,
        socket
    );
    num_bytes_written.try_into().unwrap_or(i32::MAX)
}

pub(crate) fn sendto(
    env: &mut Environment,
    socket: i32,
    buffer: ConstVoidPtr,
    length: GuestUSize,
    flags: i32,
    dest_address: ConstPtr<sockaddr>,
    dest_address_len: socklen_t,
) -> i32 {
    let Some(type_) = State::get(env).sockets.get(&socket).map(|s| s.type_) else {
        return -1;
    };
    if type_ != SOCK_DGRAM {
        log!("Warning: sendto({socket}) called on non-SOCK_DGRAM socket (type={type_}) => -1");
        return -1;
    }
    if dest_address.is_null() || dest_address_len < guest_size_of::<sockaddr>() {
        log!("Warning: sendto({socket}) invalid destination address or len={dest_address_len} => -1");
        return -1;
    }
    let sockaddr_val = env.mem.read(dest_address);
    log_dbg!(
        "sendto({}, {:?}, {}, {}, {:?} ({:?}), {})",
        socket,
        buffer,
        length,
        flags,
        dest_address,
        sockaddr_val,
        dest_address_len
    );

    sendto_sockaddr(env, socket, buffer, length, flags, sockaddr_val)
}

pub(crate) fn sendto_sockaddr(
    env: &mut Environment,
    socket: i32,
    buffer: ConstVoidPtr,
    length: GuestUSize,
    flags: i32,
    dest_address: sockaddr,
) -> i32 {
    let Some(socket_host_object) = State::get(env).sockets.get(&socket) else {
        log!(
            "Warning: sendto({}, ...) failed for unknown socket, returning -1",
            socket
        );
        return -1;
    };
    let type_ = socket_host_object.type_;
    if type_ != SOCK_DGRAM {
        log!("Warning: sendto({socket}) called on non-SOCK_DGRAM socket (type={type_}), returning -1");
        return -1;
    }
    if flags != 0 {
        log_dbg!("sendto: ignoring unsupported flags={flags:#x} on socket {socket}");
    }
    if length == 0 {
        return 0;
    }
    if buffer.is_null()
        || buffer
            .to_bits()
            .checked_add(length)
            .is_none_or(|end| end > crate::mem::LINEAR_MEMORY_SIZE)
    {
        log!("Warning: sendto({socket}) out-of-bounds buffer ({:?}, {length:#x})", buffer);
        return -1;
    }

    let socket_address = dest_address.to_sockaddr_v4();
    log_dbg!(
        "sendto_sockaddr({}, {:?}, {}, {}, {:?})",
        socket,
        buffer,
        length,
        flags,
        socket_address
    );

    let num_bytes_written = match type_ {
        SOCK_DGRAM => {
            if !ensure_udp_bound(env, socket) {
                return -1;
            }
            let Some(udp_socket) = env
                .libc_state
                .socket
                .sockets
                .get(&socket)
                .and_then(|s| s.udp_socket.as_ref())
            else {
                return -1;
            };
            let buf = env.mem.bytes_at(buffer.cast(), length);
            let mut attempt = 0usize;
            loop {
                match udp_socket.send_to(buf, socket_address) {
                    Ok(written) => break written,
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                        log_dbg!("sendto: UDP socket {} would block on sending.", socket);
                        return 0;
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::Interrupted => {
                        attempt += 1;
                        if attempt >= MAX_EINTR_RETRIES {
                            return 0;
                        }
                    }
                    Err(e) => {
                        log!("sendto: Socket {socket} encountered IO error: {e}");
                        return -1;
                    }
                }
            }
        }
        _ => return -1,
    };
    log_dbg!(
        "sendto: written {} bytes to UDP socket {} (address {:?})",
        num_bytes_written,
        socket,
        socket_address
    );
    num_bytes_written.try_into().unwrap_or(i32::MAX)
}

const SHUT_RD: i32 = 0;
const SHUT_WR: i32 = 1;
const SHUT_RDWR: i32 = 2;
fn shutdown(env: &mut Environment, socket: i32, how: i32) -> i32 {
    log_dbg!("shutdown({}, {})", socket, how);
    let shut = match how {
        SHUT_RD => std::net::Shutdown::Read,
        SHUT_WR => std::net::Shutdown::Write,
        SHUT_RDWR => return close(env, socket),
        _ => {
            log!("Warning: shutdown({socket}) invalid how={how} => -1");
            return -1;
        }
    };
    if let Some(stream) = State::get(env)
        .sockets
        .get(&socket)
        .and_then(|s| s.tcp_stream.as_ref())
    {
        let _ = stream.shutdown(shut);
        0
    } else {
        -1
    }
}

pub fn close_socket(env: &mut Environment, socket: i32) -> bool {
    State::get_mut(env).sockets.remove(&socket).is_none()
}
