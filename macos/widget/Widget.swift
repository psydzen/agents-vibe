import SwiftUI
import WidgetKit

struct Entry: TimelineEntry {
    let date: Date
    let snapshot: Snapshot?
}

struct Provider: TimelineProvider {
    func placeholder(in context: Context) -> Entry {
        let sample = Account(number: 1, provider: "codex", alias: "Personal", email: "",
                             usage: .init(fiveHour: .init(pct: 24), sevenDay: .init(pct: 61)), usageStatus: "ok")
        return Entry(date: .now, snapshot: Snapshot(collected: .now, accounts: [sample]))
    }

    func getSnapshot(in context: Context, completion: @escaping (Entry) -> Void) {
        completion(context.isPreview ? placeholder(in: context) : Entry(date: .now, snapshot: Snapshot.read()))
    }

    func getTimeline(in context: Context, completion: @escaping (Timeline<Entry>) -> Void) {
        let now = Date()
        let snapshot = Snapshot.read()
        let nextSlot = (floor(now.timeIntervalSince1970 / 300) + 1) * 300
        var entries = [Entry(date: now, snapshot: snapshot)]
        for offset in 0..<12 {
            entries.append(Entry(date: Date(timeIntervalSince1970: nextSlot + Double(offset * 300)), snapshot: snapshot))
        }
        let nextRefresh = now.addingTimeInterval(snapshot?.refreshInterval ?? Snapshot.retryInterval)
        completion(Timeline(entries: entries, policy: .after(nextRefresh)))
    }
}

struct UsageView: View {
    @Environment(\.widgetFamily) var family
    let entry: Entry
    private var compact: Bool { family == .systemSmall }

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            if let snapshot = entry.snapshot, !snapshot.accounts.isEmpty {
                let page = snapshot.page(at: entry.date, size: family == .systemLarge ? 8 : 4)
                Grid(alignment: .leading, horizontalSpacing: compact ? 3 : 8, verticalSpacing: compact ? 2 : 4) {
                    GridRow {
                        HStack(spacing: 4) {
                            if page.count > 1 { Text("\(page.index)/\(page.count)") }
                            updatedTime(snapshot)
                        }
                        Text(compact ? "5h" : "5h used")
                        Text(compact ? "7d" : "7d used")
                    }
                    .foregroundStyle(.secondary).font(.caption2)
                    ForEach(page.rows) { account in
                        GridRow {
                            HStack(spacing: 4) {
                                if !compact { Text(account.provider.capitalized).foregroundStyle(.secondary) }
                                Text(account.name).fontWeight(.medium)
                            }.frame(maxWidth: .infinity, alignment: .leading)
                            if account.displayedUsage == nil && !(compact && account.usageStatus == "unavailable") {
                                Text(account.status).foregroundStyle(.secondary).gridCellColumns(2)
                            } else {
                                cell(account.fiveHourText, account.displayedUsage?.fiveHour)
                                cell(account.sevenDayText, account.displayedUsage?.sevenDay)
                            }
                        }
                    }
                }
                .font(.caption).monospacedDigit().lineLimit(1).minimumScaleFactor(0.85).privacySensitive()
            } else {
                Text(entry.snapshot == nil ? "Open Agents Vibe Usage to load accounts." : "Add an account with agents-vibe add.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Spacer(minLength: 0)
        }
        .containerBackground(.fill.tertiary, for: .widget)
    }

    // The small tile stacks the reset countdown under the percentage to keep three columns.
    @ViewBuilder private func cell(_ text: String, _ window: Account.Usage.Window?) -> some View {
        let left = countdown(to: window?.reset, from: entry.date)
        if compact {
            VStack(alignment: .leading, spacing: 0) {
                Text(text)
                Text(left.isEmpty ? " " : left).font(.system(size: 9)).foregroundStyle(.secondary)
            }
        } else {
            Text(left.isEmpty ? text : "\(text) · \(left)")
        }
    }

    private func updatedTime(_ snapshot: Snapshot) -> some View {
        Group {
            if snapshot.accounts.contains(where: \.isCached) {
                Text("~ cached")
            } else {
                Text(snapshot.collected, style: compact ? .time : .relative)
            }
        }
            .font(.caption2).lineLimit(1)
            .foregroundStyle(entry.date.timeIntervalSince(snapshot.collected) > 2 * Snapshot.interval
                             ? Color.orange : Color.secondary)
    }
}

@main
struct UsageWidget: Widget {
    var body: some WidgetConfiguration {
        StaticConfiguration(kind: Snapshot.kind, provider: Provider()) { UsageView(entry: $0) }
            .configurationDisplayName("Agents Vibe Usage")
            .description("Five-hour and weekly usage across your Codex and Claude accounts.")
            .supportedFamilies([.systemSmall, .systemMedium, .systemLarge])
    }
}
