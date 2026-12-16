// iOS の拡張 `FandheFileProvider` の入口。App Group の共有コンテナの `file-provider/` を Files アプリに出す
// File Provider（複製型）。本体（`src/contract.rs` の `DirFileProvider`）と同じフォルダ・配置 `<id>/<表示名>`・規則を使い、
// 書類の写しを持たず毎回フォルダを読む。約束は `src/contract.rs` の「iOS」節。名前・ID・パス・中身はログに出さない。
import CryptoKit
import FileProvider
import UniformTypeIdentifiers

/// Rust 側 `crate::contract` の定数・規則と一致させる（`src/contract.rs` の試験が突き合わせる）。
enum Rules {
    static let folderName = "file-provider"
    static let maxNameBytes = 255
    static let maxIdLen = 64
    static let maxIdTries = 8
    /// OS に渡した ID の記録（コンテナ直下。拡張だけが使う）。決まりは docs/architecture/ios-file-provider-changes.md。
    static let knownFileName = "file-provider-known"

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
            self.init(dir: c.appendingPathComponent(Rules.folderName, isDirectory: true))
        } else {
            self.init(dir: nil)
        }
    }

    /// 置き場を直に渡す（試験用の入口）。
    init(dir: URL?) {
        self.dir = dir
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

    /// 一覧の指紋（ID・サイズ・更新時刻）。anchor の後半に使う。
    static func fingerprint(_ docs: [Doc]) -> Data {
        let line = docs.sorted { $0.id < $1.id }.map {
            "\($0.id):\($0.size):\($0.modified?.timeIntervalSince1970 ?? -1)\n"
        }.joined()
        return Data(SHA256.hash(data: Data(line.utf8)))
    }

    /// anchor は記録の最新番号（8 バイト）と指紋をつなぐ。
    static func anchor(_ last: UInt64, _ fingerprint: Data) -> NSFileProviderSyncAnchor {
        NSFileProviderSyncAnchor(rawValue: Data((0..<8).map { UInt8(truncatingIfNeeded: last >> (56 - 8 * $0)) }) + fingerprint)
    }

    /// `anchor` の逆。形の違う anchor（指紋だけの旧形式を含む）は番号 0・指紋なし。
    static func parse(_ a: NSFileProviderSyncAnchor) -> (last: UInt64, fingerprint: Data) {
        let raw = a.rawValue
        guard raw.count == 8 + 32 else { return (0, Data()) }
        return (raw.prefix(8).reduce(0) { $0 << 8 | UInt64($1) }, Data(raw.dropFirst(8)))
    }

    /// 記録の中身。行の形は `<id>`・`-<n>:<id>`・`=<n>`。
    struct Known {
        var live: [String] = []
        var dead: [(n: UInt64, id: String)] = []
        var floor: UInt64 = 0
        var last: UInt64 { max(floor, dead.map(\.n).max() ?? 0) }

        /// 記録に無い ID だけを live に足す。消えた ID（dead）は live に戻さない（一覧に戻る経路が無い。決まりの §3）。
        mutating func add(_ ids: [String]) {
            var seen = Set(live).union(dead.map(\.id))
            live += ids.filter { seen.insert($0).inserted }
        }
    }

    /// 記録を `flock` の中で読み、`body` で直し、変わっていれば一時ファイル＋rename で書き戻す。
    /// - 前提: 一覧（`list`）は `body` の中で読む。ロックの外で読むと、読んだ後に `createRecorded` が
    ///   足した ID を「記録にあって一覧に無い」＝消えた扱いにし、`Known.add` が二度と live に戻さない
    /// - エラー: 記録を読み書きできなければ `writeFailed`（呼び出し側は OS に ID を渡さない）。
    ///   `body` が throw すれば記録を書かずにそのまま投げる
    private func edit<T>(_ body: (inout Known) throws -> T) throws -> T {
        let base = try root().deletingLastPathComponent()
        let url = base.appendingPathComponent(Rules.knownFileName, isDirectory: false)
        let fd = open(base.appendingPathComponent(Rules.knownFileName + ".lock").path, O_RDWR | O_CREAT, 0o600)
        guard fd >= 0 else { throw Failure.writeFailed }
        defer { close(fd) }
        guard flock(fd, LOCK_EX) == 0 else { throw Failure.writeFailed }
        let text: String
        do {
            text = String(decoding: try Data(contentsOf: url), as: UTF8.self)
        } catch where Store.notFound(error) {
            text = ""
        } catch {
            throw Failure.writeFailed
        }
        var k = Known()
        for line in text.split(separator: "\n").map(String.init) {
            if line.hasPrefix("=") {
                if let n = UInt64(line.dropFirst()) { k.floor = max(k.floor, n) }
            } else if line.hasPrefix("-") {
                let p = line.dropFirst().split(separator: ":", maxSplits: 1).map(String.init)
                if p.count == 2, let n = UInt64(p[0]), Rules.validId(p[1]) { k.dead.append((n, p[1])) }
            } else if Rules.validId(line) {
                k.live.append(line)
            }
        }
        let result = try body(&k)
        let out = (k.live + k.dead.map { "-\($0.n):\($0.id)" } + (k.floor > 0 ? ["=\(k.floor)"] : []))
            .map { $0 + "\n" }.joined()
        if out != text {
            do {
                try Data(out.utf8).write(to: url, options: .atomic)
            } catch {
                throw Failure.writeFailed
            }
        }
        return result
    }

    /// OS に渡す ID を記録に足す。
    func record(_ ids: [String]) throws {
        try edit { $0.add(ids) }
    }

    /// 一覧の列挙。今の一覧を読み、その ID を記録に足して返す。
    func listRecorded() throws -> [Doc] {
        try edit { k in
            let docs = try list()
            k.add(docs.map(\.id))
            return docs
        }
    }

    /// 今の anchor（間引いた番号 `floor` と今の一覧の指紋）。
    /// 最新番号にしないのは、ほかの列挙器が記録しただけでこの列挙器へまだ返していない削除を飛ばさないため。
    /// `floor` より後の削除は一覧に無い ID なので、OS が知らなければ `didDeleteItems` は何もしない。
    func currentAnchor() throws -> NSFileProviderSyncAnchor {
        try edit { k in Store.anchor(k.floor, Store.fingerprint(try list())) }
    }

    /// 変更列挙。今の一覧を読んで記録し、記録にあって一覧に無い ID を新しい番号で消えた ID にし、
    /// 今の一覧・番号が `since` より大きい消えた ID・最新番号を返す。`workingSet` なら `since` 以下を間引く。
    /// - 戻り値: `since` が最新番号より大きい・間引き済みなら nil（`syncAnchorExpired`。記録は変えない）
    func changes(since: UInt64, workingSet: Bool) throws -> (docs: [Doc], deleted: [String], last: UInt64)? {
        try edit { k in
            guard since >= k.floor, since <= k.last else { return nil }
            let docs = try list()
            let ids = docs.map(\.id)
            k.add(ids)
            let current = Set(ids)
            let n = k.last + 1
            k.dead += k.live.filter { !current.contains($0) }.map { (n, $0) }
            k.live.removeAll { !current.contains($0) }
            // working set の消費者は 1 つで since より前へ戻らない（決まりの §2）。
            if workingSet {
                k.dead.removeAll { $0.n <= since }
                k.floor = since
            }
            return (docs, k.dead.filter { $0.n > since }.map(\.id), k.last)
        }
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

    /// 書類の中身を `src` で置き換える。ID のサブフォルダに 2 つ目を置かないよう、フォルダ直下の一時ファイルと入れ替える。
    /// 書類のファイルが無ければ（消えた・消えかけ）作り直さず `noSuchItem`。消えた ID を一覧に戻さないため
    /// （記録は戻った ID を live に戻さない。決まりは docs/architecture/ios-file-provider-changes.md §3）。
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
        // RENAME_SWAP は入れ替え先が無ければ ENOENT で失敗する（rename と違い作らない）。
        if renamex_np(tmp.path, d.url.path, UInt32(RENAME_SWAP)) != 0 {
            let gone = errno == ENOENT
            try? FileManager.default.removeItem(at: tmp)
            throw gone ? Failure.noSuchItem : Failure.writeFailed
        }
        // 入れ替え後の一時ファイルは前の中身。消せずに残っても ID の規則外なので一覧に出ない。
        try? FileManager.default.removeItem(at: tmp)
    }

    /// `create` して ID を記録に足す（OS が作った書類）。記録できなければ作った書類を消して throw。
    func createRecorded(name: String, from src: URL?) throws -> Doc {
        let d = try create(name: name, from: src)
        do {
            try record([d.id])
        } catch {
            try? delete(d)
            throw error
        }
        return d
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

/// ルートと working set の列挙。どちらもルート直下の全書類。変更の正は working set で、ルートは補助。
final class Enumerator: NSObject, NSFileProviderEnumerator {
    private let store: Store
    private let workingSet: Bool

    init(store: Store, workingSet: Bool) {
        self.store = store
        self.workingSet = workingSet
    }

    func invalidate() {}

    func enumerateItems(for observer: NSFileProviderEnumerationObserver, startingAt page: NSFileProviderPage) {
        do {
            observer.didEnumerate(try store.listRecorded().map(Item.init))
            observer.finishEnumerating(upTo: nil)
        } catch {
            observer.finishEnumeratingWithError(Failure.clean(error, Failure.readFailed))
        }
    }

    /// `anchor` より後に消えた ID を `didDeleteItems`、指紋が `anchor` と違えば今の全書類を `didUpdateItems` で返す。
    /// 取り込み直しでは写しのある書類が残るので、`syncAnchorExpired` は記録で返せないときだけ。
    /// 新しい書類も `didUpdate` で返す。変更の observer に挿入の別の口は無い
    /// （SDK `NSFileProviderEnumerating.h` の `didUpdateItems:`「Send updates to existing items, or insert new items」）。
    func enumerateChanges(for observer: NSFileProviderChangeObserver, from anchor: NSFileProviderSyncAnchor) {
        do {
            let (since, was) = Store.parse(anchor)
            guard let (docs, deleted, last) = try store.changes(since: since, workingSet: workingSet) else {
                return observer.finishEnumeratingWithError(NSFileProviderError(.syncAnchorExpired))
            }
            let now = Store.fingerprint(docs)
            if !deleted.isEmpty { observer.didDeleteItems(withIdentifiers: deleted.map { NSFileProviderItemIdentifier($0) }) }
            if now != was { observer.didUpdate(docs.map(Item.init)) }
            observer.finishEnumeratingChanges(upTo: Store.anchor(last, now), moreComing: false)
        } catch {
            observer.finishEnumeratingWithError(Failure.clean(error, Failure.readFailed))
        }
    }

    func currentSyncAnchor(completionHandler: @escaping (NSFileProviderSyncAnchor?) -> Void) {
        completionHandler(try? store.currentAnchor())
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
            completionHandler(Item(try store.createRecorded(name: itemTemplate.filename, from: url)), [], false, nil)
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
        return Enumerator(store: store, workingSet: containerItemIdentifier == .workingSet)
    }
}
