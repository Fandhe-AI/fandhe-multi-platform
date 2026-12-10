// 「ゲームのサインイン」: iOS 実装（GameKit）。
// `GKLocalPlayer.local.authenticateHandler` を設定し、渡されたサインイン画面を最前面の VC から出す。
// `crates/fandhe-cap-game-center/src/ios.rs` から C ABI で呼ばれ、`build.rs` がコンパイルする。
//
// 契約:
//   fandhe_ios_game_center_sign_in(uint64_t timeout_ms) -> int32_t
//     ワーカースレッドから呼ぶブロッキング関数（main thread では 5 を返す）。handler の設定・画面の表示は main で行い、
//     サインインが確定するか `timeout_ms` が過ぎるまで待つ。
//     0 = サインイン済み / 1 = 非対応 / 2 = 未サインイン（閉じた・期限切れ・拒否） / 3 = アプリが未登録
//     4 = 制限（保護者・年齢） / 5 = その他の失敗（画面を出せない・通信等）
//
// handler は GameKit が保持し続け、後の状態変化でも呼ばれる。結果は最初の確定 1 回だけ採り、
// 後の呼び出しは要求ごとの `__block` 変数に書くだけで呼び出し元には触れない。
// 期限後に出したサインイン画面は残る（閉じる API は無い）。ログ・NSError の文言は出さない。

#import <GameKit/GameKit.h>
#import <UIKit/UIKit.h>
#include <stdint.h>

#import "fandhe_ios_common.h"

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

int32_t fandhe_ios_game_center_sign_in(uint64_t timeout_ms) {
    @autoreleasepool {
        if ([NSThread isMainThread]) {
            return 5;
        }
        __block int32_t code = 5;
        __block BOOL done = NO;
        dispatch_semaphore_t sem = dispatch_semaphore_create(0);

        dispatch_async(dispatch_get_main_queue(), ^{
            GKLocalPlayer *player = GKLocalPlayer.localPlayer;
            if (player.isAuthenticated) {
                code = 0;
                done = YES;
                dispatch_semaphore_signal(sem);
                return;
            }
            // handler は main で呼ばれる。`done` の読み書きも main に限る。
            player.authenticateHandler = ^(UIViewController *viewController, NSError *error) {
                if (done) {
                    return;
                }
                if (viewController != nil) {
                    UIViewController *top = FandheTopmostViewController();
                    if (top != nil) {
                        [top presentViewController:viewController animated:YES completion:nil];
                        return;
                    }
                    code = 5;
                } else if (error != nil) {
                    code = fandhe_game_center_code_from_error(error);
                } else {
                    code = GKLocalPlayer.localPlayer.isAuthenticated ? 0 : 2;
                }
                done = YES;
                dispatch_semaphore_signal(sem);
            };
        });

        dispatch_time_t deadline =
            dispatch_time(DISPATCH_TIME_NOW, (int64_t)(timeout_ms * NSEC_PER_MSEC));
        if (dispatch_semaphore_wait(sem, deadline) != 0) {
            // 期限切れ。後で handler が来ても採らないよう main で閉じる。
            dispatch_async(dispatch_get_main_queue(), ^{
                done = YES;
            });
            return 2;
        }
        return code;
    }
}
