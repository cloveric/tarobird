import Foundation
import Security
import CryptoKit

final class Fixture {
    let process = Process(), input = Pipe(), output = Pipe()
    let peers: [String: String]
    init(repo: String, scratch: String, script: String = "tests/helpers/native-tls-fixture.ts") throws {
        process.executableURL = URL(fileURLWithPath: "/usr/bin/env")
        process.arguments = ["node", "--import", "tsx", script, scratch]
        process.currentDirectoryURL = URL(fileURLWithPath: repo)
        process.standardInput = input; process.standardOutput = output
        try process.run()
        peers = try JSONSerialization.jsonObject(with: Self.line(output.fileHandleForReading)) as! [String: String]
    }
    static func line(_ file: FileHandle) throws -> Data {
        var line = Data()
        while let byte = try file.read(upToCount: 1), !byte.isEmpty {
            if byte == Data([10]) { return line }; line.append(byte)
        }
        throw HubNetworkError("fixture_eof")
    }
    func command(_ value: String) throws -> String {
        try input.fileHandleForWriting.write(contentsOf: Data((value + "\n").utf8))
        return String(data: try Self.line(output.fileHandleForReading), encoding: .utf8)!
    }
    func stop() { if process.isRunning { process.terminate(); process.waitUntilExit() } }
}

private final class Collect: HubTaskHandler {
    var bytes = Data(), failure: Error?
    var status = 0
    let finish: (Result<Data, Error>) -> Void
    init(_ finish: @escaping (Result<Data, Error>) -> Void) { self.finish = finish }
    override func response(_ response: HTTPURLResponse, completion: @escaping (URLSession.ResponseDisposition) -> Void) {
        status = response.statusCode
        guard (200..<300).contains(status), response.expectedContentLength <= 16 * 1024 * 1024 else {
            failure = HubNetworkError("http_rejected_\(status)"); completion(.cancel); return
        }
        completion(.allow)
    }
    override func data(_ data: Data) { bytes.append(data) }
    override func completed(_ error: Error?) { if let error = failure ?? error { finish(.failure(error)) } else { finish(.success(bytes)) } }
}

private final class SocketProbe: HubTaskHandler, @unchecked Sendable {
    var opened: ((Result<Void, Error>) -> Void)?
    var closed: ((Result<Int, Error>) -> Void)?
    var events: [String] = []
    override func socketOpened() { events.append("open"); let callback = opened; opened = nil; callback?(.success(())) }
    override func socketClosed(_ code: Int, reason: Data?) { events.append("peer-close:\(code)"); let callback = closed; closed = nil; callback?(.success(code)) }
    override func completed(_ error: Error?) {
        events.append("complete:\(error == nil ? "ok" : "error")")
        if let error = error { let callback = opened; opened = nil; callback?(.failure(error)) }
    }
}

/// A loopback peer that accepts TCP, reads the ClientHello and then fails the
/// TLS handshake in one known way. It never presents a certificate.
final class BrokenPeer {
    enum Mode { case reset, alert(UInt8), plainHttp }
    let port: Int
    private let listener: Int32
    init(_ mode: Mode) throws {
        let (fd, bound) = try HubTLSChecks.openSilentLoopbackListener()
        listener = fd; port = bound
        Thread.detachNewThread {
            while true {
                let client = Darwin.accept(fd, nil, nil)
                guard client >= 0 else { return }
                var quiet: Int32 = 1
                setsockopt(client, SOL_SOCKET, SO_NOSIGPIPE, &quiet, socklen_t(MemoryLayout<Int32>.size))
                var hello = [UInt8](repeating: 0, count: 4096)
                _ = Darwin.recv(client, &hello, hello.count, 0)
                switch mode {
                case .reset:
                    // Zero linger turns the close into a TCP RST.
                    var abort = linger(l_onoff: 1, l_linger: 0)
                    setsockopt(client, SOL_SOCKET, SO_LINGER, &abort, socklen_t(MemoryLayout<linger>.size))
                case .alert(let description):
                    let record: [UInt8] = [21, 3, 3, 0, 2, 2, description]
                    _ = Darwin.send(client, record, record.count, 0)
                case .plainHttp:
                    let reply = Array("HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".utf8)
                    _ = Darwin.send(client, reply, reply.count, 0)
                }
                Darwin.close(client)
            }
        }
    }
    func stop() { Darwin.close(listener) }
}

@main struct HubTLSChecks {
    static let queue = DispatchQueue(label: "tarocub.ios-tls-audit")
    static var results: [String: Any] = ["surface": "macOS Foundation/Security running iOS core source; not an iOS device"]
    static func check(_ value: Bool, _ name: String) throws {
        guard value else { throw HubNetworkError(name) }; results[name] = true; print(name)
    }
    static func rejects(_ name: String, _ work: () async throws -> Void) async throws {
        var rejected = false; do { try await work() } catch { rejected = true }
        try check(rejected, name)
    }
    static func prepare(_ origin: String, _ key: String, _ ca: SecCertificate?) async throws -> HubTLSSession {
        try await withCheckedThrowingContinuation { continuation in
            queue.async {
                do { _ = try HubTLSSession.prepare(origin: origin, publicKey: key, queue: queue, anchors: ca.map { [$0] }) { continuation.resume(with: $0) } }
                catch { continuation.resume(throwing: error) }
            }
        }
    }
    static func http(_ session: HubTLSSession, _ path: String, body: Data? = nil, authorization: String? = nil) async throws -> Data {
        try await withCheckedThrowingContinuation { continuation in
            queue.async {
                do {
                    var request = URLRequest(url: try HubTLS.target(session.base, path))
                    if let body = body {
                        request.httpMethod = "POST"; request.httpBodyStream = InputStream(data: body)
                        request.setValue(String(body.count), forHTTPHeaderField: "Content-Length")
                        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
                    }
                    if let authorization = authorization { request.setValue("Bearer " + authorization, forHTTPHeaderField: "Authorization") }
                    let task = try session.http(request, handler: Collect { continuation.resume(with: $0) })
                    task.resume()
                } catch { continuation.resume(throwing: error) }
            }
        }
    }
    private static func socket(_ session: HubTLSSession, probe: SocketProbe) async throws -> URLSessionWebSocketTask {
        try await withCheckedThrowingContinuation { continuation in
            queue.async {
                do {
                    let task = try session.socket(handler: probe)
                    probe.opened = { result in continuation.resume(with: result.map { task }) }
                    queue.asyncAfter(deadline: .now() + 8) { if let callback = probe.opened { probe.opened = nil; task.cancel(); callback(.failure(HubNetworkError("socket_timeout"))) } }
                    task.resume()
                } catch { continuation.resume(throwing: error) }
            }
        }
    }
    static func send(_ socket: URLSessionWebSocketTask, _ object: [String: Any]) async throws {
        let bytes = try JSONSerialization.data(withJSONObject: object)
        try await socket.send(.string(String(data: bytes, encoding: .utf8)!))
    }
    static func message(_ socket: URLSessionWebSocketTask) async throws -> [String: Any] {
        guard case .string(let text) = try await socket.receive(), let bytes = text.data(using: .utf8),
              let value = try JSONSerialization.jsonObject(with: bytes) as? [String: Any] else { throw HubNetworkError("invalid_socket_message") }
        return value
    }
    @inline(never)
    static func checkClassify(_ error: Error, host: String? = nil, _ expected: String, _ name: String) throws {
        try check(HubNetworkError.classify(error, host: host) == expected, name)
    }
    static func classifyErrorChecks() throws {
        try checkClassify(HubNetworkError("tls_identity_mismatch"), "tls_identity_mismatch", "classifyPreservesHubCode")
        try checkClassify(URLError(.timedOut), "native_request_timeout", "classifyUrlTimeout")
        try checkClassify(URLError(.notConnectedToInternet), "native_network_offline", "classifyUrlOffline")
        let enetdown = NSError(domain: NSPOSIXErrorDomain, code: Int(ENETDOWN))
        let offlineWithPosix = NSError(domain: NSURLErrorDomain, code: NSURLErrorNotConnectedToInternet, userInfo: [NSUnderlyingErrorKey: enetdown])
        try checkClassify(offlineWithPosix, "native_network_offline", "classifyOfflineBeforePosixEnetdown")
        let econnreset = NSError(domain: NSPOSIXErrorDomain, code: Int(ECONNRESET))
        let tlsWithPosix = NSError(domain: NSURLErrorDomain, code: NSURLErrorServerCertificateUntrusted, userInfo: [NSUnderlyingErrorKey: econnreset])
        try checkClassify(tlsWithPosix, "native_tls_untrusted", "classifyTlsBeforePosix")
        try checkClassify(URLError(.cannotFindHost), "native_dns_failed", "classifyUrlDns")
        let econnrefused = NSError(domain: NSPOSIXErrorDomain, code: Int(ECONNREFUSED))
        let refusedErr = NSError(domain: NSURLErrorDomain, code: NSURLErrorCannotConnectToHost, userInfo: [NSUnderlyingErrorKey: econnrefused])
        try checkClassify(refusedErr, "native_connection_refused", "classifyPosixRefused")
        try checkClassify(NSError(domain: "kNWErrorDomainPOSIX", code: Int(ECONNREFUSED)), "native_connection_refused", "classifyNwPosixRefused")
        try checkClassify(NSError(domain: "kNWErrorDomainDNS", code: -65555), "local_network_permission_denied", "classifyNwDnsLocalNetworkDenied")
        try checkClassify(NSError(domain: "kNWErrorDomainDNS", code: -65554), "native_dns_failed", "classifyNwDnsFailed")
        let eperm = NSError(domain: NSPOSIXErrorDomain, code: Int(EPERM))
        let epermError = NSError(domain: NSURLErrorDomain, code: NSURLErrorCannotConnectToHost, userInfo: [NSUnderlyingErrorKey: eperm])
        try checkClassify(epermError, host: "192.168.1.100", "local_network_permission_denied", "classifyPosixLocalNetworkDeniedOnLan")
        let lanUrl = URL(string: "https://192.168.1.100:8788")!
        let epermWithLanUrl = NSError(domain: NSURLErrorDomain, code: NSURLErrorCannotConnectToHost, userInfo: [NSURLErrorFailingURLErrorKey: lanUrl, NSUnderlyingErrorKey: eperm])
        try checkClassify(epermWithLanUrl, "local_network_permission_denied", "classifyPosixLocalNetworkDeniedFromUrl")
        try checkClassify(epermError, host: "100.64.0.1", "native_host_unreachable", "classifyPosixEpermNotLocalNetworkOnTailscale")
        try checkClassify(epermError, "native_host_unreachable", "classifyPosixEpermWithoutHostNotLocalNetwork")
        try checkClassify(NSError(domain: "kCFErrorDomainDNSServiceDiscovery", code: -65555), "local_network_permission_denied", "classifyDnsServiceLocalNetworkDenied")
    }
    static func trustCauseChecks() throws {
        func status(_ code: OSStatus) -> NSError { NSError(domain: NSOSStatusErrorDomain, code: Int(code)) }
        try checkClassify(status(errSecHostNameMismatch), "native_tls_hostname_mismatch", "classifyTrustHostnameMismatch")
        try checkClassify(status(errSecCertificateExpired), "native_tls_cert_expired", "classifyTrustExpired")
        try checkClassify(status(errSecCertificateNotValidYet), "native_tls_cert_expired", "classifyTrustNotYetValid")
        try checkClassify(status(errSecInvalidExtendedKeyUsage), "native_tls_cert_policy_rejected", "classifyTrustPolicy")
        try checkClassify(status(errSecCertificatePolicyNotAllowed), "native_tls_cert_policy_rejected", "classifyTrustPolicyNotAllowed")
        try check(HubNetworkError.classify(status(errSecNotTrusted), fallback: "native_tls_untrusted") == "native_tls_untrusted", "classifyTrustOtherUntrusted")
        try checkClassify(URLError(.appTransportSecurityRequiresSecureConnection), "native_ats_blocked", "classifyAtsError")
        try checkClassify(URLError(.clientCertificateRequired), "native_tls_handshake_failed", "classifyHandshakeError")
        try checkClassify(URLError(.serverCertificateHasBadDate), "native_tls_cert_expired", "classifyUrlBadDateExpired")
        try checkClassify(URLError(.serverCertificateNotYetValid), "native_tls_cert_expired", "classifyUrlNotYetValidExpired")
        try checkClassify(URLError(.serverCertificateUntrusted), "native_tls_untrusted", "classifyUrlUntrusted")
        try checkClassify(URLError(.serverCertificateHasUnknownRoot), "native_tls_untrusted", "classifyUrlUnknownRoot")
        // "No secure connection" is not a verdict on the certificate: the
        // handshake status CFNetwork attaches says what happened.
        func handshake(_ status: OSStatus?, posix: Int32? = nil) -> NSError {
            var inner: [String: Any] = [:]
            if let status = status {
                inner = ["_kCFStreamErrorDomainKey": 3, "_kCFStreamErrorCodeKey": Int(status), "_kCFNetworkCFStreamSSLErrorOriginalValue": Int(status)]
            }
            if let posix = posix { inner[NSUnderlyingErrorKey] = NSError(domain: NSPOSIXErrorDomain, code: Int(posix)) }
            var outer: [String: Any] = [NSUnderlyingErrorKey: NSError(domain: "kCFErrorDomainCFNetwork", code: NSURLErrorSecureConnectionFailed, userInfo: inner)]
            if let status = status { outer["_kCFStreamErrorDomainKey"] = 3; outer["_kCFStreamErrorCodeKey"] = Int(status) }
            return NSError(domain: NSURLErrorDomain, code: NSURLErrorSecureConnectionFailed, userInfo: outer)
        }
        try checkClassify(URLError(.secureConnectionFailed), "native_tls_handshake_failed", "classifySecureConnectionFailedIsNotUntrusted")
        for status in [errSSLClosedNoNotify, errSSLClosedAbort, errSSLClosedGraceful, errSSLTransportReset] {
            try checkClassify(handshake(status), "native_tls_handshake_interrupted", "classifyHandshakeClosed\(status)")
        }
        try checkClassify(handshake(nil, posix: ECONNRESET), "native_tls_handshake_interrupted", "classifyHandshakeConnectionReset")
        for status in [errSSLPeerHandshakeFail, errSSLPeerProtocolVersion, errSSLProtocol, errSSLNegotiation, errSSLPeerInternalError, errSSLPeerUnknownCA] {
            try checkClassify(handshake(status), "native_tls_handshake_failed", "classifyHandshakeFailed\(status)")
        }
        // A status that does name this device's own certificate verdict keeps it.
        for status in [errSSLXCertChainInvalid, errSSLBadCert, errSSLUnknownRootCert, errSSLNoRootCert] {
            try checkClassify(handshake(status), "native_tls_untrusted", "classifyHandshakeCertificate\(status)")
        }
        try checkClassify(handshake(errSSLCertExpired), "native_tls_cert_expired", "classifyHandshakeCertificateExpired")
        try checkClassify(handshake(errSSLHostNameMismatch), "native_tls_hostname_mismatch", "classifyHandshakeHostnameMismatch")
        // CFNetwork may carry the errno of a refused socket only in its stream keys.
        let streamRefused = NSError(domain: NSURLErrorDomain, code: NSURLErrorCannotConnectToHost,
                                    userInfo: ["_kCFStreamErrorDomainKey": 1, "_kCFStreamErrorCodeKey": Int(ECONNREFUSED)])
        try checkClassify(streamRefused, "native_connection_refused", "classifyStreamErrnoRefused")
        let streamOther = NSError(domain: NSURLErrorDomain, code: NSURLErrorCannotConnectToHost,
                                  userInfo: ["_kCFStreamErrorDomainKey": 4, "_kCFStreamErrorCodeKey": Int(ECONNREFUSED)])
        try checkClassify(streamOther, "native_host_unreachable", "classifyStreamErrnoOnlyFromPosixDomain")
        try detailChecks(handshake(errSSLClosedNoNotify))
    }
    /// The details are fixed words and integers: what the page accepts, and
    /// nothing that names a host, an address or a certificate.
    static func wellFormedDetail(_ detail: String?) -> Bool {
        guard let detail = detail, detail.utf8.count <= 120 else { return false }
        let token = "(?:step=(?:lookup|identity|request)|trust=(?:none|seen|ok|failed)|(?:url|ssl|posix|sec|ms)=-?[0-9]{1,10})"
        return detail.range(of: "^\(token)(?: \(token)){0,9}$", options: .regularExpression) != nil
    }
    static func detailChecks(_ interrupted: NSError) throws {
        let secret = URL(string: "https://private-host.example.test:8443/api/tls-identity?nonce=secret")!
        var info = interrupted.userInfo
        info[NSURLErrorFailingURLErrorKey] = secret; info[NSURLErrorFailingURLStringErrorKey] = secret.absoluteString
        info[NSLocalizedDescriptionKey] = "An SSL error has occurred for private-host.example.test"
        let described = HubNetworkError.describe(NSError(domain: interrupted.domain, code: interrupted.code, userInfo: info),
                                                 step: "identity", trust: HubTrustProgress.none, elapsed: 0.021)
        try check(described.code == "native_tls_handshake_interrupted"
                    && described.detail == "step=identity trust=none url=-1200 ssl=\(errSSLClosedNoNotify) ms=21", "describeHandshakeDetail")
        try check(wellFormedDetail(described.detail) && !described.detail!.contains("private") && !described.detail!.contains("8443"), "describeDetailCarriesNoHost")
        let rejected = HubNetworkError.describe(HubNetworkError("native_tls_untrusted"), step: "identity", trust: .failed, trustStatus: errSecNotTrusted, elapsed: 0.004)
        try check(rejected.code == "native_tls_untrusted" && rejected.detail == "step=identity trust=failed sec=\(errSecNotTrusted) ms=4", "describeTrustVerdict")
        // What one step described is not rewritten by a later one.
        let again = HubNetworkError.describe(rejected, step: "request", trust: .ok)
        try check(again.code == rejected.code && again.detail == rejected.detail, "describeKeepsFirstDetail")
        try check(HubNetworkError.describe(HubNetworkError("native_request_cancelled")).detail == nil, "describeAddsNothingWithoutFacts")
        try check(HubNetworkError.classify(described) == described.code, "classifyKeepsDescribedCode")
    }
    static func openSilentLoopbackListener() throws -> (Int32, Int) {
        let fd = Darwin.socket(AF_INET, SOCK_STREAM, 0)
        guard fd >= 0 else { throw HubNetworkError("silentListenerSocket") }
        var addr = sockaddr_in()
        addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        addr.sin_family = sa_family_t(AF_INET)
        addr.sin_addr.s_addr = inet_addr("127.0.0.1")
        addr.sin_port = 0
        let addrSize = socklen_t(MemoryLayout<sockaddr_in>.size)
        let bound: Int32 = withUnsafePointer(to: &addr) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { Darwin.bind(fd, $0, addrSize) }
        }
        guard bound == 0 && Darwin.listen(fd, 4) == 0 else {
            Darwin.close(fd)
            throw HubNetworkError("silentListenerBound")
        }
        var actualAddr = sockaddr_in()
        var actualLen = addrSize
        _ = withUnsafeMutablePointer(to: &actualAddr) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { Darwin.getsockname(fd, $0, &actualLen) }
        }
        return (fd, Int(UInt16(bigEndian: actualAddr.sin_port)))
    }
    static func prepareTimeoutCheck(key: String, ca: SecCertificate) async throws {
        // Verify HubTLSSession.prepare deadline surfaces native_request_timeout rather than URLError.cancelled.
        let (silentFd, silentPort) = try openSilentLoopbackListener()
        defer { Darwin.close(silentFd) }
        var prepareTimeoutCode = ""
        do {
            _ = try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<HubTLSSession, Error>) in
                queue.async {
                    do {
                        _ = try HubTLSSession.prepare(origin: "https://127.0.0.1:\(silentPort)", publicKey: key, queue: queue, anchors: [ca], timeout: 0.25) {
                            continuation.resume(with: $0)
                        }
                    } catch { continuation.resume(throwing: error) }
                }
            }
        } catch {
            prepareTimeoutCode = HubNetworkError.classify(error)
        }
        try check(prepareTimeoutCode == "native_request_timeout", "prepareDeadlineReportsTimeout")
    }
    static func main() async {
        setbuf(stdout, nil)
        let repo = CommandLine.arguments[1], scratch = CommandLine.arguments[2], receipt = CommandLine.arguments[3]
        var fixture: Fixture?, sessions: [HubTLSSession] = []
        do {
            let peer = try Fixture(repo: repo, scratch: scratch); fixture = peer
            let hub = peer.peers["hub"]!, proxy = peer.peers["proxy"]!, rotating = peer.peers["rotating"]!, key = peer.peers["key"]!
            let ca = SecCertificateCreateWithData(nil, try Data(contentsOf: URL(fileURLWithPath: scratch + "/ca.der")) as CFData)!
            try await rejects("systemTrustRejectsPrivateCa") { _ = try await prepare(hub, key, nil) }
            do { _ = try await prepare(hub.replacingOccurrences(of: "127.0.0.1", with: "localhost"), key, ca); try check(false, "hostnameMismatchRejected") }
            catch {
                let code = HubNetworkError.classify(error)
                try check(code == "native_tls_hostname_mismatch" || code == "native_tls_untrusted", "hostnameMismatchRejected")
                results["hostnameMismatchCode"] = code
            }
            try trustCauseChecks()
            try await rejects("activeProxyRejectedBeforeCredentials") { _ = try await prepare(proxy, key, ca) }
            // A command-line process does not inherit the iOS app's ATS policy.
            // Check the shipped scope separately from the transport's HTTPS guard.
            let plistData = try Data(contentsOf: URL(fileURLWithPath: repo).appendingPathComponent("client/ios/App/App/Info.plist"))
            let plist = try PropertyListSerialization.propertyList(from: plistData, format: nil) as? [String: Any]
            let expectedATS: NSDictionary = [
                "NSExceptionDomains": [
                    "100.64.0.0/10": [
                        "NSExceptionAllowsInsecureHTTPLoads": true,
                        "NSExceptionMinimumTLSVersion": "TLSv1.2",
                        "NSExceptionRequiresForwardSecrecy": true,
                    ] as [String: Any],
                ],
            ]
            try check(plist?["NSAppTransportSecurity"] as? NSDictionary == expectedATS, "atsExceptionOnlyForSharedIPv4")
            try await rejects("cleartextTailscaleRejected") { _ = try HubTLS.origin("http://100.64.0.1") }
            try await rejects("cleartextLoopbackRejected") { _ = try HubTLS.origin("http://127.0.0.1:1") }
            let real = try await prepare(hub, key, ca); sessions.append(real)
            let health = try JSONSerialization.jsonObject(with: await http(real, "/health")) as! [String: Any]
            try check(health["publicKey"] as? String == key, "realHubProofAndHttp")
            let privateKey = Curve25519.Signing.PrivateKey()
            let deviceKey = (HubTLS.spkiPrefix + privateKey.publicKey.rawRepresentation).base64EncodedString()
            // Current Hubs admit unpaired devices only with the fixture's
            // owner-issued invitation and an idempotency request ID.
            let requestId = Data(SHA256.hash(data: HubTLS.spkiPrefix + privateKey.publicKey.rawRepresentation)).base64EncodedString()
                .replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")
            let pairBody: [String: Any] = ["deviceId": "ios-core-test", "name": "Isolated Foundation", "platform": "ios", "publicKey": deviceKey,
                                           "invite": peer.peers["invite"]!, "requestId": requestId]
            let paired = try JSONSerialization.jsonObject(with: await http(real, "/api/pair", body: JSONSerialization.data(withJSONObject: pairBody))) as! [String: Any]
            try check(try peer.command("approve:" + (paired["code"] as! String)) == "ok", "realOwnerPairing")
            let probe = SocketProbe(), ws = try await socket(real, probe: probe), nonce = String(repeating: "a", count: 43)
            try await send(ws, ["v": 1, "type": "hello", "deviceId": "ios-core-test", "nonce": nonce, "protocolVersions": [1], "capabilities": [], "cursors": [:]])
            let challenge = try await message(ws)
            let signed = Data("tarocub/device/v1\0ios-core-test\0\(challenge["nonce"] as! String)\0\(nonce)".utf8)
            try await send(ws, ["v": 1, "type": "auth", "signature": privateKey.signature(for: signed).base64EncodedString()])
            let ready = try await message(ws)
            try check(ready["type"] as? String == "ready", "nativeSocketAuthentication")
            let chats = try await http(real, "/api/conversations", authorization: ready["sessionToken"] as? String)
            try check(String(data: chats, encoding: .utf8) == "[]", "authenticatedHttp")
            let closed: Int = try await withCheckedThrowingContinuation { continuation in
                queue.async {
                    probe.closed = { continuation.resume(with: $0) }
                    queue.asyncAfter(deadline: .now() + 8) { if let callback = probe.closed { probe.closed = nil; callback(.failure(HubNetworkError("close_timeout"))) } }
                    ws.cancel(with: .normalClosure, reason: nil)
                }
            }
            try check(closed == 1000, "nativeLocalCloseCallback")
            results["socketEvents"] = queue.sync { probe.events }
            let rotatingSession = try await prepare(rotating, key, ca); sessions.append(rotatingSession)
            let upload = Data(repeating: 0x61, count: 8 * 1024 * 1024)
            let echoed = try await http(rotatingSession, "/api/echo", body: upload)
            try check(echoed.count == upload.count && SHA256.hash(data: echoed) == SHA256.hash(data: upload), "upload8MiB")
            try await rejects("redirectRejected") { _ = try await http(rotatingSession, "/api/redirect") }
            let bigProbe = SocketProbe(), big = try await socket(rotatingSession, probe: bigProbe)
            try await big.send(.string("$audit:oversize"))
            try await rejects("nativeMessageBufferLimit") { _ = try await big.receive() }
            big.cancel()
            try check(try peer.command("rotate") == "ok", "certificateRotated")
            try await rejects("staleHttpPinRejected") { _ = try await http(rotatingSession, "/health") }
            try await rejects("staleSocketPinRejected") { _ = try await socket(rotatingSession, probe: SocketProbe()) }
            let fresh = try await prepare(rotating, key, ca); sessions.append(fresh)
            _ = try await http(fresh, "/health"); try check(true, "freshSignedCertificateRecovers")
            // The watched proxy presents another leaf and no CA: refused before any request.
            let before = try peer.command("stats"), wanted = Data(SHA256.hash(data: SecCertificateCopyData(ca) as Data)).base64EncodedString()
            let code: String = await withCheckedContinuation { continuation in
                queue.async { do { _ = try HubAuthorityProbe.start(origin: proxy, sha256: wanted, queue: queue) { result in
                    if case .failure(let error) = result { continuation.resume(returning: HubNetworkError.classify(error)) } else { continuation.resume(returning: "ok") }
                } } catch { continuation.resume(returning: "threw") } }
            }
            try check(try code == "tls_identity_mismatch" && peer.command("stats") == before, "certificateLookupSendsNoRequest")
            try await managerChecks(peer, ca, token: ready["sessionToken"] as! String)
            let stats = try JSONSerialization.jsonObject(with: Data(peer.command("stats").utf8)) as! [String: Any]
            try check(stats["sensitive"] as? Int == 0, "zeroProxySensitiveRequests")
            try classifyErrorChecks()
            try await prepareTimeoutCheck(key: key, ca: ca)
            try await desktopTlsTailscaleChecks(repo: repo, scratch: scratch)
            results["proxy"] = stats; results["ok"] = true
        } catch { results["ok"] = false; results["error"] = String(describing: error); print("FAILED", error) }
        queue.sync { sessions.forEach { $0.cancelAll() } }
        fixture?.stop()
        try? JSONSerialization.data(withJSONObject: results, options: [.prettyPrinted, .sortedKeys]).write(to: URL(fileURLWithPath: receipt))
        exit(results["ok"] as? Bool == true ? 0 : 1)
    }
}
