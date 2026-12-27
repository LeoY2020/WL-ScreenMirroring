use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use wl_proto::{PacketHeader, Writer, HEADER_LEN, MAX_DATAGRAM};

/// Owns the UDP socket, allocates sequence numbers and does datagram (de)framing.
pub struct PacketIo {
    socket: UdpSocket,
    peer: Option<SocketAddr>,
    next_seq: u32,
    started: Instant,
    buf: Vec<u8>,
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
            socket,
            peer: None,
            next_seq: 1,
            started: Instant::now(),
            buf: vec![0u8; 65_535],
        })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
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

    pub fn send_raw(&self, header: &PacketHeader, payload: &[u8]) -> io::Result<usize> {
        let Some(peer) = self.peer else {
            return Err(io::Error::new(io::ErrorKind::NotConnected, "no peer address"));
        };
        let mut w = Writer::with_capacity(HEADER_LEN + payload.len());
        header.encode(&mut w);
        w.bytes(payload);
        self.socket.send_to(w.as_slice(), peer)
    }

    pub fn send_to(&self, addr: SocketAddr, header: &PacketHeader, payload: &[u8]) -> io::Result<usize> {
        let mut w = Writer::with_capacity(HEADER_LEN + payload.len());
        header.encode(&mut w);
        w.bytes(payload);
        self.socket.send_to(w.as_slice(), addr)
    }

    /// Receive one datagram. Returns `Ok(None)` when the socket is empty.
    pub fn recv(&mut self) -> io::Result<Option<(PacketHeader, SocketAddr, Vec<u8>)>> {
        match self.socket.recv_from(&mut self.buf) {
            Ok((n, from)) => {
                if n < HEADER_LEN || n > MAX_DATAGRAM {
                    // Either a stray packet or a jumbo datagram we never send.
                    return Ok(None);
                }
                let data = &self.buf[..n];
                let header = match PacketHeader::decode(data) {
                    Ok(h) => h,
                    Err(_) => return Ok(None),
                };
                Ok(Some((header, from, data[HEADER_LEN..].to_vec())))
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(e) if e.kind() == io::ErrorKind::ConnectionReset => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.socket.set_read_timeout(timeout)
    }

    pub fn socket_ref(&self) -> &UdpSocket {
        &self.socket
    }
}
