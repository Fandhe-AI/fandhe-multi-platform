import SwiftUI

/// TASK-5.1（REQ-5 / M4）: iOS 実機コールドスタート計測のネイティブ SDK
/// 比較アプリ（SwiftUI）のエントリポイント。
///
/// `crates/fandhe-core/src/ui/sample.rs` の `sample_screen()` と同一の 6 要素
/// （見出し・テキスト・テキスト入力・ボタン 2 種・リスト）を SwiftUI で再現し、
/// `scripts/ios/measure-cold-start.sh` が fandhe 実装（wgpu/Metal、
/// `crates/fandhe-gallery/src/demo/cold_start.rs` の `ColdStartProbe`）と同一条件で
/// 起動時間を比較するための計測専用フィクスチャである。
/// `benchmarks/` 配下に隔離しており、`platforms/` のストア提出パイプラインには
/// 影響しない（`project.yml` 冒頭のコメント参照）。
///
/// `t0` の取り方: `static let startTime` は Swift の遅延初期化規則により
/// 最初に参照された時点で評価される。`init()` の冒頭でアクセスすることで、
/// 「アプリの型がインスタンス化された最初の瞬間」（＝ SwiftUI ランタイムが
/// アプリコードへ制御を渡した最速の地点）を `t0` として確保する。
/// fandhe 側（`ios::run()` 冒頭で `Instant::now()` を取得）と厳密に同一の
/// 基準点ではない（Swift の `@main` エントリは UIApplicationMain 相当の
/// 初期化を経てからこの `init()` に到達するのに対し、Rust 側の `fn main` は
/// winit の iOS ブートストラップから直接呼ばれる）近似であることに注意する。
@main
struct FandheColdStartNativeApp: App {
    private static let startTime = Date()

    init() {
        _ = Self.startTime
        if CommandLine.arguments.contains("-clockProbe") {
            ClockProbe.run()
        }
    }

    var body: some Scene {
        WindowGroup {
            ContentView(startTime: Self.startTime)
        }
    }
}

/// iPhone の時計と Mac の時計のずれを測るための口（比較の表の実機の起動に使う。`benchmarks/README.md`）。
///
/// 実機の印（`first_frame_epoch_ms`）は iPhone の時計で、起動を指示した Mac の時刻と直接は引けない。
/// `-clockProbe` を付けて `xcrun devicectl device process launch --console` で起こすと、
/// iPhone の時刻（UNIX 時刻の ms）を 1 ms ごとに 2 秒間 1 行ずつ標準出力へ書いて終わる。
/// Mac 側は各行を受けた時刻から引いた差の最小をずれとみなす（転送の遅れのぶん大きい側へずれる）。
/// 画面は出さない。引数が無ければ何もしないので、比較の起動には関わらない。
enum ClockProbe {
    static func run() -> Never {
        let out = FileHandle.standardOutput
        for _ in 0..<2000 {
            let ms = Int64(Date().timeIntervalSince1970 * 1000)
            out.write(Data("CLOCK_PROBE_MS=\(ms);\n".utf8))
            usleep(1000)
        }
        exit(0)
    }
}
