import Darwin
import Foundation

/// IPv4 端点（地址用网络字节序保存）。
struct Endpoint: Hashable, CustomStringConvertible {
    /// `in_addr.s_addr`，网络字节序。
    var address: UInt32
    /// 主机字节序端口。
    var port: UInt16

    var sockaddr: sockaddr_in {
        var raw = sockaddr_in()
        raw.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        raw.sin_family = sa_family_t(AF_INET)
        raw.sin_port = port.bigEndian
        raw.sin_addr = in_addr(s_addr: address)
        return raw
    }

    var description: String {
        var addr = in_addr(s_addr: address)
        var buffer = [CChar](repeating: 0, count: Int(INET_ADDRSTRLEN))
        inet_ntop(AF_INET, &addr, &buffer, socklen_t(INET_ADDRSTRLEN))
        let host = String(cString: buffer)
        return "\(host):\(port)"
    }

    /// 解析 "0.0.0.0"、"255.255.255.255" 或 "192.168.1.10:47800"。
    static func parse(_ text: String) -> Endpoint? {
        let trimmed = text.trimmingCharacters(in: .whitespaces)
        guard !trimmed.isEmpty else { return nil }
        var host = trimmed
        var port: UInt16 = 0
        if let colon = trimmed.lastIndex(of: ":") {
            host = String(trimmed[trimmed.startIndex..<colon])
            guard let parsed = UInt16(trimmed[trimmed.index(after: colon)...]) else { return nil }
            port = parsed
        }
        var raw = in_addr()
        guard inet_pton(AF_INET, host, &raw) == 1 else { return nil }
        return Endpoint(address: raw.s_addr, port: port)
    }

    /// 指定端口上的广播地址。
    static func broadcast(port: UInt16) -> Endpoint? {
        var raw = in_addr()
        guard inet_pton(AF_INET, "255.255.255.255", &raw) == 1 else { return nil }
        return Endpoint(address: raw.s_addr, port: port)
    }

    static func any(port: UInt16) -> Endpoint {
        Endpoint(address: 0, port: port)
    }
}

/// 非阻塞 BSD UDP 套接字（IPv4，支持广播）。
final class UdpSocket {
    private var descriptor: Int32 = -1
    private var receiveBuffer = [UInt8](repeating: 0, count: 4096)
    private(set) var localPort: UInt16 = 0

    init(bindPort: UInt16, bindAddress: String = "0.0.0.0") throws {
        descriptor = Darwin.socket(AF_INET, SOCK_DGRAM, 0)
        guard descriptor >= 0 else {
            throw WireError.range("无法创建 UDP 套接字（errno \(errno)）")
        }

        var reuse: Int32 = 1
        setsockopt(descriptor, SOL_SOCKET, SO_REUSEADDR, &reuse, socklen_t(MemoryLayout<Int32>.size))
        var broadcast: Int32 = 1
        setsockopt(descriptor, SOL_SOCKET, SO_BROADCAST, &broadcast, socklen_t(MemoryLayout<Int32>.size))
        // 1440p60 的突发流量很大，尽量加大收发缓冲。
        var rcvbuf: Int32 = 4 * 1024 * 1024
        setsockopt(descriptor, SOL_SOCKET, SO_RCVBUF, &rcvbuf, socklen_t(MemoryLayout<Int32>.size))
        var sndbuf: Int32 = 1 * 1024 * 1024
        setsockopt(descriptor, SOL_SOCKET, SO_SNDBUF, &sndbuf, socklen_t(MemoryLayout<Int32>.size))

        var bindEndpoint = Endpoint.any(port: bindPort)
        if let custom = Endpoint.parse(bindAddress) {
            bindEndpoint.address = custom.address
        }
        var raw = bindEndpoint.sockaddr
        let result = withUnsafePointer(to: &raw) { pointer -> Int32 in
            pointer.withMemoryRebound(to: sockaddr.self, capacity: 1) { address in
                Darwin.bind(descriptor, address, socklen_t(MemoryLayout<sockaddr_in>.size))
            }
        }
        guard result == 0 else {
            let code = errno
            Darwin.close(descriptor)
            descriptor = -1
            throw WireError.range("绑定端口 \(bindPort) 失败（errno \(code)）")
        }

        let flags = fcntl(descriptor, F_GETFL, 0)
        _ = fcntl(descriptor, F_SETFL, flags | O_NONBLOCK)

        var actual = sockaddr_in()
        var length = socklen_t(MemoryLayout<sockaddr_in>.size)
        let ok = withUnsafeMutablePointer(to: &actual) { pointer -> Int32 in
            pointer.withMemoryRebound(to: sockaddr.self, capacity: 1) { address in
                getsockname(descriptor, address, &length)
            }
        }
        localPort = ok == 0 ? actual.sin_port.bigEndian : bindPort
    }

    deinit {
        if descriptor >= 0 {
            Darwin.close(descriptor)
            descriptor = -1
        }
    }

    var isValid: Bool { descriptor >= 0 }

    @discardableResult
    func send(_ datagram: [UInt8], to endpoint: Endpoint) throws -> Int {
        guard descriptor >= 0 else { throw WireError.range("套接字已关闭") }
        var raw = endpoint.sockaddr
        let sent = datagram.withUnsafeBytes { buffer -> Int in
            withUnsafePointer(to: &raw) { pointer -> Int in
                pointer.withMemoryRebound(to: sockaddr.self, capacity: 1) { address in
                    Darwin.sendto(
                        descriptor,
                        buffer.baseAddress,
                        buffer.count,
                        0,
                        address,
                        socklen_t(MemoryLayout<sockaddr_in>.size)
                    )
                }
            }
        }
        if sent < 0 {
            throw WireError.range("发送失败（errno \(errno)）")
        }
        return sent
    }

    /// 读取一个报文；套接字为空时返回 nil。
    func receive() -> (data: [UInt8], from: Endpoint)? {
        guard descriptor >= 0 else { return nil }
        var from = sockaddr_in()
        var length = socklen_t(MemoryLayout<sockaddr_in>.size)
        let received = receiveBuffer.withUnsafeMutableBytes { buffer -> Int in
            withUnsafeMutablePointer(to: &from) { pointer -> Int in
                pointer.withMemoryRebound(to: sockaddr.self, capacity: 1) { address in
                    Darwin.recvfrom(descriptor, buffer.baseAddress, buffer.count, 0, address, &length)
                }
            }
        }
        guard received > 0 else { return nil }
        let endpoint = Endpoint(address: from.sin_addr.s_addr, port: from.sin_port.bigEndian)
        return (Array(receiveBuffer[0..<received]), endpoint)
    }
}

/// 一个收到的报文。
struct IncomingPacket {
    var header: PacketHeader
    var from: Endpoint
    var payload: [UInt8]
}

/// 持有套接字、分配序号并做报文（解）封装。
final class PacketIO {
    let socket: UdpSocket
    private(set) var peer: Endpoint?
    private var nextSequence: UInt32 = 1
    private let startNanos: UInt64

    init(bindPort: UInt16, bindAddress: String = "0.0.0.0") throws {
        socket = try UdpSocket(bindPort: bindPort, bindAddress: bindAddress)
        startNanos = DispatchTime.now().uptimeNanoseconds
    }

    var localPort: UInt16 { socket.localPort }

    func setPeer(_ endpoint: Endpoint) {
        peer = endpoint
    }

    /// 传输层创建以来的单调毫秒数。
    var nowMs: UInt32 {
        let elapsed = DispatchTime.now().uptimeNanoseconds &- startNanos
        return UInt32(truncatingIfNeeded: elapsed / 1_000_000)
    }

    func nextSeq() -> UInt32 {
        let value = nextSequence
        nextSequence = nextSequence &+ 1
        return value
    }

    func sendRaw(header: PacketHeader, payload: [UInt8]) throws {
        guard let peer else { throw WireError.range("尚未确定对端地址") }
        try sendTo(peer, header: header, payload: payload)
    }

    func sendTo(_ endpoint: Endpoint, header: PacketHeader, payload: [UInt8]) throws {
        var datagram = header.encode()
        datagram.append(contentsOf: payload)
        try socket.send(datagram, to: endpoint)
    }

    /// 读取一个协议报文；套接字为空或报文非法时返回 nil。
    func recv() -> IncomingPacket? {
        // 跳过畸形报文，最多尝试若干次避免死循环。
        for _ in 0..<64 {
            guard let datagram = socket.receive() else { return nil }
            let data = datagram.data
            guard data.count >= wlHeaderLen, data.count <= wlMaxDatagram else { continue }
            guard let header = try? PacketHeader.decode(data) else { continue }
            let payload = Array(data[wlHeaderLen...])
            return IncomingPacket(header: header, from: datagram.from, payload: payload)
        }
        return nil
    }
}
