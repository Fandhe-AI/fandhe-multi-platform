// 「ゲームのサインイン」: iOS 実装（GameKit）。
// `GKLocalPlayer.local.authenticateHandler` を設定し、渡されたサインイン画面を最前面の VC から出す。
// `crates/fandhe-cap-game-center/src/ios.rs` から C ABI で呼ばれ、`build.rs` がコンパイルする。
//
// 契約:
//   fandhe_ios_game_center_start(uint64_t request_id) -> int32_t
//     開始を main queue へ積んですぐ戻る。0 = 積んだ / 5 = main thread から呼ばれた（待つ側が main を塞ぐ）。
//   結果は fandhe_rust_game_center_finish(request_id, code) で渡す（何度呼んでも Rust 側が最初の 1 回だけ採る）。
//     0 = サインイン済み / 1 = 非対応 / 2 = 未サインイン（閉じた・拒否） / 3 = アプリが未登録
//     4 = 制限（保護者・年齢） / 5 = その他の失敗（画面を出せない・通信等）
//   handler の設定と画面の表示の直前に fandhe_rust_game_center_wanted(request_id) を見て、
//   待つ側がいない（期限切れ・差し替え済み）要求では何もしない。期限・まとめ方は Rust 側が持つ。
//
// handler は GameKit が保持し続け、後の状態変化でも古い request_id のまま呼ばれる（Rust 側が捨てる）。
// 表示済みのサインイン画面は期限後も残る（閉じる API は無い）。ログ・NSError の文言は出さない。

#import <GameKit/GameKit.h>
#import <UIKit/UIKit.h>
#include <stdbool.h>
#include <stdint.h>

#import "fandhe_ios_common.h"

// `src/ios.rs` が定義する受け口。どちらもロックを短く取るだけで main を待たない。
extern bool fandhe_rust_game_center_wanted(uint64_t request_id);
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

int32_t fandhe_ios_game_center_start(uint64_t request_id) {
    @autoreleasepool {
        if ([NSThread isMainThread]) {
            return 5;
        }
        dispatch_async(dispatch_get_main_queue(), ^{
            // 期限切れを確定した後に積んだ開始が走っても、handler を設定しない（契約表 3）。
            if (!fandhe_rust_game_center_wanted(request_id)) {
                return;
            }
            GKLocalPlayer *player = GKLocalPlayer.localPlayer;
            if (player.isAuthenticated) {
                fandhe_rust_game_center_finish(request_id, 0);
                return;
            }
            player.authenticateHandler = ^(UIViewController *viewController, NSError *error) {
                if (viewController != nil) {
                    if (!fandhe_rust_game_center_wanted(request_id)) {
                        return;
                    }
                    UIViewController *top = FandheTopmostViewController();
                    if (top != nil) {
                        [top presentViewController:viewController animated:YES completion:nil];
                        return;
                    }
                    fandhe_rust_game_center_finish(request_id, 5);
                    return;
                }
                int32_t code = error != nil
                    ? fandhe_game_center_code_from_error(error)
                    : (GKLocalPlayer.localPlayer.isAuthenticated ? 0 : 2);
                fandhe_rust_game_center_finish(request_id, code);
            };
        });
        return 0;
    }
}
