// iOS の拡張 `FandheTextWidget` の入口。ウィジェット本体は `apple/widget/FandheTextWidget.swift`（macOS と共用）。
// macOS の入口はコントロールも束ねるためアプリ側（`platforms/apple/FandheTextWidget`）にある。
import SwiftUI
import WidgetKit

@main
struct FandheTextWidgetBundle: WidgetBundle {
    var body: some Widget {
        FandheTextWidget()
    }
}
