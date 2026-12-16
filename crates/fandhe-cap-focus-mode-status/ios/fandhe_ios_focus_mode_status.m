// 「集中モードの状態」: iOS 実装（`INFocusStatusCenter`）。`src/ios.rs` から C ABI で呼ばれ、`build.rs` がコンパイルする。
// 許可の要求を一度だけ出す判断と、2 つの許可を合わせる判断は `src/ios.rs` が持つ（約束は `src/contract.rs` の「許可」）。
// 集中モードの状態は在席状況にあたるため、ログに出さない。
//
// - 前提: main thread（UI スレッド）から同期に呼ぶ。どの関数も待たずに戻る
// - 前提: Communication Notifications の entitlement（宣言から生成側が .app に載せる）と、集中モード・通知の両方の許可
//   （Apple のサンプルの注記）。entitlement が無いと許可済みでも nil ではなく false が返る報告があるため、
//   false を信じてよいのは両方の許可がそろったときだけ

#import <Foundation/Foundation.h>
#import <Intents/Intents.h>
#import <UserNotifications/UserNotifications.h>
#include <stdatomic.h>
#include <stdint.h>

// 許可の要求に OS が応答したか（プロセス全体で 1 つ）。
static atomic_bool g_answered = false;

// 通知の許可の最後の観測。0 = 未観測・未決定 / 1 = 許可 / 2 = 拒否。
static atomic_int g_notify = 0;

static void store_notify(UNAuthorizationStatus status) {
    int v = 0;
    switch (status) {
        case UNAuthorizationStatusNotDetermined:
            v = 0;
            break;
        case UNAuthorizationStatusDenied:
            v = 2;
            break;
        default:
            // 許可・仮の許可・一時の許可は通知が届く（集中モードが止める対象になる）。
            v = 1;
            break;
    }
    atomic_store(&g_notify, v);
}

// 通知の許可を非同期に読み直す。結果は次の呼び出しで使う。
static void refresh_notify(void (^done)(void)) {
    [UNUserNotificationCenter.currentNotificationCenter
        getNotificationSettingsWithCompletionHandler:^(UNNotificationSettings *settings) {
          store_notify(settings.authorizationStatus);
          if (done != nil) {
              done();
          }
        }];
}

// 未決定のとき: 応答前なら -5、応答後も未決定なら -1（待ち続けて画面を止めない）。
static int32_t undetermined(void) {
    return atomic_load(&g_answered) ? -1 : -5;
}

// 集中モードの状態。戻り値: 0 = オフ / 1 = オン / -3 = 拒否・制限 / -5 = 未決定で応答前 /
// -1 = 失敗（許可済みで nil・応答後も未決定・未定義の状態）。nil を「オフ」にしない。
int32_t fandhe_ios_focus_mode_status_snapshot(void) {
    @autoreleasepool {
        INFocusStatusCenter *center = INFocusStatusCenter.defaultCenter;
        switch (center.authorizationStatus) {
            case INFocusStatusAuthorizationStatusNotDetermined:
                // 応答が付いたのに未決定のまま（entitlement の欠け等）は -1。
                return undetermined();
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

// 通知の許可。戻り値: 0 = 許可 / -3 = 拒否 / -5 = 未決定で応答前 / -1 = 応答後も未決定。
// 最後の観測を返し、読み直しを非同期に出す（OS の設定アプリでの変更は次の呼び出しに反映される）。
int32_t fandhe_ios_focus_mode_status_notifications(void) {
    @autoreleasepool {
        int v = atomic_load(&g_notify);
        refresh_notify(nil);
        switch (v) {
            case 1:
                return 0;
            case 2:
                return -3;
            default:
                return undetermined();
        }
    }
}

// 通知、集中モードの順に許可の要求を非同期に出す。決定済みの許可は OS が尋ねずに応答する。
// 応答は `g_notify`・`g_answered` に残すだけで、次の呼び出しが OS の状態を読み直す。
void fandhe_ios_focus_mode_status_request(void) {
    @autoreleasepool {
        [UNUserNotificationCenter.currentNotificationCenter
            requestAuthorizationWithOptions:UNAuthorizationOptionAlert
                          completionHandler:^(BOOL granted, NSError *error) {
                            (void)granted;
                            (void)error;
                            [INFocusStatusCenter.defaultCenter
                                requestAuthorizationWithCompletionHandler:^(
                                    INFocusStatusAuthorizationStatus status) {
                                  (void)status;
                                  // 通知の許可を読み終えてから応答済みにする（未観測を「応答後も未決定」と取り違えない）。
                                  refresh_notify(^{
                                    atomic_store(&g_answered, true);
                                  });
                                }];
                          }];
    }
}
