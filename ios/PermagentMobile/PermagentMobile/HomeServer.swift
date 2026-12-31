import Foundation
import Security

/// The home server pair is independent of both the Mac hub and the read-only alert key.
struct HomePair: Equatable, Sendable {
    let host: String
    let pin: String
    private let secret: String

    init(code: String) throws {
        guard code.utf8.count < 256 else { throw HomeError.code }
        let parts = code.trimmingCharacters(in: .whitespacesAndNewlines).components(separatedBy: ":")
        guard parts.count == 4, parts[0] == "permagent-home-v1",
              parts[2].wholeMatch(of: /[0-9a-f]{64}/) != nil,
              parts[3].wholeMatch(of: /[0-9a-f]{64}/) != nil else { throw HomeError.code }
        let ip = parts[1].components(separatedBy: ".").compactMap { UInt8($0) }
        guard ip.count == 4, ip.map(String.init).joined(separator: ".") == parts[1],
              ip[0] == 100, (64...127).contains(ip[1]) else { throw HomeError.code }
        host = parts[1]
        pin = parts[2]
        secret = parts[3]
    }

    private static var key: [String: Any] {
        [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: "ai.permagent.home-server",
         kSecAttrAccount as String: "manual-control"]
    }

    static func load() throws -> Self? {
        var query = key
        query[kSecReturnData as String] = true
        var value: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &value)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let data = value as? Data else { throw HomeError.keychain }
        return try Self(code: String(decoding: data, as: UTF8.self))
    }

    func save() throws {
        let data = Data("permagent-home-v1:\(host):\(pin):\(secret)".utf8)
        let attrs: [String: Any] = [kSecValueData as String: data,
                                   kSecAttrAccessible as String: kSecAttrAccessibleWhenUnlockedThisDeviceOnly]
        var result = SecItemUpdate(Self.key as CFDictionary, attrs as CFDictionary)
        if result == errSecItemNotFound {
            result = SecItemAdd(Self.key.merging(attrs) { _, v in v } as CFDictionary, nil)
        }
        guard result == errSecSuccess else { throw HomeError.keychain }
    }

    static func forget() throws {
        let status = SecItemDelete(key as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else { throw HomeError.keychain }
    }

    func request(_ route: String, body: Data? = nil, key: String? = nil) throws -> URLRequest {
        guard (["home", "schema"].contains(route) || route.wholeMatch(of: /tools\/[a-z][a-z0-9_]*\.[a-z][a-z0-9_]*/) != nil),
              let url = URL(string: "https://\(host):8920/henry-media/v1/\(route)") else { throw HomeError.schema }
        var req = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData)
        req.setValue("Bearer " + secret, forHTTPHeaderField: "Authorization")
        if let body {
            guard body.count <= 16384 else { throw HomeError.input("Request size") }
            req.httpMethod = "POST"
            req.httpBody = body
            req.setValue("application/json", forHTTPHeaderField: "Content-Type")
            req.setValue(key, forHTTPHeaderField: "Idempotency-Key")
        }
        return req
    }

    func send(_ req: URLRequest) async throws -> Data {
        let config = URLSessionConfiguration.ephemeral
        config.urlCache = nil
        config.httpCookieStorage = nil
        config.urlCredentialStorage = nil
        config.timeoutIntervalForResource = 15
        let session = URLSession(configuration: config)
        defer { session.invalidateAndCancel() }
        let tls = PinnedHomeTLS(host: host, port: 8920, pin: pin)
        let (stream, response) = try await session.bytes(for: req, delegate: tls)
        guard let http = response as? HTTPURLResponse, http.url == req.url else { throw HomeError.response }
        switch http.statusCode {
        case 401: throw HomeError.rejected
        case 403: throw HomeError.denied
        case 409: throw HomeError.conflict
        case 422: throw HomeError.input("Arguments")
        case 200: break
        default: throw HomeError.response
        }
        guard http.mimeType == "application/json" else { throw HomeError.response }
        var data = Data()
        for try await byte in stream {
            guard data.count < 2_097_152 else { throw HomeError.response }
            data.append(byte)
        }
        return data
    }

    func catalog() async throws -> HomeCatalog {
        try HomeCatalog.parse(await send(request("schema")))
    }

    func devices(_ command: HomeCommand? = nil) async throws -> HomeDevices {
        let body = try command.map { try JSONEncoder().encode($0) }
        let data = try await send(request("home", body: body))
        return try JSONDecoder().decode(HomeReply<HomeDevices>.self, from: data).checked()
    }

    func run(_ call: HomeCall) async throws -> HomeResult {
        let data = try await send(request("tools/" + call.name, body: call.body, key: call.key))
        return try HomeResult(data: data)
    }
}

/// Only use plain strings for untrusted titles and provider fields. Full response
/// details are available for copying IDs to a follow-up tool.
struct HomeResult: Sendable {
    struct Item: Identifiable {
        let id: Int
        let title: String
        let detail: String
    }

    let fields: [Item]
    let raw: String
    let empty: Bool

    init(data: Data) throws {
        guard let envelope = try JSONSerialization.jsonObject(with: data) as? [String: Any],
              envelope["ok"] as? Bool == true, let result = envelope["result"] as? [String: Any] else { throw HomeError.response }
        let pretty = try JSONSerialization.data(withJSONObject: result, options: [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes])
        raw = String(decoding: pretty, as: UTF8.self)
        var items: [Item] = []
        func add(_ title: String, _ detail: String) {
            items.append(Item(id: items.count, title: title, detail: detail))
        }
        func text(_ value: Any?) -> String? {
            if let s = value as? String { return s }
            if let n = value as? NSNumber {
                if CFGetTypeID(n) == CFBooleanGetTypeID() { return n.boolValue ? "Yes" : "No" }
                return n.stringValue
            }
            return nil
        }
        var foundList = false
        for key in result.keys.sorted() {
            let label = key.replacingOccurrences(of: "_", with: " ").capitalized
            if let rows = result[key] as? [[String: Any]] {
                foundList = true
                for row in rows {
                    let title = ["title","display_name","name","id"].compactMap { text(row[$0]) }.first ?? label
                    var details = ["year","kind","state","provider"].compactMap { text(row[$0]) }
                    if let message = (row["presentation"] as? [String: Any])?["message"] as? String { details.append(message) }
                    add(title, details.joined(separator: " · "))
                }
            } else if let dict = result[key] as? [String: Any] {
                for field in dict.keys.sorted() {
                    if let value = text(dict[field]) { add(field.replacingOccurrences(of: "_", with: " ").capitalized, value) }
                }
            } else if let value = text(result[key]), key != "untrusted_provider_data" {
                add(label, value)
            } else if let strings = result[key] as? [String], !strings.isEmpty {
                add(label, strings.joined(separator: "\n"))
            }
        }
        fields = items
        empty = foundList && items.isEmpty
    }
}

enum HomeError: LocalizedError {
    case code, keychain, rejected, denied, conflict, response, schema, input(String)
    var errorDescription: String? {
        switch self {
        case .code: "Scan a Home Server code from your own Mac."
        case .keychain: "Unlock your iPhone and try again. The Keychain was unavailable."
        case .rejected: "This phone’s code was rejected. Disconnect and pair with a new code."
        case .denied: "You don’t have access to that action. Refresh and check your selection."
        case .conflict: "That request ID is already in use. Check the queue."
        case .response: "The server couldn’t confirm this request. Check its status before retrying."
        case .schema: "This server does not support the Home Server connection."
        case .input(let field): "Check \(field.lowercased()) and try again."
        }
    }

    static func message(_ error: Error) -> String {
        (error as? HomeError)?.errorDescription ?? "Couldn’t verify a reply. Check Tailscale, the server and your pairing code."
    }
}

struct HomeReply<Result: Decodable>: Decodable {
    let ok: Bool
    let result: Result
    func checked() throws -> Result {
        guard ok else { throw HomeError.response }
        return result
    }
}

struct HomeCommand: Encodable, Equatable {
    let entity, action: String
}

struct HomeDevice: Decodable, Identifiable {
    let id, name, state: String
    let actions: [String]
    var kind: String { String(id.prefix { $0 != "." }) }
}

struct HomeDevices: Decodable {
    let setup: Bool?
    let devices: [HomeDevice]
}

struct HomeCatalog: Decodable {
    let version: Int
    let home_control: Int?
    let tools: [String: HomeTool]

    static func parse(_ data: Data) throws -> Self {
        let catalog = try JSONDecoder().decode(HomeReply<Self>.self, from: data).checked()
        guard catalog.version == 1, catalog.home_control == 1, catalog.tools.count <= 200,
              catalog.tools.keys.allSatisfy({ $0.wholeMatch(of: /[a-z][a-z0-9_]*\.[a-z][a-z0-9_]*/) != nil }) else {
            throw HomeError.schema
        }
        return catalog
    }
}

struct HomeField: Decodable {
    let type: String
    let properties: [String: HomeField]?
    let required: [String]?
    let minimum, maximum, minLength, maxLength: Int?
    let choices: [String]?

    enum CodingKeys: String, CodingKey {
        case type, properties, required, minimum, maximum, minLength, maxLength
        case choices = "enum"
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        type = try c.decode(String.self, forKey: .type)
        properties = try c.decodeIfPresent([String: HomeField].self, forKey: .properties)
        required = try c.decodeIfPresent([String].self, forKey: .required)
        minimum = try c.decodeIfPresent(Int.self, forKey: .minimum)
        maximum = try c.decodeIfPresent(Int.self, forKey: .maximum)
        minLength = try c.decodeIfPresent(Int.self, forKey: .minLength)
        maxLength = try c.decodeIfPresent(Int.self, forKey: .maxLength)
        if type == "boolean" { choices = ["true","false"] }
        else if type == "integer" { choices = try c.decodeIfPresent([Int].self, forKey: .choices)?.map(String.init) }
        else { choices = try c.decodeIfPresent([String].self, forKey: .choices) }
    }

    struct Row: Identifiable {
        let id: String
        let field: HomeField
        let needed: Bool
        var title: String { id.replacingOccurrences(of: ".", with: " · ").replacingOccurrences(of: "_", with: " ").capitalized }
    }

    func fields(prefix: String = "") -> [Row] {
        let keys = (properties ?? [:]).keys.sorted()
        return keys.flatMap { key -> [Row] in
            guard let f = properties?[key] else { return [] }
            let name = prefix + key
            if f.type == "object" { return f.fields(prefix: name+".") }
            return [Row(id: name, field: f, needed: required?.contains(key) == true)]
        }.sorted { $0.needed && !$1.needed }
    }

    func arguments(_ values: [String: String], prefix: String = "") throws -> [String: Any] {
        guard type == "object", let properties else { throw HomeError.schema }
        var output: [String: Any] = [:]
        for (key, field) in properties {
            let name = prefix + key
            if field.type == "object" {
                let sub = try field.arguments(values, prefix: name+".")
                if !sub.isEmpty { output[key] = sub }
                continue
            }
            let text = (values[name] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            if text.isEmpty && required?.contains(key) != true { continue }
            guard !text.isEmpty, field.choices?.contains(text) != false else { throw HomeError.input(name) }
            switch field.type {
            case "string":
                guard text.count >= field.minLength ?? 0, text.count <= field.maxLength ?? 16384 else { throw HomeError.input(name) }
                output[key] = text
            case "integer":
                guard let n = Int(text), n >= field.minimum ?? Int.min, n <= field.maximum ?? Int.max else { throw HomeError.input(name) }
                output[key] = n
            case "boolean": output[key] = text == "true"
            default: throw HomeError.schema
            }
        }
        return output
    }
}

struct HomeTool: Decodable {
    let input: HomeField
    let idempotency_required: Bool
}

struct HomeCall {
    let name: String
    let body: Data
    let key: String?

    init(name: String, tool: HomeTool, values: [String: String]) throws {
        self.name = name
        key = tool.idempotency_required ? UUID().uuidString : nil
        var envelope: [String: Any] = ["arguments": try tool.input.arguments(values)]
        // A stable, opaque API source for the job journal. No conversation is opened.
        if key != nil { envelope["conversation_id"] = "manual-iphone" }
        body = try JSONSerialization.data(withJSONObject: envelope, options: [.sortedKeys])
    }
}
