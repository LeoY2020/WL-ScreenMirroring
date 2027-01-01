//! 链路抽象：UDP 数据报与字节流（蓝牙 RFCOMM / 测试用 TCP）共用同一套协议包。
//!
//! 蓝牙 RFCOMM 是相对不可靠的字节流：这里用 4 字节长度前缀把每个协议包还原成
//! "数据报"，丢包仍由上层 NACK/FEC 处理，因此上层 session 代码无需区分链路类型。

use std::io;
use std::net::TcpStream;

/// 传输链路类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    /// UDP 数据报（WLAN / 以太网）。
    Udp,
    /// 蓝牙 RFCOMM 字节流（应急链路）。
    Bluetooth,
    /// 其它字节流（自检用的 TCP 回环）。
    Stream,
}

impl LinkKind {
    pub fn label(self) -> &'static str {
        match self {
            LinkKind::Udp => "WLAN",
            LinkKind::Bluetooth => "蓝牙",
            LinkKind::Stream => "回环",
        }
    }

    pub fn is_stream(self) -> bool {
        !matches!(self, LinkKind::Udp)
    }
}

/// 双向字节流。读必须是非阻塞的，无数据时返回 `WouldBlock`。
pub trait Duplex: Send {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize>;
    fn write_all(&mut self, data: &[u8]) -> io::Result<()>;
    fn shutdown(&mut self);
}

impl Duplex for TcpStream {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        io::Read::read(self, out)
    }

    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        io::Write::write_all(self, data)
    }

    fn shutdown(&mut self) {
        let _ = TcpStream::shutdown(self, std::net::Shutdown::Both);
    }
}

/// 每个流式数据包的最大长度（4 字节长度前缀的取值上限）。
const MAX_STREAM_PACKET: usize = 64 * 1024;

/// 在字节流上做长度前缀分帧。
pub struct StreamLink {
    inner: Box<dyn Duplex>,
    /// 已收到但还没凑成完整包的数据。
    rbuf: Vec<u8>,
    scratch: Vec<u8>,
    broken: Option<String>,
}

impl StreamLink {
    pub fn new(inner: Box<dyn Duplex>) -> Self {
        Self {
            inner,
            rbuf: Vec::with_capacity(64 * 1024),
            scratch: vec![0u8; 32 * 1024],
            broken: None,
        }
    }

    /// 取出一个完整包，没有完整包时返回 `Ok(None)`。
    pub fn recv_packet(&mut self) -> io::Result<Option<Vec<u8>>> {
        if let Some(reason) = &self.broken {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, reason.clone()));
        }
        loop {
            if self.rbuf.len() >= 4 {
                let len = u32::from_be_bytes([self.rbuf[0], self.rbuf[1], self.rbuf[2], self.rbuf[3]])
                    as usize;
                if len == 0 || len > MAX_STREAM_PACKET {
                    let reason = format!("流式链路帧长度异常: {len}");
                    self.broken = Some(reason.clone());
                    return Err(io::Error::new(io::ErrorKind::InvalidData, reason));
                }
                if self.rbuf.len() >= 4 + len {
                    let packet = self.rbuf[4..4 + len].to_vec();
                    self.rbuf.drain(..4 + len);
                    return Ok(Some(packet));
                }
            }
            match self.inner.read(&mut self.scratch) {
                Ok(0) => {
                    let reason = "对端关闭了链路".to_string();
                    self.broken = Some(reason.clone());
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, reason));
                }
                Ok(n) => {
                    self.rbuf.extend_from_slice(&self.scratch[..n]);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(e) if e.kind() == io::ErrorKind::TimedOut => return Ok(None),
                Err(e) => {
                    self.broken = Some(e.to_string());
                    return Err(e);
                }
            }
        }
    }

    pub fn send_packet(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > MAX_STREAM_PACKET {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "包过大"));
        }
        let mut framed = Vec::with_capacity(4 + data.len());
        framed.extend_from_slice(&(data.len() as u32).to_be_bytes());
        framed.extend_from_slice(data);
        self.inner.write_all(&framed)?;
        Ok(framed.len())
    }

    pub fn shutdown(&mut self) {
        self.inner.shutdown();
    }
}
