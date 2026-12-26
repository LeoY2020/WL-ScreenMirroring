import CryptoKit
import Foundation
import Security

/// 生成密码学随机字节。
func randomBytes(_ count: Int) -> [UInt8] {
    var bytes = [UInt8](repeating: 0, count: count)
    if SecRandomCopyBytes(kSecRandomDefault, count, &bytes) != errSecSuccess {
        var generator = SystemRandomNumberGenerator()
        for index in 0..<count {
            bytes[index] = UInt8.random(in: 0...255, using: &generator)
        }
    }
    return bytes
}

/// 会话 id 不能为 0（0 表示握手阶段）。
func randomSessionId() -> UInt32 {
    while true {
        let bytes = randomBytes(4)
        let value = UInt32(bytes[0])
            | (UInt32(bytes[1]) << 8)
            | (UInt32(bytes[2]) << 16)
            | (UInt32(bytes[3]) << 24)
        if value != 0 { return value }
    }
}

/// 常数时间比较，避免通过计时侧信道比较确认标签。
func constantTimeEquals(_ lhs: [UInt8], _ rhs: [UInt8]) -> Bool {
    guard lhs.count == rhs.count else { return false }
    var difference: UInt8 = 0
    for (a, b) in zip(lhs, rhs) {
        difference |= a ^ b
    }
    return difference == 0
}

/// 临时 X25519 身份（每次启动重新生成，信任通过 peer id 固定）。
struct Identity {
    let privateKey: Curve25519.KeyAgreement.PrivateKey

    static func generate() -> Identity {
        Identity(privateKey: Curve25519.KeyAgreement.PrivateKey())
    }

    init(privateKey: Curve25519.KeyAgreement.PrivateKey) {
        self.privateKey = privateKey
    }

    init() {
        self.init(privateKey: Curve25519.KeyAgreement.PrivateKey())
    }

    var publicKeyBytes: [UInt8] {
        Array(privateKey.publicKey.rawRepresentation)
    }

    var secretBytes: [UInt8] {
        Array(privateKey.rawRepresentation)
    }

    /// 对端标识：公钥 SHA-256 的前 16 字节。
    var peerId: [UInt8] {
        Array(SHA256.hash(data: privateKey.publicKey.rawRepresentation).prefix(16))
    }
}

/// AEAD 认证标签长度。
let aeadTagLen = 16

/// 单方向的记录层密钥。
struct DirectionKeys {
    let key: SymmetricKey
    /// 4 字节 nonce 前缀。
    let salt: [UInt8]

    func nonce(_ seq: UInt32) throws -> ChaChaPoly.Nonce {
        var raw = [UInt8](repeating: 0, count: 12)
        let prefix = min(4, salt.count)
        for index in 0..<prefix {
            raw[index] = salt[index]
        }
        let counter = UInt64(seq).littleEndian
        withUnsafeBytes(of: counter) { bytes in
            for (offset, byte) in bytes.enumerated() where 4 + offset < 12 {
                raw[4 + offset] = byte
            }
        }
        return try ChaChaPoly.Nonce(data: Data(raw))
    }

    /// 输出 ciphertext || tag。
    func seal(seq: UInt32, aad: [UInt8], plaintext: [UInt8]) throws -> [UInt8] {
        let box = try ChaChaPoly.seal(
            Data(plaintext),
            using: key,
            nonce: try nonce(seq),
            authenticating: Data(aad)
        )
        var output = [UInt8](box.ciphertext)
        output.append(contentsOf: box.tag)
        return output
    }

    func open(seq: UInt32, aad: [UInt8], ciphertext: [UInt8]) throws -> [UInt8] {
        guard ciphertext.count >= aeadTagLen else {
            throw WireError.crypto("密文过短")
        }
        let body = Data(ciphertext.prefix(ciphertext.count - aeadTagLen))
        let tag = Data(ciphertext.suffix(aeadTagLen))
        let box = try ChaChaPoly.SealedBox(nonce: try nonce(seq), ciphertext: body, tag: tag)
        let plaintext = try ChaChaPoly.open(box, using: key, authenticating: Data(aad))
        return [UInt8](plaintext)
    }
}

/// 一个会话的全部密钥材料。
struct TrafficKeys {
    var send: DirectionKeys
    var recv: DirectionKeys
    /// 用于握手确认标签的 HMAC 密钥。
    var confirmKey: SymmetricKey
    /// 六位短认证码，两端一致。
    var sas: String

    /// 派生会话密钥。
    ///
    /// - transcript: 两条握手报文的 SHA-256，把密钥绑定到本次握手。
    /// - initiator: 发送 `Hello` 的一方为 true。
    static func derive(
        identity: Identity,
        peerPublic: [UInt8],
        transcript: [UInt8],
        initiator: Bool,
        localSalt: [UInt8],
        peerSalt: [UInt8]
    ) throws -> TrafficKeys {
        guard peerPublic.count == 32 else {
            throw WireError.crypto("对端公钥长度错误")
        }
        let peerKey: Curve25519.KeyAgreement.PublicKey
        do {
            peerKey = try Curve25519.KeyAgreement.PublicKey(rawRepresentation: Data(peerPublic))
        } catch {
            throw WireError.crypto("对端公钥非法")
        }
        let shared = try identity.privateKey.sharedSecretFromKeyAgreement(with: peerKey)
        let sharedData = shared.withUnsafeBytes { Data($0) }
        guard sharedData.contains(where: { $0 != 0 }) else {
            throw WireError.crypto("共享密钥退化")
        }

        let salt = Data(transcript)
        let inputKey = SymmetricKey(data: sharedData)
        let c2s = HKDF<SHA256>.deriveKey(
            inputKeyMaterial: inputKey,
            salt: salt,
            info: Data("wlm-v1 c2s".utf8),
            outputByteCount: 32
        )
        let s2c = HKDF<SHA256>.deriveKey(
            inputKeyMaterial: inputKey,
            salt: salt,
            info: Data("wlm-v1 s2c".utf8),
            outputByteCount: 32
        )
        let confirm = HKDF<SHA256>.deriveKey(
            inputKeyMaterial: inputKey,
            salt: salt,
            info: Data("wlm-v1 confirm".utf8),
            outputByteCount: 32
        )

        let sendKey = initiator ? c2s : s2c
        let recvKey = initiator ? s2c : c2s

        return TrafficKeys(
            send: DirectionKeys(key: sendKey, salt: localSalt),
            recv: DirectionKeys(key: recvKey, salt: peerSalt),
            confirmKey: confirm,
            sas: sasCode(identity.publicKeyBytes, peerPublic)
        )
    }
}

/// 逐记录的加解密，接收方向带重放窗口。
final class TransportCipher {
    private let sendKeys: DirectionKeys
    private let recvKeys: DirectionKeys
    private var maxRecvSeq: UInt32?
    private var seen: UInt64 = 0
    private(set) var highestContiguous: UInt32 = 0

    init(send: DirectionKeys, recv: DirectionKeys) {
        sendKeys = send
        recvKeys = recv
    }

    func seal(seq: UInt32, aad: [UInt8], plaintext: [UInt8]) throws -> [UInt8] {
        try sendKeys.seal(seq: seq, aad: aad, plaintext: plaintext)
    }

    /// 解密并拒绝重放或过旧的包。
    func open(seq: UInt32, aad: [UInt8], ciphertext: [UInt8]) throws -> [UInt8] {
        if let max = maxRecvSeq {
            if seq > max {
                let shift = seq - max
                seen = shift >= 64 ? 0 : seen << UInt64(min(shift, 63))
                maxRecvSeq = seq
            } else {
                let back = max - seq
                guard back < 64 else {
                    throw WireError.crypto("超出重放窗口")
                }
                if seen & (UInt64(1) << UInt64(back)) != 0 {
                    throw WireError.crypto("重放的包")
                }
            }
        } else {
            maxRecvSeq = seq
        }

        let plaintext = try recvKeys.open(seq: seq, aad: aad, ciphertext: ciphertext)
        if let max = maxRecvSeq {
            seen |= UInt64(1) << UInt64(max - seq)
        }
        highestContiguous = max(highestContiguous, seq)
        return plaintext
    }
}

/// 六位短认证码，与公钥顺序无关。
func sasCode(_ a: [UInt8], _ b: [UInt8]) -> String {
    let (first, second) = a.lexicographicallyPrecedes(b) ? (a, b) : (b, a)
    var data = Data("wlm-v1 sas".utf8)
    data.append(contentsOf: first)
    data.append(contentsOf: second)
    let digest = Array(SHA256.hash(data: data))
    var value: UInt64 = 0
    for index in 0..<8 {
        value |= UInt64(digest[index]) << UInt64(8 * index)
    }
    value %= 1_000_000
    return String(format: "%06llu", value)
}

/// 握手确认标签：HMAC-SHA256("wlm-v1 confirm" || transcript)。
func confirmTag(confirmKey: SymmetricKey, transcript: [UInt8]) -> [UInt8] {
    var data = Data("wlm-v1 confirm".utf8)
    data.append(contentsOf: transcript)
    let mac = HMAC<SHA256>.authenticationCode(for: data, using: confirmKey)
    return Array(mac)
}

/// 对若干段数据做带长度前缀的 SHA-256，作为握手 transcript。
func transcriptHash(_ parts: [[UInt8]]) -> [UInt8] {
    var data = Data()
    for part in parts {
        let length = UInt32(part.count).littleEndian
        withUnsafeBytes(of: length) { data.append(contentsOf: $0) }
        data.append(contentsOf: part)
    }
    return Array(SHA256.hash(data: data))
}
