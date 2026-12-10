/// 共有の受け取り（iOS）の Share Extension。共有されたテキスト（無ければ URL）を 1 件、App Group の
/// 共有コンテナの `share-receive/` へ 1 ファイルで置き、画面を出さずに閉じる。検査は本体（`src/ios.rs`）が読むときに行う。
/// - 名前: `<受信時刻 ms の 16 桁>-<UUID>.txt`。原子的に書く（本体は名前順に読み、`.` 始まりの一時ファイルは読まない）
/// - 上限（`MAX_TEXT_BYTES`）を超える本文は上限 + 1 バイトで切って置き、本体が上限超過の拒否に数える
/// - 取れなかったときは空のファイルを置き、本体が拒否に数える
/// - 置けなかった（コンテナの取得・作成・書き込みの失敗）ときは完了させず、エラーで閉じる（共有元に失敗が見える）
/// - 本文はログへ出さない
import UIKit
import UniformTypeIdentifiers

@objc(FandheShareViewController)
final class FandheShareViewController: UIViewController {
    /// `src/lib.rs` の `MAX_TEXT_BYTES` + 1。
    private static let limit = 16 * 1024 + 1

    override func viewDidLoad() {
        super.viewDidLoad()
        let items = extensionContext?.inputItems as? [NSExtensionItem] ?? []
        Self.sharedData(items.flatMap { $0.attachments ?? [] }) { data in
            DispatchQueue.main.async {
                do {
                    try Self.store(data.prefix(Self.limit))
                    self.extensionContext?.completeRequest(returningItems: nil)
                } catch {
                    self.extensionContext?.cancelRequest(withError: error)
                }
            }
        }
    }

    /// テキストを優先し、無ければ URL。どちらも取れなければ空。
    private static func sharedData(_ providers: [NSItemProvider], _ done: @escaping (Data) -> Void) {
        let text = UTType.plainText.identifier
        let url = UTType.url.identifier
        if let p = providers.first(where: { $0.hasItemConformingToTypeIdentifier(text) }) {
            p.loadItem(forTypeIdentifier: text) { item, _ in
                switch item {
                case let s as String: done(Data(s.utf8))
                case let d as Data: done(d)
                default: done(Data())
                }
            }
        } else if let p = providers.first(where: { $0.hasItemConformingToTypeIdentifier(url) }) {
            p.loadItem(forTypeIdentifier: url) { item, _ in
                done((item as? URL).map { Data($0.absoluteString.utf8) } ?? Data())
            }
        } else {
            done(Data())
        }
    }

    /// App Group の ID は Info.plist の `FandheAppGroups`（`cargo fandhe gen` が出す）から引く。
    private static func store(_ data: Data) throws {
        guard
            let id = (Bundle.main.object(forInfoDictionaryKey: "FandheAppGroups") as? [String: String])?["share"],
            let root = FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: id)
        else { throw CocoaError(.fileNoSuchFile) }
        let dir = root.appendingPathComponent("share-receive", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let ms = UInt64(max(Date().timeIntervalSince1970, 0) * 1000)
        let name = String(format: "%016llu-%@.txt", ms, UUID().uuidString)
        try data.write(to: dir.appendingPathComponent(name), options: .atomic)
    }
}
