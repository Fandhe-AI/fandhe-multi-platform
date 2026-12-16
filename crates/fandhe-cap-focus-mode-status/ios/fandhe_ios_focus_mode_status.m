// 「集中モードの状態」: iOS 実装（`INFocusStatusCenter`）。`src/ios.rs` から C ABI で呼ばれ、`build.rs` がコンパイルする。
// 許可の要求を一度だけ出す判断と、2 つの許可を合わせる判断は `src/ios.rs` が持つ（約束は `src/contract.rs` の「許可」）。
// 集中モードの状態は在席状況にあたるため、ログに出さない。
//
// - 前提: main thread（UI スレッド）から同期に呼ぶ。通知の許可の読み取りだけ OS の応答を上限つきで待ち、ほかは待たない
// - 前提: Communication Notifications の entitlement（宣言から生成側が .app に載せる）と、集中モード・通知の両方の許可
//   （Apple のサンプルの注記）。entitlement が無いと許可済みでも nil ではなく false が返る報告があるため、
//   false を信じてよいのは両方の許可がそろったときだけ

#import <Foundation/Foundation.h>
#import <Intents/Intents.h>
#import <UserNotifications/UserNotifications.h>
#include <stdatomic.h>
#include <stdint.h>

// 許可の要求に OS が応答したか（プロセス全体で 1 つ）。両方の要求の応答の後に立つ。
static atomic_bool g_answered = false;

// 通知の許可の読み取りを待つ上限。超えたら失敗にする（古い値・推測で成功にしない）。
// ponytail: 固定の上限。OS の応答が遅い端末で失敗が続くなら、上限を見直す。
static const int64_t kNotifyWaitNanos = 200 * NSEC_PER_MSEC;

// 未決定のとき: 応答前なら -5、応答後も未決定なら -1（待ち続けて画面を止めない）。
// `answered` は OS の状態より先に読んだ値を渡す（状態を読んだ後に応答が付くと、未決定と応答済みの組を取り違える）。
static int32_t undetermined(bool answered) {
    return answered ? -1 : -5;
}

// 集中モードの状態。戻り値: 0 = オフ / 1 = オン / -3 = 拒否・制限 / -5 = 未決定で応答前 /
// -1 = 失敗（許可済みで nil・応答後も未決定・未定義の状態）。nil を「オフ」にしない。
int32_t fandhe_ios_focus_mode_status_snapshot(void) {
    @autoreleasepool {
        bool answered = atomic_load(&g_answered);
        INFocusStatusCenter *center = INFocusStatusCenter.defaultCenter;
        switch (center.authorizationStatus) {
            case INFocusStatusAuthorizationStatusNotDetermined:
                // 応答が付いたのに未決定のまま（entitlement の欠け等）は -1。
                return undetermined(answered);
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

// 通知の許可を、呼ぶたびに OS から読む（写しを持たない）。
// 戻り値: 0 = 許可 / -3 = 拒否 / -5 = 未決定で応答前 / -1 = 応答後も未決定・上限までに応答が無い。
// Apple の文書は completion を background thread で呼びうるとする。main で呼ばれても上限で失敗に倒れ、詰まらない。
int32_t fandhe_ios_focus_mode_status_notifications(void) {
    @autoreleasepool {
        bool answered = atomic_load(&g_answered);
        dispatch_semaphore_t done = dispatch_semaphore_create(0);
        __block UNAuthorizationStatus status = UNAuthorizationStatusNotDetermined;
        [UNUserNotificationCenter.currentNotificationCenter
            getNotificationSettingsWithCompletionHandler:^(UNNotificationSettings *settings) {
              status = settings.authorizationStatus;
              dispatch_semaphore_signal(done);
            }];
        if (dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, kNotifyWaitNanos)) != 0) {
            return -1;
        }
        switch (status) {
            case UNAuthorizationStatusNotDetermined:
                return undetermined(answered);
            case UNAuthorizationStatusDenied:
                return -3;
            default:
                // 許可・仮の許可・一時の許可は通知が届く（集中モードが止める対象になる）。
                return 0;
        }
    }
}

// 通知、集中モードの順に許可の要求を非同期に出す。決定済みの許可は OS が尋ねずに応答する。
// 集中モードの要求は main queue へ戻して出す（UI を出す呼び出し）。応答は `g_answered` に残すだけで、
// 次の呼び出しが OS の状態を読み直す。
void fandhe_ios_focus_mode_status_request(void) {
    @autoreleasepool {
        [UNUserNotificationCenter.currentNotificationCenter
            requestAuthorizationWithOptions:UNAuthorizationOptionAlert
                          completionHandler:^(BOOL granted, NSError *error) {
                            (void)granted;
                            (void)error;
                            dispatch_async(dispatch_get_main_queue(), ^{
                              [INFocusStatusCenter.defaultCenter
                                  requestAuthorizationWithCompletionHandler:^(
                                      INFocusStatusAuthorizationStatus status) {
                                    (void)status;
                                    atomic_store(&g_answered, true);
                                  }];
                            });
                          }];
    }
}
