// iOS の拡張 `FandheCountControl` の入口。コントロールセンターに置く「押すと回数が 1 増える」コントロール（iOS 18+）。
// 押下は拡張プロセスの `AppIntent.perform()` で、App Group コンテナの回数ファイルを「読む → +1 → 原子的に書く」。
// 本体（`src/apple.rs` の `AppGroupQuickSettingsTile`）は同じファイルを読むだけ。
// 失敗（コンテナが取れない・壊れた内容・溢れ・書けない）は throw して数えたことにしない。回数・パスはログに出さない。
// 保存の形式は macOS の `platforms/apple/FandheTextWidget/Sources/FandheTextWidget/FandheCountControl.swift` と揃える。
import AppIntents
import SwiftUI
import WidgetKit

/// 回数ファイル名。Rust 側 `COUNT_FILE_NAME`（key "quick_settings_count" の 16 進符号化）と一致させる。
private let countFileName = "717569636b5f73657474696e67735f636f756e74"

/// 押下の保存失敗。理由（パス・OS の文言）は持たない。
enum CountError: Error {
    case containerUnavailable
    case corrupt
    case overflow
}

/// 回数ファイルの読み・増加・保存。拡張プロセス内の排他は `NSLock`。
enum CountStore {
    private static let lock = NSLock()

    /// ASCII 数字だけを受理する。空・符号・空白・改行は `corrupt`、UInt64 を超える値は `overflow`。
    static func parse(_ data: Data) throws -> UInt64 {
        guard !data.isEmpty, data.allSatisfy({ $0 >= 0x30 && $0 <= 0x39 }) else { throw CountError.corrupt }
        guard let text = String(data: data, encoding: .utf8), let value = UInt64(text) else {
            throw CountError.overflow
        }
        return value
    }

    /// 1 回の押下を数える。失敗したら throw し、ファイルは変えない。ファイルが無ければ 0 から数える。
    static func increment() throws {
        lock.lock()
        defer { lock.unlock() }
        // 記号名 quick-settings は Cargo.toml の app-groups と揃える。ID は gen が出す表から引く。
        guard
            let id = (Bundle.main.object(forInfoDictionaryKey: "FandheAppGroups") as? [String: String])?["quick-settings"],
            let dir = FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: id)
        else {
            throw CountError.containerUnavailable
        }
        let url = dir.appendingPathComponent(countFileName)
        var current: UInt64 = 0
        if FileManager.default.fileExists(atPath: url.path) {
            current = try parse(try Data(contentsOf: url))
        }
        guard current < UInt64.max else { throw CountError.overflow }
        // `.atomic` は一時ファイルへ書いて置換する。失敗時は元のファイルが残る。
        try Data(String(current + 1).utf8).write(to: url, options: .atomic)
    }
}

/// 押下で回数を 1 増やす操作。
struct FandheCountIntent: AppIntent {
    static let title: LocalizedStringResource = "Fandhe カウントを増やす"

    func perform() async throws -> some IntentResult {
        try CountStore.increment()
        return .result()
    }
}

/// 表示名は `fandhe_core::screens::quick_settings_tile_show::CONTROL_TITLE` と一致させる。
struct FandheCountControl: ControlWidget {
    static let kind = "com.fandhe.quick-settings-tile.count"

    var body: some ControlWidgetConfiguration {
        StaticControlConfiguration(kind: Self.kind) {
            ControlWidgetButton(action: FandheCountIntent()) {
                Label("Fandhe カウント", systemImage: "plus.circle")
            }
        }
        .displayName("Fandhe カウント")
        .description("押すと回数が 1 増えます。アプリで回数を確認できます。")
    }
}

@main
struct FandheCountControlBundle: WidgetBundle {
    var body: some Widget {
        FandheCountControl()
    }
}
