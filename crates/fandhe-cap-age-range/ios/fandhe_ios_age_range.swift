// 年齢区分の確認（DeclaredAgeRange）の Swift 薄層。
//
// `AgeRangeService` は Swift 専用 API のため、`build.rs` が swiftc で静的ライブラリ化し弱リンクする。
// Rust の `src/ios.rs` が `@_cdecl` の C ABI 1 関数だけを呼ぶ。iOS 26 未満・旧 SDK は 1（非対応）。
//
// 契約（戻りコードの写像の SSOT は Rust の `decode`。ここは同じ表の写し）:
//   0 共有された（out に下限・上限〔-1 = 無し〕・申告の方法〔0 不明 / 1 本人 / 2 保護者 / 3 確認済み〕）/
//   1 非対応 / 2 declinedSharing / 3 notAvailable / 4 declinedOnboarding / 5 invalidRequest /
//   6 invalidAccount / 7 network / 8 表示元の画面が無い / 9 それ以外（main thread からの呼び出しを含む）
//
// - 利用者が共有確認に答えるまでブロックし、期限は掛けない。呼び出し元はワーカースレッド（main で呼ぶと 9）。
// - out はコード 0 のときだけ、戻る前に書く。Task へポインタを持ち込まない。年齢区分・エラーはログに出さない。

import Foundation
import UIKit
#if canImport(DeclaredAgeRange) && compiler(>=6.2)
import DeclaredAgeRange
#endif

/// 非同期 API の結果を 1 回だけ受け取る箱。Task とワーカーが共有するのはこれだけ。
private final class ResultBox: @unchecked Sendable {
    private let lock = NSLock()
    private var value: (Int32, Int32, Int32, Int32) = (9, -1, -1, 0)

    func set(_ v: (Int32, Int32, Int32, Int32)) {
        lock.lock()
        defer { lock.unlock() }
        value = v
    }

    func get() -> (Int32, Int32, Int32, Int32) {
        lock.lock()
        defer { lock.unlock() }
        return value
    }
}

/// 前面の window の最も上に表示中の画面。
@MainActor
private func topViewController() -> UIViewController? {
    let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
    let window = scenes.flatMap(\.windows).first(where: \.isKeyWindow) ?? scenes.first?.windows.first
    var top = window?.rootViewController
    while let presented = top?.presentedViewController {
        top = presented
    }
    return top
}

#if canImport(DeclaredAgeRange) && compiler(>=6.2)
@available(iOS 26.0, *)
private func declarationCode(_ d: AgeRangeService.AgeRangeDeclaration?) -> Int32 {
    switch d {
    case .selfDeclared?: return 1
    case .guardianDeclared?: return 2
    default: break
    }
    #if compiler(>=6.4)
    // 26.2〜26.4 の個別の確認方法（26.5 で `confirmed` に改名）は 0（不明）にする。
    if #available(iOS 26.5, *), d == .confirmed { return 3 }
    #endif
    return 0
}

@available(iOS 26.0, *)
private func errorCode(_ error: Error) -> Int32 {
    guard let e = error as? AgeRangeService.Error else { return 9 }
    switch e {
    case .notAvailable: return 3
    case .invalidRequest: return 5
    default: break
    }
    #if compiler(>=6.4)
    switch e {
    case .declinedOnboarding: return 4
    case .invalidAccount: return 6
    case .network: return 7
    default: break
    }
    #endif
    return 9
}

@available(iOS 26.0, *)
private func request(_ gates: (Int, Int, Int)) async -> (Int32, Int32, Int32, Int32) {
    guard let vc = await topViewController() else { return (8, -1, -1, 0) }
    do {
        let response = try await AgeRangeService.shared.requestAgeRange(
            ageGates: gates.0, gates.1, gates.2, in: vc)
        switch response {
        case .declinedSharing:
            return (2, -1, -1, 0)
        case .sharing(let range):
            return (0, Int32(clamping: range.lowerBound ?? -1),
                    Int32(clamping: range.upperBound ?? -1),
                    declarationCode(range.ageRangeDeclaration))
        @unknown default:
            return (9, -1, -1, 0)
        }
    } catch {
        return (errorCode(error), -1, -1, 0)
    }
}
#endif

@_cdecl("fandhe_ios_age_range_request")
public func fandhe_ios_age_range_request(
    _ gate1: Int32, _ gate2: Int32, _ gate3: Int32,
    _ outLower: UnsafeMutablePointer<Int32>, _ outUpper: UnsafeMutablePointer<Int32>,
    _ outDecl: UnsafeMutablePointer<Int32>
) -> Int32 {
    #if canImport(DeclaredAgeRange) && compiler(>=6.2)
    guard #available(iOS 26.0, *) else { return 1 }
    if Thread.isMainThread { return 9 }
    let gates = (Int(gate1), Int(gate2), Int(gate3))
    let box = ResultBox()
    let sem = DispatchSemaphore(value: 0)
    Task.detached {
        box.set(await request(gates))
        sem.signal()
    }
    sem.wait()
    let (code, lower, upper, decl) = box.get()
    if code == 0 {
        outLower.pointee = lower
        outUpper.pointee = upper
        outDecl.pointee = decl
    }
    return code
    #else
    return 1
    #endif
}
