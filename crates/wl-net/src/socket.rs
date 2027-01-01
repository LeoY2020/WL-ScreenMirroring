use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use wl_proto::{PacketHeader, Writer, HEADER_LEN, MAX_DATAGRAM};

use crate::link::{Duplex, LinkKind, StreamLink};

/// UDP 数据报或字节流链路之上的统一收发接口。
pub struct PacketIo {
    link: Link,
    kind: LinkKind,
    peer: Option<SocketAddr>,
    next_seq: u32,
    started: Instant,
    buf: Vec<u8>,
}

enum Link {
    Udp(UdpSocket),
    Stream(StreamLink),
}

impl PacketIo {
    pub fn bind(addr: &str) -> io::Result<Self> {
        let socket = UdpSocket::bind(addr)?;
        Self::from_socket(socket)
    }

    pub fn from_socket(socket: UdpSocket) -> io::Result<Self> {
        socket.set_nonblocking(true)?;
        let _ = socket.set_broadcast(true);
        // 4 MiB 收发缓冲：一个大帧会瞬间灌入几百个数据报，内核默认缓冲会直接丢包。
        let sock = socket2::SockRef::from(&socket);
        let _ = sock.set_recv_buffer_size(4 * 1024 * 1024);
        let _ = sock.set_send_buffer_size(4 * 1024 * 1024);
        Ok(Self {
            link: Link::Udp(socket),
            kind: LinkKind::Udp,
            peer: None,
            next_seq: 1,
            started: Instant::now(),
            buf: vec![0u8; 65_535],
        })
    }

    /// 用一条已建立的字节流（蓝牙 RFCOMM、TCP 回环）承载协议包。
    pub fn from_stream(kind: LinkKind, duplex: Box<dyn Duplex>) -> Self {
        Self {
            link: Link::Stream(StreamLink::new(duplex)),
            kind,
            peer: Some(SocketAddr::from(([0, 0, 0, 0], 0))),
            next_seq: 1,
            started: Instant::now(),
            buf: Vec::new(),
        }
    }

    /// 连接蓝牙应急链路（RFCOMM 客户端，显示端使用）。
    #[cfg(windows)]
    pub fn connect_bluetooth(addr: u64) -> io::Result<Self> {
        let socket = crate::bt::connect_to(addr)?;
        Ok(Self::from_stream(LinkKind::Bluetooth, Box::new(socket)))
    }

    /// 监听蓝牙应急链路（RFCOMM 服务端，投屏端使用），返回对端地址。
    #[cfg(windows)]
    pub fn listen_bluetooth(timeout: Duration) -> io::Result<Option<(Self, u64)>> {
        let listener = crate::bt::BtListener::bind()?;
        let Some(socket) = listener.accept(timeout)? else { return Ok(None) };
        let addr = socket.remote_address();
        Ok(Some((Self::from_stream(LinkKind::Bluetooth, Box::new(socket)), addr)))
    }

    pub fn kind(&self) -> LinkKind {
        self.kind
    }

    pub fn is_stream(&self) -> bool {
        self.kind.is_stream()
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        match &self.link {
            Link::Udp(s) => s.local_addr(),
            Link::Stream(_) => Ok(SocketAddr::from(([0, 0, 0, 0], 0))),
        }
    }

    pub fn peer(&self) -> Option<SocketAddr> {
        self.peer
    }

    pub fn set_peer(&mut self, addr: SocketAddr) {
        self.peer = Some(addr);
    }

    /// Monotonic milliseconds since the transport was created.
    pub fn now_ms(&self) -> u32 {
        self.started.elapsed().as_millis() as u32
    }

    pub fn next_seq(&mut self) -> u32 {
        let s = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        s
    }

    pub fn send_raw(&mut self, header: &PacketHeader, payload: &[u8]) -> io::Result<usize> {
        let peer = self.peer;
        self.send_packet(header, payload, peer)
    }

    pub fn send_to(
        &mut self,
        addr: SocketAddr,
        header: &PacketHeader,
        payload: &[u8],
    ) -> io::Result<usize> {
        self.send_packet(header, payload, Some(addr))
    }

    fn send_packet(
        &mut self,
        header: &PacketHeader,
        payload: &[u8],
        addr: Option<SocketAddr>,
    ) -> io::Result<usize> {
        let mut w = Writer::with_capacity(HEADER_LEN + payload.len());
        header.encode(&mut w);
        w.bytes(payload);
        match &mut self.link {
            Link::Udp(socket) => {
                let Some(peer) = addr else {
                    return Err(io::Error::new(io::ErrorKind::NotConnected, "no peer address"));
                };
                socket.send_to(w.as_slice(), peer)
            }
            Link::Stream(stream) => stream.send_packet(w.as_slice()),
        }
    }

    /// Receive one packet. Returns `Ok(None)` when the link has nothing pending.
    pub fn recv(&mut self) -> io::Result<Option<(PacketHeader, SocketAddr, Vec<u8>)>> {
        let peer = self.peer;
        match &mut self.link {
            Link::Udp(socket) => match socket.recv_from(&mut self.buf) {
                Ok((n, from)) => {
                    if n < HEADER_LEN || n > MAX_DATAGRAM {
                        // Either a stray packet or a jumbo datagram we never send.
                        return Ok(None);
                    }
                    let data = &self.buf[..n];
                    let Some((header, payload)) = split_packet(data) else { return Ok(None) };
                    Ok(Some((header, from, payload)))
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
                Err(e) if e.kind() == io::ErrorKind::ConnectionReset => Ok(None),
                Err(e) => Err(e),
            },
            Link::Stream(stream) => {
                let Some(packet) = stream.recv_packet()? else { return Ok(None) };
                let Some((header, payload)) = split_packet(&packet) else { return Ok(None) };
                let from = peer.unwrap_or_else(|| SocketAddr::from(([0, 0, 0, 0], 0)));
                Ok(Some((header, from, payload)))
            }
        }
    }

    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        match &self.link {
            Link::Udp(socket) => socket.set_read_timeout(timeout),
            Link::Stream(_) => Ok(()),
        }
    }

    pub fn socket_ref(&self) -> Option<&UdpSocket> {
        match &self.link {
            Link::Udp(socket) => Some(socket),
            Link::Stream(_) => None,
        }
    }

    pub fn shutdown(&mut self) {
        if let Link::Stream(stream) = &mut self.link {
            stream.shutdown();
        }
    }
}

fn split_packet(data: &[u8]) -> Option<(PacketHeader, Vec<u8>)> {
    if data.len() < HEADER_LEN || data.len() > MAX_DATAGRAM {
        return None;
    }
    let header = PacketHeader::decode(data).ok()?;
    Some((header, data[HEADER_LEN..].to_vec()))
}
