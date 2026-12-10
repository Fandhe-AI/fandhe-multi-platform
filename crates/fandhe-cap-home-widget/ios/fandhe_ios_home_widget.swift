// ホーム画面ウィジェットの iOS の薄層。`src/ios.rs` から呼ばれる。
// `WidgetCenter` は Swift 専用 API で ObjC から呼べないため、`@_cdecl` で C ABI を公開する
// （`build.rs` が swiftc で静的ライブラリ化してリンクする）。
//
// # ABI
//
// - `fandhe_ios_home_widget_container(buf, cap) -> Int`: App Group コンテナのパスを UTF-8 で `buf` へ書き、
//   バイト数を返す。App Group ID（Info.plist の `FandheAppGroups.widget`。`cargo fandhe gen` が出す）が無い・コンテナが取れない・
//   `cap` に入らないときは -1。終端の NUL は書かない。
// - `fandhe_ios_home_widget_reload()`: 全ウィジェットの再描画を要求する（結果は返らない）。
import Foundation
import WidgetKit

@_cdecl("fandhe_ios_home_widget_container")
public func fandheIosHomeWidgetContainer(_ buf: UnsafeMutablePointer<UInt8>, _ cap: Int) -> Int {
    guard
        let group = (Bundle.main.object(forInfoDictionaryKey: "FandheAppGroups") as? [String: String])?["widget"],
        let url = FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: group)
    else {
        return -1
    }
    let bytes = Array(url.path.utf8)
    guard bytes.count <= cap else { return -1 }
    buf.update(from: bytes, count: bytes.count)
    return bytes.count
}

@_cdecl("fandhe_ios_home_widget_reload")
public func fandheIosHomeWidgetReload() {
    WidgetCenter.shared.reloadAllTimelines()
}
