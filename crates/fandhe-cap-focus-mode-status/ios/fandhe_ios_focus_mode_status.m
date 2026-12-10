// 「集中モードの状態」: iOS 実装（`INFocusStatusCenter`）。`src/ios.rs` から C ABI で呼ばれ、`build.rs` がコンパイルする。
// 許可の要求を一度だけ出す判断は `src/ios.rs` が持つ（約束は `src/contract.rs` の「許可」）。
// 集中モードの状態は在席状況にあたるため、ログに出さない。
//
// - 前提: main thread（UI スレッド）から同期に呼ぶ。どちらの関数も待たずに戻る
// - 前提: Communication Notifications の entitlement（宣言から生成側が .app に載せる）。無いと許可済みでも nil

#import <Foundation/Foundation.h>
#import <Intents/Intents.h>
#include <stdatomic.h>
#include <stdint.h>

// 許可の要求に OS が応答したか（プロセス全体で 1 つ）。
static atomic_bool g_answered = false;

// 戻り値: 0 = オフ / 1 = オン / -3 = 拒否・制限 / -5 = 未決定で応答前 /
// -1 = 失敗（許可済みで nil・応答後も未決定・未定義の状態）。nil を「オフ」にしない。
int32_t fandhe_ios_focus_mode_status_snapshot(void) {
    @autoreleasepool {
        INFocusStatusCenter *center = INFocusStatusCenter.defaultCenter;
        switch (center.authorizationStatus) {
            case INFocusStatusAuthorizationStatusNotDetermined:
                // 応答が付いたのに未決定のまま（entitlement の欠け等）。待ち続けて画面を止めない。
                return atomic_load(&g_answered) ? -1 : -5;
            case INFocusStatusAuthorizationStatusDenied:
            case INFocusStatusAuthorizationStatusRestricted:
                return -3;
            case INFocusStatusAuthorizationStatusAuthorized:
                break;
            default:
                return -1;
        }
        NSNumber *focused = center.focusStatus.isFocused;
        if (focused == nil) {
            return -1;
        }
        return focused.boolValue ? 1 : 0;
    }
}

// 許可の要求を非同期に出す。応答は `g_answered` に残すだけで、次の snapshot が OS の状態を読み直す。
void fandhe_ios_focus_mode_status_request(void) {
    @autoreleasepool {
        [INFocusStatusCenter.defaultCenter
            requestAuthorizationWithCompletionHandler:^(INFocusStatusAuthorizationStatus status) {
              (void)status;
              atomic_store(&g_answered, true);
            }];
    }
}
