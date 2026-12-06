// REQ-3 / TASK-3.3-S4: visionOS ウィンドウ（1 ウィンドウ＋1 操作要素）の表示専任ビュー。
//
// 責務分割の意図: 状態の生成・`FandheSwiftUIBridge` 経由でのスナップショット
// 取得・イベントディスパッチは `VisionScreenModel` に閉じ込め、本ビューは受け取った
// `labelText` / `buttonLabel` の表示とタップ操作の委譲のみに徹する（watchOS 側 `ContentView`
// と同じ分割方針）。ブリッジ由来のテキスト表示＋ボタン（1 操作要素）を並べる。
import SwiftUI

struct ContentView: View {
    /// 生成・保持は `FandheVisionApp`（`@main` エントリ）側が担う（1 画面 1 モデルの構成）。
    let model: VisionScreenModel

    var body: some View {
        VStack(spacing: 24) {
            Text(model.labelText)

            // ボタンラベルが確定していない場合（スナップショット未取得・ボタンノード不在）は
            // 無効化表示とし、存在しない操作をユーザーへ提示しない。
            Button(model.buttonLabel ?? "操作不可") {
                model.activateElement()
            }
            .disabled(model.buttonLabel == nil)
        }
        .padding(40)
    }
}
