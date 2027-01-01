//! 蓝牙 RFCOMM 应急链路（Windows / Winsock `AF_BTH`）。
//!
//! 设计取舍：
//! - 用固定 RFCOMM 通道号而不是 SDP 服务发现，避免依赖 SDP 注册，两端都能连。
//! - 只要求两台设备已经在系统里配对过（射频链路必须先配对才能建立）。
//! - 这条链路带宽只有几百 kbit/s，只用作 WLAN 不可用时的应急通道。
//!
//! 角色约定：**显示端（viewer）作为 RFCOMM 客户端连接投屏端**，投屏端监听。

#![cfg(windows)]

use std::io;
use std::time::{Duration, Instant};

use crate::link::Duplex;

const AF_BTH: i32 = 32;
const BTHPROTO_RFCOMM: i32 = 3;
const SOCK_STREAM: i32 = 1;
const FIONBIO: u32 = 0x8004_667E;
const SOL_SOCKET: i32 = 0xFFFF;
const SO_SNDBUF: i32 = 0x1001;
const WSAEWOULDBLOCK: i32 = 10035;
const WSAEINPROGRESS: i32 = 10036;
const WSAEALREADY: i32 = 10037;
const WSAEISCONN: i32 = 10056;
const INVALID_SOCKET: usize = usize::MAX;

/// 固定 RFCOMM 通道号（1..=30 可用）。
pub const CHANNEL: u32 = 8;

/// 服务类 GUID，与对端约定一致即可（不走 SDP 时可留空）。
const SERVICE_GUID: [u8; 16] = [
    0x57, 0x4C, 0x53, 0x4D, 0x00, 0x01, 0x4A, 0x8E, 0x9B, 0x1C, 0x6E, 0x7A, 0x0C, 0x22, 0x3B, 0x71,
];

#[repr(C)]
struct SockaddrBth {
    address_family: u16,
    /// 蓝牙地址（小端 48 位），0 表示任意本地适配器。
    bt_addr: u64,
    service_class_id: [u8; 16],
    /// RFCOMM 通道号。
    port: u32,
}

#[repr(C)]
struct WsaData {
    buf: [u8; 512],
}

#[link(name = "ws2_32")]
extern "system" {
    fn WSAStartup(version: u16, data: *mut WsaData) -> i32;
    fn socket(af: i32, ty: i32, protocol: i32) -> usize;
    fn bind(s: usize, name: *const u8, namelen: i32) -> i32;
    fn listen(s: usize, backlog: i32) -> i32;
    fn accept(s: usize, addr: *mut u8, addrlen: *mut i32) -> usize;
    fn connect(s: usize, name: *const u8, namelen: i32) -> i32;
    fn recv(s: usize, buf: *mut u8, len: i32, flags: i32) -> i32;
    fn send(s: usize, buf: *const u8, len: i32, flags: i32) -> i32;
    fn closesocket(s: usize) -> i32;
    fn ioctlsocket(s: usize, cmd: u32, arg: *mut u32) -> i32;
    fn setsockopt(s: usize, level: i32, optname: i32, optval: *const u8, optlen: i32) -> i32;
    fn WSAGetLastError() -> i32;
}

fn ensure_winsock() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let mut data = WsaData { buf: [0u8; 512] };
        // 2.2 是 Winsock 的常规版本号。
        let _ = WSAStartup(0x0202, &mut data);
    });
}

/// 把 `"AA:BB:CC:DD:EE:FF"` 解析成蓝牙地址（与 `format_address` 互逆）。
pub fn parse_address(text: &str) -> Option<u64> {
    let cleaned: String = text.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if cleaned.len() != 12 {
        return None;
    }
    let mut value = 0u64;
    for i in 0..6 {
        let byte = u8::from_str_radix(&cleaned[i * 2..i * 2 + 2], 16).ok()?;
        value |= (byte as u64) << (8 * i);
    }
    Some(value)
}

/// 反向格式化，便于日志与界面展示。
pub fn format_address(address: u64) -> String {
    let mut parts = Vec::with_capacity(6);
    for i in 0..6 {
        parts.push(format!("{:02X}", (address >> (8 * i)) & 0xFF));
    }
    parts.join(":")
}

fn sockaddr(address: u64, channel: u32) -> SockaddrBth {
    SockaddrBth {
        address_family: AF_BTH as u16,
        bt_addr: address,
        service_class_id: SERVICE_GUID,
        port: channel,
    }
}

fn set_nonblocking(sock: usize) -> io::Result<()> {
    let mut mode: u32 = 1;
    let rc = unsafe { ioctlsocket(sock, FIONBIO, &mut mode) };
    if rc != 0 {
        return Err(last_error("ioctlsocket(FIONBIO)"));
    }
    Ok(())
}

fn last_error(context: &str) -> io::Error {
    let code = unsafe { WSAGetLastError() };
    io::Error::new(io::ErrorKind::Other, format!("{context} 失败（Winsock {code}）"))
}

/// 一条已建立的 RFCOMM 连接。
pub struct BtSocket {
    sock: usize,
    remote: u64,
}

impl BtSocket {
    pub fn remote_address(&self) -> u64 {
        self.remote
    }
}

impl Duplex for BtSocket {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let len = out.len().min(i32::MAX as usize) as i32;
        let rc = unsafe { recv(self.sock, out.as_mut_ptr(), len, 0) };
        if rc > 0 {
            return Ok(rc as usize);
        }
        if rc == 0 {
            return Ok(0);
        }
        let code = unsafe { WSAGetLastError() };
        if code == WSAEWOULDBLOCK {
            return Err(io::Error::from(io::ErrorKind::WouldBlock));
        }
        Err(io::Error::new(io::ErrorKind::Other, format!("蓝牙接收失败（Winsock {code}）")))
    }

    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        let mut written = 0usize;
        while written < data.len() {
            let chunk = (data.len() - written).min(16 * 1024);
            let rc = unsafe {
                send(self.sock, data[written..].as_ptr(), chunk as i32, 0)
            };
            if rc > 0 {
                written += rc as usize;
                continue;
            }
            let code = unsafe { WSAGetLastError() };
            if code == WSAEWOULDBLOCK {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            return Err(io::Error::new(
                io::ErrorKind::Other,
                format!("蓝牙发送失败（Winsock {code}）"),
            ));
        }
        Ok(())
    }

    fn shutdown(&mut self) {
        if self.sock != INVALID_SOCKET {
            unsafe {
                let _ = closesocket(self.sock);
            }
            self.sock = INVALID_SOCKET;
        }
    }
}

impl Drop for BtSocket {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// 监听端：等待显示端连上来。
pub struct BtListener {
    sock: usize,
}

impl BtListener {
    /// 在固定通道上监听。第一次调用会绑定并 `listen`。
    pub fn bind() -> io::Result<Self> {
        ensure_winsock();
        let sock = unsafe { socket(AF_BTH, SOCK_STREAM, BTHPROTO_RFCOMM) };
        if sock == INVALID_SOCKET {
            return Err(last_error("socket(AF_BTH)"));
        }
        // 发送缓冲按 RFCOMM 实际能力压低，避免写日志式地堆积。
        let sndbuf: i32 = 64 * 1024;
        unsafe {
            let _ = setsockopt(
                sock,
                SOL_SOCKET,
                SO_SNDBUF,
                &sndbuf as *const i32 as *const u8,
                std::mem::size_of::<i32>() as i32,
            );
        }
        let addr = sockaddr(0, CHANNEL);
        let rc = unsafe {
            bind(
                sock,
                &addr as *const SockaddrBth as *const u8,
                std::mem::size_of::<SockaddrBth>() as i32,
            )
        };
        if rc != 0 {
            let err = last_error("bind(AF_BTH)");
            unsafe {
                let _ = closesocket(sock);
            }
            return Err(io::Error::new(
                err.kind(),
                format!("{err}（蓝牙通道 {CHANNEL} 可能已被占用，或本机没有蓝牙适配器）"),
            ));
        }
        if unsafe { listen(sock, 1) } != 0 {
            let err = last_error("listen");
            unsafe {
                let _ = closesocket(sock);
            }
            return Err(err);
        }
        set_nonblocking(sock)?;
        Ok(Self { sock })
    }

    /// 在 `timeout` 内等待一条连接。
    pub fn accept(&self, timeout: Duration) -> io::Result<Option<BtSocket>> {
        let deadline = Instant::now() + timeout;
        loop {
            let mut addr = sockaddr(0, 0);
            let mut len = std::mem::size_of::<SockaddrBth>() as i32;
            let client = unsafe {
                accept(
                    self.sock,
                    &mut addr as *mut SockaddrBth as *mut u8,
                    &mut len,
                )
            };
            if client != INVALID_SOCKET {
                set_nonblocking(client)?;
                return Ok(Some(BtSocket { sock: client, remote: addr.bt_addr }));
            }
            let code = unsafe { WSAGetLastError() };
            if code != WSAEWOULDBLOCK {
                return Err(io::Error::new(
                    io::ErrorKind::Other,
                    format!("蓝牙 accept 失败（Winsock {code}）"),
                ));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for BtListener {
    fn drop(&mut self) {
        if self.sock != INVALID_SOCKET {
            unsafe {
                let _ = closesocket(self.sock);
            }
            self.sock = INVALID_SOCKET;
        }
    }
}

/// 客户端：连到投屏端的固定通道。
pub fn connect_to(address: u64) -> io::Result<BtSocket> {
    ensure_winsock();
    let sock = unsafe { socket(AF_BTH, SOCK_STREAM, BTHPROTO_RFCOMM) };
    if sock == INVALID_SOCKET {
        return Err(last_error("socket(AF_BTH)"));
    }
    let addr = sockaddr(address, CHANNEL);
    // 连接本身允许阻塞（几百毫秒到几秒），成功后再切成非阻塞读。
    let rc = unsafe {
        connect(
            sock,
            &addr as *const SockaddrBth as *const u8,
            std::mem::size_of::<SockaddrBth>() as i32,
        )
    };
    if rc != 0 {
        let code = unsafe { WSAGetLastError() };
        unsafe {
            let _ = closesocket(sock);
        }
        let hint = if code == WSAEINPROGRESS || code == WSAEALREADY {
            "连接还在进行中，请重试"
        } else if code == WSAEISCONN {
            "已连接"
        } else {
            "请确认两台设备已完成蓝牙配对，且投屏端已进入蓝牙投屏模式"
        };
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!("连接 {} 失败（Winsock {code}）：{hint}", format_address(address)),
        ));
    }
    set_nonblocking(sock)?;
    Ok(BtSocket { sock, remote: address })
}
