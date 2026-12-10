import Foundation

@main
struct UsageChecks {
    static func main() throws {
        // Given a mixed roster with a partial quota and an inaccessible account
        let json = """
        {"accounts":[
          {"number":1,"provider":"codex","alias":"Work","email":"a@example.test","usageStatus":"ok","usage":{"fiveHour":{"pct":0}}},
          {"number":2,"provider":"claude","email":"b@example.test","usageStatus":"token_expired","usage":null},
          {"number":3,"provider":"codex","email":"","usageStatus":"ok","usage":{"sevenDay":{"pct":100}}}
        ]}
        """
        // When the list output is decoded and consecutive widget pages are requested
        let accounts = try JSONDecoder().decode(AccountList.self, from: Data(json.utf8)).accounts
        let start = Date(timeIntervalSince1970: 0)
        let snapshot = Snapshot(collected: start, accounts: accounts)
        let first = snapshot.page(at: start, size: 2)
        let second = snapshot.page(at: start.addingTimeInterval(300), size: 2)
        let third = snapshot.page(at: start.addingTimeInterval(600), size: 2)

        // Then every slot is visible, including the failed account and the partial final page
        precondition(first.rows.map(\.name) == ["Work", "b@example.test"])
        precondition(first.rows.last?.status == "token expired")
        precondition(accounts[0].usage?.fiveHour?.pct == 0 && percent(accounts[0].usage?.sevenDay) == "—")
        precondition(second.rows.map(\.name) == ["Account #3"] && second.index == second.count)
        precondition(third.rows.map(\.id) == first.rows.map(\.id))

        // Given a first-run snapshot, when rendered, then it has no rows
        let empty = Snapshot(collected: start, accounts: [])
        precondition(empty.page(at: start, size: 2).rows.isEmpty)

        // Given a failed refresh, an expired login and a recovered account
        let response = """
        {"accounts":[
          {"number":1,"provider":"codex","email":"","usageStatus":"unavailable","usage":null,"lastGoodUsage":{"sevenDay":{"pct":31}},"lastGoodFetchedAt":"2026-12-09T22:00:00Z"},
          {"number":2,"provider":"claude","email":"","usageStatus":"token_expired","usage":null,"lastGoodUsage":{"fiveHour":{"pct":70}}},
          {"number":3,"provider":"codex","email":"","usageStatus":"ok","usage":{"fiveHour":{"pct":4}}}
        ]}
        """
        // When the collector writes the snapshot and the widget reads it back
        let mixed = try JSONDecoder().decode(AccountList.self, from: Data(response.utf8))
        let encoded = try JSONEncoder().encode(Snapshot(collected: start, accounts: mixed.accounts))
        let restored = try JSONDecoder().decode(Snapshot.self, from: encoded)
        // Then only the unavailable account shows marked history, and the next retry is earlier
        let stale = restored.accounts[0]
        precondition(stale.sevenDayText == "~" + percent(.init(pct: 31)) && stale.fiveHourText == "—")
        precondition(stale.status.hasPrefix("Cached · "))
        precondition(restored.accounts[1].displayedUsage == nil && restored.accounts[1].status == "token expired")
        precondition(restored.accounts[2].fiveHourText == percent(.init(pct: 4)))
        precondition(restored.refreshInterval == Snapshot.retryInterval && snapshot.refreshInterval == Snapshot.interval)

        // A renamed or added account is due immediately, even after a recent collection.
        let later = start.addingTimeInterval(10)
        precondition(snapshot.needsRefresh(at: later, rosterChanged: later))
        precondition(!snapshot.needsRefresh(at: later, rosterChanged: start))
        precondition(snapshot.needsRefresh(at: start.addingTimeInterval(Snapshot.interval), rosterChanged: nil))

        // Both CLI reset formats count down from the rendered entry's time.
        let plain = Account.Usage.Window(pct: 1, resetsAt: "1970-01-03T00:00:00Z")
        let fractional = Account.Usage.Window(pct: 1, resetsAt: "1970-01-01T00:24:59.957222+00:00")
        precondition(countdown(to: plain.reset, from: start) == "2d")
        precondition(countdown(to: fractional.reset, from: start) == "24m")
        precondition(countdown(to: plain.reset, from: start.addingTimeInterval(86_400)) == "24h")
        precondition(countdown(to: fractional.reset, from: start.addingTimeInterval(3_600)) == "now")
        precondition(countdown(to: Account.Usage.Window(pct: 1).reset, from: start).isEmpty)
    }
}
