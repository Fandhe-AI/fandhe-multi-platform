// 「集中モードの状態」: iOS 実装（`INFocusStatusCenter`）。`src/ios.rs` から C ABI で呼ばれ、`build.rs` がコンパイルする。
// 集中モードの状態は在席状況にあたるため、ログに出さない。
//
// fandhe_ios_focus_mode_status_read()
//   - 前提: main thread（UI スレッド）から同期に呼ぶ。待たずに戻る（許可の要求は非同期で 1 度だけ出す）
//   - 前提: Communication Notifications の entitlement（宣言から生成側が .app に載せる）。無いと許可済みでも nil
//   - 戻り値（`src/contract.rs` の `focus_from_code` が写す）: 0 = オフ / 1 = オン / -3 = 拒否・制限 /
//     -4 = 許可待ち / -1 = 失敗（許可済みで nil・応答後も未決定・未定義の状態）。nil を「オフ」にしない

#import <Foundation/Foundation.h>
#import <Intents/Intents.h>
#include <stdatomic.h>
#include <stdint.h>

// 許可の要求の進み具合（プロセス全体で 1 つ）。0 = 出していない / 1 = 応答待ち / 2 = 応答済み。
static atomic_int g_request_state = 0;

int32_t fandhe_ios_focus_mode_status_read(void) {
    @autoreleasepool {
        INFocusStatusCenter *center = INFocusStatusCenter.defaultCenter;
        switch (center.authorizationStatus) {
            case INFocusStatusAuthorizationStatusNotDetermined: {
                int expected = 0;
                if (atomic_compare_exchange_strong(&g_request_state, &expected, 1)) {
                    [center requestAuthorizationWithCompletionHandler:^(
                                INFocusStatusAuthorizationStatus status) {
                      (void)status;
                      atomic_store(&g_request_state, 2);
                    }];
                    return -4;
                }
                // 応答が付いたのに未決定のまま（entitlement の欠け等）。待ち続けて画面を止めない。
                return expected == 2 ? -1 : -4;
            }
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
