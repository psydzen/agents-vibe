import Darwin
import Foundation

struct Account: Codable, Identifiable {
    struct Usage: Codable {
        struct Window: Codable {
            let pct: Double
            var resetsAt: String?
            // Claude reset times carry fractional seconds, which the ISO 8601 strategy rejects.
            var reset: Date? { resetsAt.flatMap { try? Date($0.replacing(#/\.\d+/#, with: ""), strategy: .iso8601) } }
        }
        let fiveHour: Window?
        let sevenDay: Window?
    }

    let number: Int
    let provider: String
    let alias: String?
    let email: String
    let usage: Usage?
    let usageStatus: String
    var lastGoodUsage: Usage?
    var lastGoodFetchedAt: String?

    var id: Int { number }
    var name: String { alias ?? (email.isEmpty ? "Account #\(number)" : email) }
    var isCached: Bool { usage == nil && usageStatus == "unavailable" && lastGoodUsage != nil }
    var displayedUsage: Usage? { isCached ? lastGoodUsage : usage }
    var fiveHourText: String { percentage(displayedUsage?.fiveHour) }
    var sevenDayText: String { percentage(displayedUsage?.sevenDay) }

    var status: String {
        guard isCached else { return usageStatus.replacingOccurrences(of: "_", with: " ") }
        guard let lastGoodFetchedAt, let date = try? Date(lastGoodFetchedAt, strategy: .iso8601) else { return "Cached" }
        return "Cached · " + date.formatted(date: .abbreviated, time: .shortened)
    }

    private func percentage(_ window: Usage.Window?) -> String {
        (isCached && window != nil ? "~" : "") + percent(window)
    }
}

struct AccountList: Decodable {
    let accounts: [Account]
}

struct Snapshot: Codable {
    static let kind = "AgentsVibeUsage"
    static let interval: TimeInterval = 5 * 60
    static let retryInterval: TimeInterval = 3 * 60

    // NSHomeDirectory inside a widget points to its sandbox container.
    static var file: URL {
        let home = getpwuid(getuid()).map { URL(fileURLWithPath: String(cString: $0.pointee.pw_dir)) }
            ?? FileManager.default.homeDirectoryForCurrentUser
        return home.appendingPathComponent("Library/Application Support/Agents Vibe Widget/usage.json")
    }

    let collected: Date
    let accounts: [Account]
    var refreshInterval: TimeInterval {
        accounts.contains { $0.usageStatus == "unavailable" } ? Self.retryInterval : Self.interval
    }

    func needsRefresh(at now: Date, rosterChanged: Date?) -> Bool {
        now < collected || now.timeIntervalSince(collected) >= refreshInterval || (rosterChanged ?? .distantPast) > collected
    }

    static func read() -> Self? {
        guard let data = try? Data(contentsOf: file) else { return nil }
        return try? JSONDecoder().decode(Self.self, from: data)
    }

    func write() throws {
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

func countdown(to reset: Date?, from now: Date) -> String {
    guard let reset else { return "" }
    let minutes = Int(reset.timeIntervalSince(now) / 60)
    if minutes < 1 { return "now" }
    if minutes < 60 { return "\(minutes)m" }
    return minutes < 48 * 60 ? "\(minutes / 60)h" : "\(minutes / 1440)d"
}
