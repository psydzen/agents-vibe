import Darwin
import Foundation

struct Account: Codable, Identifiable {
    struct Usage: Codable {
        struct Window: Codable { let pct: Double }
        let fiveHour: Window?
        let sevenDay: Window?
    }

    let number: Int
    let provider: String
    let alias: String?
    let email: String
    let usage: Usage?
    let usageStatus: String

    var id: Int { number }
    var name: String { alias ?? (email.isEmpty ? "Account #\(number)" : email) }
    var status: String { usageStatus.replacingOccurrences(of: "_", with: " ") }
}

struct AccountList: Decodable {
    let accounts: [Account]
}

struct Snapshot: Codable {
    static let kind = "AgentsVibeUsage"
    static let interval: TimeInterval = 15 * 60

    // NSHomeDirectory inside a widget points to its sandbox container.
    static var file: URL {
        let home = getpwuid(getuid()).map { URL(fileURLWithPath: String(cString: $0.pointee.pw_dir)) }
            ?? FileManager.default.homeDirectoryForCurrentUser
        return home.appendingPathComponent("Library/Application Support/Agents Vibe Widget/usage.json")
    }

    let collected: Date
    let accounts: [Account]

    static func read() -> Self? {
        guard let data = try? Data(contentsOf: file) else { return nil }
        return try? JSONDecoder().decode(Self.self, from: data)
    }

    func write() throws {
        let directory = Self.file.deletingLastPathComponent()
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true,
                                               attributes: [.posixPermissions: 0o700])
        try JSONEncoder().encode(self).write(to: Self.file, options: .atomic)
    }

    // Anchor rotation to the clock so a collector refresh cannot restart on page one.
    func page(at date: Date, size: Int) -> (rows: ArraySlice<Account>, index: Int, count: Int) {
        let count = max(1, (accounts.count + size - 1) / size)
        let index = Int(date.timeIntervalSince1970 / 300) % count
        let first = index * size
        return (accounts.dropFirst(first).prefix(size), index + 1, count)
    }
}

func percent(_ window: Account.Usage.Window?) -> String {
    guard let window else { return "—" }
    return (window.pct / 100).formatted(.percent.precision(.fractionLength(0)))
}
