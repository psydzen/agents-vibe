import SwiftUI
import WidgetKit

private enum CollectionError: Error, LocalizedError {
    case missingBinary, failed
    var errorDescription: String? {
        switch self {
        case .missingBinary: return "Install the CLI at ~/Hustle/agents/bin/agents-vibe."
        case .failed: return "Could not read usage. Run agents-vibe list --json --fetch-all to check the CLI."
        }
    }
}

private func collect(force: Bool) throws -> Snapshot {
    let files = FileManager.default
    let directory = Snapshot.file.deletingLastPathComponent()
    try files.createDirectory(at: directory, withIntermediateDirectories: true,
                              attributes: [.posixPermissions: 0o700])
    let lock = open(directory.appendingPathComponent("refresh.lock").path, O_CREAT | O_RDWR | O_CLOEXEC, 0o600)
    guard lock >= 0 else { throw CollectionError.failed }
    defer { close(lock) }
    guard flock(lock, LOCK_EX) == 0 else { throw CollectionError.failed }

    let started = Date()
    let home = ProcessInfo.processInfo.environment["AGENTS_VIBE_HOME"].flatMap { $0.isEmpty ? nil : $0 }
        ?? files.homeDirectoryForCurrentUser.appendingPathComponent(".agents-vibe").path
    let roster = URL(fileURLWithPath: home).appendingPathComponent("sequence.json")
    let changed = try? roster.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate
    if !force, let previous = Snapshot.read(), !previous.needsRefresh(at: started, rosterChanged: changed) {
        return previous
    }
    let cli = FileManager.default.homeDirectoryForCurrentUser
        .appendingPathComponent("Hustle/agents/bin/agents-vibe")
    guard FileManager.default.isExecutableFile(atPath: cli.path) else { throw CollectionError.missingBinary }
    let task = Process()
    task.executableURL = cli
    task.arguments = ["list", "--json", "--fetch-all"]
    let pipe = Pipe()
    task.standardOutput = pipe
    task.standardError = FileHandle.nullDevice
    task.standardInput = FileHandle.nullDevice
    try task.run()
    let data = try pipe.fileHandleForReading.readToEnd() ?? Data()
    task.waitUntilExit()
    guard task.terminationStatus == 0 else { throw CollectionError.failed }
    let list = try JSONDecoder().decode(AccountList.self, from: data)
    let snapshot = Snapshot(collected: started, accounts: list.accounts)
    try snapshot.write()
    WidgetCenter.shared.reloadTimelines(ofKind: Snapshot.kind)
    return snapshot
}

@MainActor
final class Collector: NSObject, NSApplicationDelegate, ObservableObject {
    @Published var snapshot = Snapshot.read()
    @Published var message: String?
    @Published var busy = false
    private var timer: Timer?

    func applicationDidFinishLaunching(_ notification: Notification) {
        refresh()
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }

    func refresh(force: Bool = false) {
        guard !busy else { return }
        timer?.invalidate()
        busy = true
        Task { [self] in
            let delay: TimeInterval
            do {
                let result = try await Task.detached(priority: .utility) { try collect(force: force) }.value
                snapshot = result
                delay = result.refreshInterval
                message = nil
            } catch {
                delay = Snapshot.retryInterval
                message = (error as? CollectionError)?.errorDescription ?? "Usage refresh failed."
            }
            busy = false
            timer = Timer.scheduledTimer(withTimeInterval: delay, repeats: false) { [weak self] _ in
                Task { @MainActor in self?.refresh() }
            }
        }
    }
}

@main
enum EntryPoint {
    @MainActor static func main() async {
        if CommandLine.arguments.dropFirst().first == "--background-refresh" {
            do { _ = try collect(force: false) } catch { exit(EXIT_FAILURE) }
            // Keep the one-shot process alive for the WidgetCenter connection round trip.
            await withCheckedContinuation { completed in
                WidgetCenter.shared.getCurrentConfigurations { _ in completed.resume() }
            }
        } else {
            UsageApp.main()
        }
    }
}

struct UsageApp: App {
    @NSApplicationDelegateAdaptor(Collector.self) var collector

    var body: some Scene {
        WindowGroup("Agents Vibe Usage") {
            VStack(alignment: .leading) {
                HStack {
                    if let date = collector.snapshot?.collected {
                        Text("Updated \(date.formatted(date: .abbreviated, time: .shortened))")
                    }
                    Spacer()
                    Button(collector.busy ? "Refreshing…" : "Refresh") { collector.refresh(force: true) }
                        .disabled(collector.busy)
                }
                if let message = collector.message { Text(message).foregroundStyle(.secondary) }
                if let accounts = collector.snapshot?.accounts, !accounts.isEmpty {
                    Table(accounts) {
                        TableColumn("Account", value: \.name)
                        TableColumn("Provider", value: \.provider)
                        TableColumn("5h used", value: \.fiveHourText)
                        TableColumn("7d used", value: \.sevenDayText)
                        TableColumn("Status", value: \.status)
                    }
                } else if collector.snapshot != nil {
                    Text("Add an account with agents-vibe add.")
                }
            }
            .padding().frame(minWidth: 570, minHeight: 180)
        }
    }
}
