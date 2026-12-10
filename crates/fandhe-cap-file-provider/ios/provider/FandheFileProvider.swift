// iOS の拡張 `FandheFileProvider` の入口。App Group の共有コンテナの `file-provider/` を Files アプリに出す
// File Provider（複製型）。本体（`src/contract.rs` の `DirFileProvider`）と同じフォルダ・配置 `<id>/<表示名>`・規則を使い、
// 写しを持たず毎回フォルダを読む。約束は `src/contract.rs` の「iOS」節。名前・ID・パス・中身はログに出さない。
import CryptoKit
import FileProvider
import UniformTypeIdentifiers

/// Rust 側 `crate::contract` の定数・規則と一致させる（`src/contract.rs` の試験が突き合わせる）。
enum Rules {
    static let folderName = "file-provider"
    static let maxNameBytes = 255
    static let maxIdLen = 64
    static let maxIdTries = 8

    /// Rust `validate_name` と同じ表（先頭の "." は書記素でなくバイトで見る）。空・先頭 "."（"."・".." を含む）・"/"・制御文字（NUL を含む）・255 バイト超を拒否する。
    static func validName(_ n: String) -> Bool {
        !n.isEmpty && n.utf8.first != 0x2E && n.utf8.count <= maxNameBytes
            && !n.unicodeScalars.contains { $0 == "/" || $0.properties.generalCategory == .control }
    }

    /// Rust `validate_id` と同じ表。ASCII 英数字のみ・空でない・maxIdLen 以下。
    static func validId(_ id: String) -> Bool {
        !id.isEmpty && id.utf8.count <= maxIdLen
            && id.utf8.allSatisfy { (0x30...0x39).contains($0) || (0x41...0x5A).contains($0) || (0x61...0x7A).contains($0) }
    }

    /// 新しい書類 ID（小文字 16 進 32 桁、乱数 122 bit）。一意性は呼び出し側の mkdir が確かめる。
    static func newId() -> String {
        UUID().uuidString.replacingOccurrences(of: "-", with: "").lowercased()
    }
}

/// 返すエラー。userInfo を持たない（パス・名前を出さない）。
enum Failure {
    static let noSuchItem = NSFileProviderError(.noSuchItem) as Error
    static let unavailable = NSError(domain: NSCocoaErrorDomain, code: NSFeatureUnsupportedError) as Error
    static let rejected = NSError(domain: NSCocoaErrorDomain, code: NSFeatureUnsupportedError) as Error
    static let invalidName = NSError(domain: NSCocoaErrorDomain, code: NSFileWriteInvalidFileNameError) as Error
    static let readFailed = NSError(domain: NSCocoaErrorDomain, code: NSFileReadUnknownError) as Error
    static let writeFailed = NSError(domain: NSCocoaErrorDomain, code: NSFileWriteUnknownError) as Error

    /// OS へ返す直前に通す。userInfo（パス・名前を含みうる）を持つ Foundation のエラーを、無いなら
    /// `noSuchItem`、それ以外は `fallback` に置き換える。
    static func clean(_ e: Error, _ fallback: Error) -> Error {
        let n = e as NSError
        if n.userInfo.isEmpty { return e }
        return Store.notFound(e) ? noSuchItem : fallback
    }
}

/// 1 書類（`<dir>/<id>/<name>` の通常ファイル）。
struct Doc {
    let id: String
    let name: String
    let url: URL
    let size: Int64
    let modified: Date?
}

/// 書類の置き場。コンテナが取れなければ全操作が `unavailable`（成功に見せない）。
struct Store {
    let dir: URL?

    init() {
        // 記号名 file-provider は Cargo.toml の app-groups と揃える。ID は gen が出す表から引く。
        if let id = (Bundle.main.object(forInfoDictionaryKey: "FandheAppGroups") as? [String: String])?["file-provider"],
           let c = FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: id) {
            dir = c.appendingPathComponent(Rules.folderName, isDirectory: true)
        } else {
            dir = nil
        }
    }

    func root() throws -> URL {
        guard let dir else { throw Failure.unavailable }
        return dir
    }

    static func notFound(_ e: Error) -> Bool {
        let n = e as NSError
        if n.domain == NSCocoaErrorDomain, n.code == NSFileReadNoSuchFileError || n.code == NSFileNoSuchFileError { return true }
        return n.domain == NSPOSIXErrorDomain && n.code == Int(ENOENT)
    }

    /// シンボリックリンクを辿らずに種類を読む。無ければ nil、それ以外の失敗は throw。
    private static func type(_ url: URL) throws -> FileAttributeType? {
        do {
            return try FileManager.default.attributesOfItem(atPath: url.path)[.type] as? FileAttributeType
        } catch where notFound(error) {
            return nil
        }
    }

    /// ID を 1 書類として読む。規則外・作りかけ（中身が 1 つの通常ファイルでない）・無いは nil。I/O 失敗は throw。
    func doc(_ id: String) throws -> Doc? {
        let dir = try root()
        guard Rules.validId(id) else { return nil }
        let sub = dir.appendingPathComponent(id, isDirectory: true)
        guard try Store.type(sub) == .typeDirectory else { return nil }
        let names: [String]
        do {
            names = try FileManager.default.contentsOfDirectory(atPath: sub.path)
        } catch where Store.notFound(error) {
            return nil
        }
        guard names.count == 1, let name = names.first, Rules.validName(name) else { return nil }
        let url = sub.appendingPathComponent(name, isDirectory: false)
        let attrs: [FileAttributeKey: Any]
        do {
            attrs = try FileManager.default.attributesOfItem(atPath: url.path)
        } catch where Store.notFound(error) {
            return nil
        }
        guard attrs[.type] as? FileAttributeType == .typeRegular else { return nil }
        return Doc(
            id: id, name: name, url: url,
            size: (attrs[.size] as? NSNumber)?.int64Value ?? 0,
            modified: attrs[.modificationDate] as? Date)
    }

    /// 一覧。フォルダが無ければ 0 件。1 件でも読めなければ throw（飛ばして成功にしない）。
    func list() throws -> [Doc] {
        let dir = try root()
        let names: [String]
        do {
            names = try FileManager.default.contentsOfDirectory(atPath: dir.path)
        } catch where Store.notFound(error) {
            return []
        }
        // 並びは Rust の `list` と同じ（表示名のバイト順、同名は ID 順）。
        return try names.compactMap { try doc($0) }.sorted {
            $0.name.utf8.elementsEqual($1.name.utf8)
                ? $0.id < $1.id : $0.name.utf8.lexicographicallyPrecedes($1.name.utf8)
        }
    }

    /// 一覧の指紋（ID・サイズ・更新時刻）。working set の sync anchor に使う。
    func fingerprint() throws -> Data {
        let line = try list().sorted { $0.id < $1.id }.map {
            "\($0.id):\($0.size):\($0.modified?.timeIntervalSince1970 ?? -1)\n"
        }.joined()
        return Data(SHA256.hash(data: Data(line.utf8)))
    }

    /// 通常ファイルの `src` を新しい ID の書類として置く。失敗は作りかけをファイル→サブフォルダの順に消して throw。
    func create(name: String, from src: URL?) throws -> Doc {
        let dir = try root()
        guard Rules.validName(name) else { throw Failure.invalidName }
        if let src, try Store.type(src) != .typeRegular { throw Failure.rejected }
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        for _ in 0..<Rules.maxIdTries {
            let id = Rules.newId()
            let sub = dir.appendingPathComponent(id, isDirectory: true)
            if mkdir(sub.path, 0o755) != 0 {
                if errno == EEXIST { continue }
                throw Failure.writeFailed
            }
            let file = sub.appendingPathComponent(name, isDirectory: false)
            do {
                if let src {
                    try FileManager.default.copyItem(at: src, to: file)
                } else if !FileManager.default.createFile(atPath: file.path, contents: nil) {
                    throw Failure.writeFailed
                }
                guard let d = try doc(id) else { throw Failure.writeFailed }
                return d
            } catch {
                try? FileManager.default.removeItem(at: file)
                rmdir(sub.path)
                throw Failure.writeFailed
            }
        }
        throw Failure.writeFailed
    }

    /// 書類の中身を `src` で置き換える。ID のサブフォルダに 2 つ目を置かないよう、フォルダ直下の一時ファイルから rename する。
    /// サブフォルダが消えていれば作り直さず `noSuchItem`。
    func replace(_ d: Doc, from src: URL) throws {
        let dir = try root()
        guard try Store.type(src) == .typeRegular else { throw Failure.rejected }
        let tmp = dir.appendingPathComponent(".tmp-" + Rules.newId(), isDirectory: false)
        do {
            try FileManager.default.copyItem(at: src, to: tmp)
        } catch {
            try? FileManager.default.removeItem(at: tmp)
            throw Failure.writeFailed
        }
        if rename(tmp.path, d.url.path) != 0 {
            let gone = errno == ENOENT
            try? FileManager.default.removeItem(at: tmp)
            throw gone ? Failure.noSuchItem : Failure.writeFailed
        }
    }

    /// ファイル→ID のサブフォルダの順に消す。失敗は握りつぶさない。
    func delete(_ d: Doc) throws {
        do {
            try FileManager.default.removeItem(at: d.url)
        } catch {
            throw Store.notFound(error) ? Failure.noSuchItem : Failure.writeFailed
        }
        if rmdir(d.url.deletingLastPathComponent().path) != 0 { throw Failure.writeFailed }
    }

    /// 書類の更新日時を `date` にする。
    func touch(_ d: Doc, _ date: Date) throws {
        do {
            try FileManager.default.setAttributes([.modificationDate: date], ofItemAtPath: d.url.path)
        } catch {
            throw Store.notFound(error) ? Failure.noSuchItem : Failure.writeFailed
        }
    }

    /// 書類を引く。無い・規則外は `noSuchItem`。
    func lookup(_ identifier: NSFileProviderItemIdentifier) throws -> Doc {
        guard let d = try doc(identifier.rawValue) else { throw Failure.noSuchItem }
        return d
    }
}

/// Files に見せる 1 項目。名前の変更・移動・ゴミ箱は capabilities に出さない。
final class Item: NSObject, NSFileProviderItem {
    let itemIdentifier: NSFileProviderItemIdentifier
    let parentItemIdentifier: NSFileProviderItemIdentifier = .rootContainer
    let filename: String
    let contentType: UTType
    let documentSize: NSNumber?
    let contentModificationDate: Date?
    let capabilities: NSFileProviderItemCapabilities
    let itemVersion: NSFileProviderItemVersion

    init(_ d: Doc) {
        itemIdentifier = NSFileProviderItemIdentifier(d.id)
        filename = d.name
        let ext = (d.name as NSString).pathExtension
        contentType = UTType(filenameExtension: ext) ?? .data
        documentSize = NSNumber(value: d.size)
        contentModificationDate = d.modified
        capabilities = [.allowsReading, .allowsWriting, .allowsDeleting]
        let v = Data("\(d.size):\(d.modified?.timeIntervalSince1970 ?? -1)".utf8)
        itemVersion = NSFileProviderItemVersion(contentVersion: v, metadataVersion: v)
    }

    /// ルート（名前は OS がドメインの表示名で出す）。
    init(rootNamed name: String) {
        itemIdentifier = .rootContainer
        filename = name
        contentType = .folder
        documentSize = nil
        contentModificationDate = nil
        capabilities = [.allowsReading, .allowsContentEnumerating, .allowsAddingSubItems]
        let v = Data("root".utf8)
        itemVersion = NSFileProviderItemVersion(contentVersion: v, metadataVersion: v)
    }
}

/// ルートと working set の列挙。どちらもルート直下の全書類。
final class Enumerator: NSObject, NSFileProviderEnumerator {
    private let store: Store

    init(store: Store) {
        self.store = store
    }

    func invalidate() {}

    func enumerateItems(for observer: NSFileProviderEnumerationObserver, startingAt page: NSFileProviderPage) {
        do {
            observer.didEnumerate(try store.list().map(Item.init))
            observer.finishEnumerating(upTo: nil)
        } catch {
            observer.finishEnumeratingWithError(Failure.clean(error, Failure.readFailed))
        }
    }

    /// 指紋が前回と同じなら変更なし、違えば `syncAnchorExpired` で OS に列挙し直させる。
    func enumerateChanges(for observer: NSFileProviderChangeObserver, from anchor: NSFileProviderSyncAnchor) {
        do {
            let now = try store.fingerprint()
            if now == anchor.rawValue {
                observer.finishEnumeratingChanges(upTo: anchor, moreComing: false)
            } else {
                observer.finishEnumeratingWithError(NSFileProviderError(.syncAnchorExpired))
            }
        } catch {
            observer.finishEnumeratingWithError(Failure.clean(error, Failure.readFailed))
        }
    }

    func currentSyncAnchor(completionHandler: @escaping (NSFileProviderSyncAnchor?) -> Void) {
        completionHandler((try? store.fingerprint()).map { NSFileProviderSyncAnchor(rawValue: $0) })
    }
}

@objc(FandheFileProviderExtension)
final class FandheFileProviderExtension: NSObject, NSFileProviderReplicatedExtension {
    private let domain: NSFileProviderDomain
    private let store = Store()

    required init(domain: NSFileProviderDomain) {
        self.domain = domain
        super.init()
    }

    func invalidate() {}

    func item(
        for identifier: NSFileProviderItemIdentifier, request: NSFileProviderRequest,
        completionHandler: @escaping (NSFileProviderItem?, Error?) -> Void
    ) -> Progress {
        if identifier == .rootContainer {
            completionHandler(Item(rootNamed: domain.displayName), nil)
        } else {
            do {
                completionHandler(Item(try store.lookup(identifier)), nil)
            } catch {
                completionHandler(nil, Failure.clean(error, Failure.readFailed))
            }
        }
        return Progress()
    }

    /// 一時置き場へ複写して渡す（書類のファイルそのものを OS に渡さない）。
    func fetchContents(
        for itemIdentifier: NSFileProviderItemIdentifier, version requestedVersion: NSFileProviderItemVersion?,
        request: NSFileProviderRequest, completionHandler: @escaping (URL?, NSFileProviderItem?, Error?) -> Void
    ) -> Progress {
        do {
            let d = try store.lookup(itemIdentifier)
            guard let tmpDir = try NSFileProviderManager(for: domain)?.temporaryDirectoryURL() else {
                throw Failure.readFailed
            }
            let tmp = tmpDir.appendingPathComponent(UUID().uuidString, isDirectory: false)
            do {
                try FileManager.default.copyItem(at: d.url, to: tmp)
            } catch {
                try? FileManager.default.removeItem(at: tmp)
                throw Failure.readFailed
            }
            completionHandler(tmp, Item(d), nil)
        } catch {
            completionHandler(nil, nil, Failure.clean(error, Failure.readFailed))
        }
        return Progress()
    }

    /// ルート直下の通常ファイルだけを作る。フォルダ・リンク・パッケージ・ルート以外の親は拒否する。
    func createItem(
        basedOn itemTemplate: NSFileProviderItem, fields: NSFileProviderItemFields, contents url: URL?,
        options: NSFileProviderCreateItemOptions = [], request: NSFileProviderRequest,
        completionHandler: @escaping (NSFileProviderItem?, NSFileProviderItemFields, Bool, Error?) -> Void
    ) -> Progress {
        do {
            let type = itemTemplate.contentType ?? .data
            guard itemTemplate.parentItemIdentifier == .rootContainer,
                  !type.conforms(to: .directory), !type.conforms(to: .symbolicLink)
            else { throw Failure.rejected }
            completionHandler(Item(try store.create(name: itemTemplate.filename, from: url)), [], false, nil)
        } catch {
            completionHandler(nil, [], false, Failure.clean(error, Failure.writeFailed))
        }
        return Progress()
    }

    /// 中身と更新日時の書き換えだけを受ける。名前の変更・移動は拒否する。
    /// 実際に書いたフィールドだけを済みとし、ほかは `remainingFields` で返す（済んだことにしない）。
    /// - `.contents` なのに中身の URL が無いときは書けないので `writeFailed`
    /// - 更新日時が nil のときは保存せず、未処理として残す
    func modifyItem(
        _ item: NSFileProviderItem, baseVersion version: NSFileProviderItemVersion, changedFields: NSFileProviderItemFields,
        contents newContents: URL?, options: NSFileProviderModifyItemOptions = [], request: NSFileProviderRequest,
        completionHandler: @escaping (NSFileProviderItem?, NSFileProviderItemFields, Bool, Error?) -> Void
    ) -> Progress {
        do {
            var d = try store.lookup(item.itemIdentifier)
            if (changedFields.contains(.filename) && item.filename != d.name)
                || (changedFields.contains(.parentItemIdentifier) && item.parentItemIdentifier != .rootContainer) {
                throw Failure.rejected
            }
            var done: NSFileProviderItemFields = [.filename, .parentItemIdentifier]
            if changedFields.contains(.contents) {
                guard let newContents else { throw Failure.writeFailed }
                try store.replace(d, from: newContents)
                done.insert(.contents)
            }
            if changedFields.contains(.contentModificationDate), let date = item.contentModificationDate ?? nil {
                try store.touch(d, date)
                done.insert(.contentModificationDate)
            }
            d = try store.lookup(item.itemIdentifier)
            completionHandler(Item(d), changedFields.subtracting(done), false, nil)
        } catch {
            completionHandler(nil, [], false, Failure.clean(error, Failure.writeFailed))
        }
        return Progress()
    }

    func deleteItem(
        identifier: NSFileProviderItemIdentifier, baseVersion version: NSFileProviderItemVersion,
        options: NSFileProviderDeleteItemOptions = [], request: NSFileProviderRequest,
        completionHandler: @escaping (Error?) -> Void
    ) -> Progress {
        do {
            try store.delete(try store.lookup(identifier))
            completionHandler(nil)
        } catch {
            completionHandler(Failure.clean(error, Failure.writeFailed))
        }
        return Progress()
    }

    func enumerator(
        for containerItemIdentifier: NSFileProviderItemIdentifier, request: NSFileProviderRequest
    ) throws -> NSFileProviderEnumerator {
        guard containerItemIdentifier == .rootContainer || containerItemIdentifier == .workingSet else {
            throw Failure.noSuchItem
        }
        return Enumerator(store: store)
    }
}
