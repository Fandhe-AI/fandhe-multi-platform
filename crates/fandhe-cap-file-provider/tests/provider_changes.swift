// 拡張 `ios/provider/FandheFileProvider.swift` の変更列挙の検査（決まりは docs/architecture/ios-file-provider-changes.md）。
// `tests/ios_provider.rs` が macOS で拡張の Swift と一緒にコンパイルして走らせる。失敗は理由を出して終了コード 1。
import FileProvider
import Foundation

final class Changes: NSObject, NSFileProviderChangeObserver {
    var updated: Set<String> = []
    var deleted: [String] = []
    var anchor: NSFileProviderSyncAnchor?
    var error: Error?

    func didUpdate(_ items: [NSFileProviderItem]) { updated.formUnion(items.map { $0.itemIdentifier.rawValue }) }
    func didDeleteItems(withIdentifiers ids: [NSFileProviderItemIdentifier]) { deleted += ids.map(\.rawValue) }
    func finishEnumeratingChanges(upTo anchor: NSFileProviderSyncAnchor, moreComing: Bool) { self.anchor = anchor }
    func finishEnumeratingWithError(_ error: Error) { self.error = error }
}

final class Items: NSObject, NSFileProviderEnumerationObserver {
    var ids: [String] = []
    var error: Error?

    func didEnumerate(_ items: [NSFileProviderItem]) { ids += items.map { $0.itemIdentifier.rawValue } }
    func finishEnumerating(upTo nextPage: NSFileProviderPage?) {}
    func finishEnumeratingWithError(_ error: Error) { self.error = error }
}

func check(_ ok: Bool, _ what: String) {
    if !ok {
        print("失敗: \(what)")
        exit(1)
    }
}

func changes(_ e: Enumerator, from anchor: NSFileProviderSyncAnchor) -> Changes {
    let r = Changes()
    e.enumerateChanges(for: r, from: anchor)
    return r
}

func list(_ e: Enumerator) -> Items {
    let r = Items()
    e.enumerateItems(for: r, startingAt: NSFileProviderPage(NSFileProviderPage.initialPageSortedByName as Data))
    return r
}

func tempBase() -> URL {
    FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
}

func expired(_ r: Changes) -> Bool {
    (r.error as NSError?).map { $0.domain == NSFileProviderErrorDomain && $0.code == NSFileProviderError.Code.syncAnchorExpired.rawValue } ?? false
}

/// 変更列挙と作成（`createRecorded`）を別スレッドで重ねても、作った書類を消えた扱いにしない。
/// 一覧の読みと記録の更新が同じロックの外で分かれると、読んだ後に足された ID を消えた扱いにする。
func createDuringChanges() throws {
    let base = tempBase()
    defer { try? FileManager.default.removeItem(at: base) }
    let store = Store(dir: base.appendingPathComponent(Rules.folderName, isDirectory: true))
    try FileManager.default.createDirectory(at: try store.root(), withIntermediateDirectories: true)
    let ws = Enumerator(store: store, workingSet: true)
    var anchor: NSFileProviderSyncAnchor?
    ws.currentSyncAnchor { anchor = $0 }
    guard var from = anchor else { return check(false, "競合の試験で最初の anchor が取れない") }
    let lock = NSLock()
    var created: [String] = []
    var done = false
    var failure: Error?
    let maker = Thread {
        for i in 0..<300 {
            do {
                let d = try store.createRecorded(name: "r\(i).txt", from: nil)
                lock.withLock { created.append(d.id) }
            } catch {
                lock.withLock { failure = error }
                break
            }
        }
        lock.withLock { done = true }
    }
    maker.start()
    var deleted: [String] = []
    while true {
        let finished = lock.withLock { done }
        let r = changes(ws, from: from)
        check(r.error == nil, "競合の試験で変更列挙が失敗する: \(String(describing: r.error))")
        deleted += r.deleted
        from = r.anchor ?? from
        if finished { break }
    }
    check(failure == nil, "競合の試験で作成が失敗する: \(String(describing: failure))")
    let wrong = Set(created).intersection(deleted)
    check(wrong.isEmpty, "変更列挙と重なった作成の書類を消えた扱いにする: \(wrong.count) 件")
    check(Set(list(ws).ids) == Set(created), "作った書類が一覧に揃わない")
}

/// ルートの変更列挙が消えた ID を記録した直後でも、working set の `currentSyncAnchor` から尋ねればその削除を返す。
func deleteBeforeCurrentAnchor() throws {
    let base = tempBase()
    defer { try? FileManager.default.removeItem(at: base) }
    let store = Store(dir: base.appendingPathComponent(Rules.folderName, isDirectory: true))
    let ws = Enumerator(store: store, workingSet: true)
    let root = Enumerator(store: store, workingSet: false)
    let a = try store.createRecorded(name: "a.txt", from: nil)
    _ = try store.createRecorded(name: "b.txt", from: nil)
    var anchor: NSFileProviderSyncAnchor?
    root.currentSyncAnchor { anchor = $0 }
    guard let start = anchor else { return check(false, "ルートの anchor が取れない") }
    try store.delete(a)
    check(changes(root, from: start).deleted == [a.id], "ルートに消えた書類を返さない")
    anchor = nil
    ws.currentSyncAnchor { anchor = $0 }
    guard let current = anchor else { return check(false, "working set の anchor が取れない") }
    let got = changes(ws, from: current)
    check(got.deleted == [a.id], "working set がまだ受け取っていない削除を currentSyncAnchor から返さない: \(got.deleted)")
}

/// 書き換えは、ファイルを消した後・サブフォルダを消す前の書類にファイルを作り直さない（消えた ID は一覧に戻らない。
/// 決まりの §3）。戻ると記録が消えた扱いのままになり、次に消えても `didDeleteItems` で返らない。
func replaceDoesNotRevive() throws {
    let base = tempBase()
    defer { try? FileManager.default.removeItem(at: base) }
    let store = Store(dir: base.appendingPathComponent(Rules.folderName, isDirectory: true))
    let a = try store.create(name: "a.txt", from: nil)
    let src = base.appendingPathComponent("src", isDirectory: false)
    try Data("new".utf8).write(to: src)
    try store.replace(a, from: src)
    check(try Data(contentsOf: a.url) == Data("new".utf8), "書き換えが中身を置き換えない")
    try FileManager.default.removeItem(at: a.url)
    var gone = false
    do { try store.replace(a, from: src) } catch { gone = (error as NSError) == (Failure.noSuchItem as NSError) }
    check(gone, "ファイルを消した書類の書き換えが noSuchItem にならない")
    check(try store.doc(a.id) == nil, "ファイルを消した書類を書き換えで作り直す")
    let left = try FileManager.default.contentsOfDirectory(atPath: try store.root().path)
    check(left == [a.id], "書き換えの一時ファイルが残る: \(left)")
}

@main
enum Main {
    static func main() throws {
        try createDuringChanges()
        try deleteBeforeCurrentAnchor()
        try replaceDoesNotRevive()
        let base = tempBase()
        defer { try? FileManager.default.removeItem(at: base) }
        let store = Store(dir: base.appendingPathComponent(Rules.folderName, isDirectory: true))
        let ws = Enumerator(store: store, workingSet: true)
        let root = Enumerator(store: store, workingSet: false)
        let a = try store.create(name: "a.txt", from: nil)
        let b = try store.create(name: "b.txt", from: nil)
        check(list(ws).ids.count == 2, "一覧の列挙が 2 件を返さない")

        var anchor: NSFileProviderSyncAnchor?
        ws.currentSyncAnchor { anchor = $0 }
        guard let start = anchor else { return check(false, "最初の anchor が取れない") }

        let same = changes(ws, from: start)
        check(same.error == nil && same.anchor == start, "変わっていないのに anchor が進む・失敗する")
        check(same.updated.isEmpty && same.deleted.isEmpty, "変わっていないのに変更を返す")

        // 指紋だけの旧形式の anchor でも、取り込み直しにせず消えた書類を返す。
        try store.delete(a)
        let old = changes(root, from: NSFileProviderSyncAnchor(rawValue: Store.fingerprint([a, b])))
        check(old.error == nil && old.deleted == [a.id], "旧形式の anchor で消えた書類を返さない: \(String(describing: old.error))")

        let del = changes(ws, from: start)
        check(del.error == nil, "消した後の変更列挙が失敗する: \(String(describing: del.error))")
        check(del.deleted == [a.id], "消した書類を didDeleteItems で返さない: \(del.deleted)")
        check(del.updated == [b.id], "指紋が変わったのに今の全書類を返さない: \(del.updated)")
        guard let next = del.anchor else { return check(false, "消した後の anchor が無い") }
        check(next != start, "消した後も anchor が進まない")

        // 最後に尋ねた anchor（start）からもう一度尋ねられても同じものを返す。
        check(changes(ws, from: start).deleted == [a.id], "最後に尋ねた anchor から尋ね直すと消えた書類を返さない")

        // working set が next から尋ねたら、next 以下（a）を間引く。
        let c = try store.create(name: "c.txt", from: nil)
        try store.touch(b, Date(timeIntervalSince1970: 1_000_000))
        let upd = changes(ws, from: next)
        check(upd.error == nil && upd.updated == [b.id, c.id], "置いた・書き換えた書類を返さない: \(upd.updated)")
        check(upd.deleted.isEmpty, "受け取り済みの削除をまた返す: \(upd.deleted)")
        guard let after = upd.anchor else { return check(false, "書き換えた後の anchor が無い") }

        // ルートの古い anchor が間引き済みを指せば取り込み直しにする（補助なので黙って取りこぼさない）。
        check(expired(changes(root, from: start)), "間引き済みの anchor で syncAnchorExpired を返さない")

        // working set がまだ受け取っていない削除は、ルートにも返す。
        try store.delete(c)
        check(changes(root, from: after).deleted == [c.id], "working set が受け取る前の削除をルートに返さない")
        let got = changes(ws, from: after)
        check(got.deleted == [c.id], "消した書類を working set に返さない: \(got.deleted)")
        guard let latest = got.anchor else { return check(false, "c を消した後の anchor が無い") }
        check(changes(ws, from: latest).deleted.isEmpty, "受け取り済みの c をまた返す")
        let text = try String(contentsOf: base.appendingPathComponent(Rules.knownFileName), encoding: .utf8)
        check(!text.contains("-"), "受け取り済みの削除が記録に残る: \(text)")

        // 記録より新しい番号の anchor（記録が失われた）は取り込み直しにする。指紋は 32 バイトで渡す
        // （短いと `Store.parse` が番号 0 と読み、間引き済みの分岐で通ってしまう）。
        check(Store.parse(Store.anchor(1_000, Store.fingerprint([]))).last == 1_000, "試験の anchor が番号 1000 と読めない")
        check(expired(changes(ws, from: Store.anchor(1_000, Store.fingerprint([])))), "記録より新しい anchor で syncAnchorExpired を返さない")

        // 記録を書けなければ列挙を失敗にする（記録の無い ID を OS に渡さない）。
        let bad = tempBase()
        defer { try? FileManager.default.removeItem(at: bad) }
        try FileManager.default.createDirectory(
            at: bad.appendingPathComponent(Rules.knownFileName, isDirectory: true), withIntermediateDirectories: true)
        let badStore = Store(dir: bad.appendingPathComponent(Rules.folderName, isDirectory: true))
        _ = try badStore.create(name: "x.txt", from: nil)
        let badWs = Enumerator(store: badStore, workingSet: true)
        check(list(badWs).error != nil, "記録を書けないのに一覧を OS に渡す")
        check(changes(badWs, from: start).error != nil, "記録を書けないのに変更列挙が成功する")
        print("ok")
    }
}
