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
    }
}
