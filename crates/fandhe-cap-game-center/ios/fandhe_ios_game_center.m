// 「ゲームのサインイン」: iOS 実装（GameKit）。
// `GKLocalPlayer.local.authenticateHandler` を設定し、サインイン済みかを返す。未サインインで GameKit が
// サインイン画面を渡したら main queue で出し、利用者の操作の結果（サインイン・取り消し）を待つ。
// `crates/fandhe-cap-game-center/src/ios.rs` から C ABI で呼ばれ、`build.rs` がコンパイルする。
//
// 契約:
//   fandhe_ios_game_center_start(uint64_t request_id)
//     開始を main queue へ積んですぐ戻る。main thread からの呼び出しは Rust 側が要求を作る前に弾く。
//   結果は fandhe_rust_game_center_finish(request_id, code) で渡す（「開始済み」は確定、「表示中」は保留、ほかは捨てる）。
//     0 = サインイン済み / 1 = 非対応 / 2 = 未サインイン（閉じた・拒否） / 3 = アプリが未登録
//     4 = 制限（保護者・年齢） / 5 = その他の失敗（通信等）
//   OS のサインインは fandhe_rust_game_center_try_begin が真のときだけ始める。画面は main queue で
//   fandhe_rust_game_center_try_present が真のときだけ出し、出し終えたら fandhe_rust_game_center_end_present を呼ぶ。
//   判定と遷移は Rust 側の同じロックの中で 1 回で済み、表示中は完了・期限切れを確定しない（届いた結果は保留）。
//   期限・まとめ方も Rust 側が持つ（`src/contract.rs` の「同時の呼び出しと状態」）。
//
// handler は main 以外のスレッドからも呼ばれる。handler の中では UIKit に触れず、表示は main queue へ積む。
// handler は GameKit が保持し続け、後の状態変化でも古い request_id のまま呼ばれる（Rust 側が捨てる）。
// ログ・NSError の文言は出さない。

#import <GameKit/GameKit.h>
#import <UIKit/UIKit.h>
#import "fandhe_ios_common.h"
#include <stdbool.h>
#include <stdint.h>

// `src/ios.rs` が定義する受け口。どれもロックを短く取るだけで main を待たない。
extern bool fandhe_rust_game_center_try_begin(uint64_t request_id);
extern bool fandhe_rust_game_center_try_present(uint64_t request_id);
extern void fandhe_rust_game_center_end_present(uint64_t request_id, bool presented);
extern void fandhe_rust_game_center_finish(uint64_t request_id, int32_t code);

// GKErrorDomain のコードを戻りコードへ写す。
static int32_t fandhe_game_center_code_from_error(NSError *error) {
    if (![error.domain isEqualToString:GKErrorDomain]) {
        return 5;
    }
    switch (error.code) {
        case GKErrorCancelled:
        case GKErrorUserDenied:
        case GKErrorNotAuthenticated:
            return 2;
        case GKErrorGameUnrecognized:
            return 3;
        case GKErrorParentalControlsBlocked:
        case GKErrorUnderage:
        case GKErrorNotAuthorized:
            return 4;
        case GKErrorNotSupported:
        case GKErrorAPINotAvailable:
            return 1;
        default:
            return 5;
    }
}

void fandhe_ios_game_center_start(uint64_t request_id) {
    @autoreleasepool {
        dispatch_async(dispatch_get_main_queue(), ^{
            // 「待ち → 開始済み」へ移せないとき（期限切れ・差し替え済み）は handler を設定しない（契約表 3）。
            if (!fandhe_rust_game_center_try_begin(request_id)) {
                return;
            }
            GKLocalPlayer *player = GKLocalPlayer.localPlayer;
            if (player.isAuthenticated) {
                fandhe_rust_game_center_finish(request_id, 0);
                return;
            }
            player.authenticateHandler = ^(UIViewController *viewController, NSError *error) {
                if (viewController != nil) {
                    dispatch_async(dispatch_get_main_queue(), ^{
                        // 「開始済み → 表示中」へ移せたときだけ出す（期限切れ・差し替え済みなら出さない）。
                        if (!fandhe_rust_game_center_try_present(request_id)) {
                            return;
                        }
                        UIViewController *top = FandheTopmostViewController();
                        if (top != nil) {
                            [top presentViewController:viewController animated:YES completion:nil];
                        }
                        fandhe_rust_game_center_end_present(request_id, top != nil);
                    });
                    return;
                }
                int32_t code = error != nil
                    ? fandhe_game_center_code_from_error(error)
                    : (GKLocalPlayer.localPlayer.isAuthenticated ? 0 : 2);
                fandhe_rust_game_center_finish(request_id, code);
            };
        });
    }
}
