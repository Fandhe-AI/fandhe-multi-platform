// 「音声の再生」: macOS・iOS 共用の実装。
// `AVAudioPlayer` で渡された WAV バイト列 1 本を再生・一時停止・停止し、状態と位置を返す。
// `AVPlayer` は KVO が要るため使わない（pull 型の snapshot で足りる）。
//
// `src/apple.rs` から C ABI 経由で呼ばれる。
// `build.rs` の macOS / iOS 分岐がコンパイルする（AVFoundation は既存のリンクで足りる）。
// iOS は TARGET_OS_IOS の内側で次を足す。
//   - 背景遷移（UIApplicationDidEnterBackgroundNotification）と割り込み開始
//     （AVAudioSessionInterruptionNotification の Began）で再生中なら pause して Interrupted(6) にする。
//     バックグラウンド再生はしない。復帰（割り込み Ended・前面復帰）しても勝手に再開しない。
//     アプリ一時停止由来の遅れた割り込み通知は無視する（復帰後の新しい再生を止めないため）。
//   - 状態を OS コールバックで変えた直後、g_lock を外してから fandhe_rust_media_playback_changed を
//     呼ぶ（Rust 側が crate::ios::request_repaint で次フレームを起こす。ロックの入れ子を作らない）。
//   - AVAudioSession の category は変えない（既定のまま。消音スイッチが入っていると鳴らない）。
//     play の直前に setActive:YES を呼ぶ。AVAudioPlayer の暗黙の有効化に任せると、
//     コントロールセンターが前にある間の再開で時間だけ進み音が出ない。失敗は play の失敗（1）。
//     有効化は同期で遅いことがある（初回・コントロールセンター表示中）ため g_lock の外で呼ぶ
//     （fandhe_op の play を参照）。有効化の間に来た中断も Interrupted にする（play は始めない）。
//
// 契約（戻りコードは固定。NSError の生値・コードは返さない、security.md A09）:
//   int32_t fandhe_apple_media_playback_load(const uint8_t *bytes, size_t len, uint64_t gen)
//     gen は Rust が採番する 0 以外の世代。バイト列は dataWithBytes:length: で同期コピーし、
//     ポインタを保持しない。旧 player は先に解放する（失敗しても解放済みの状態で返す）。
//     0 = 成功、1 = 生成・デコード失敗、2 = 引数不正（NULL・len 0・gen 0）。
//   int32_t fandhe_apple_media_playback_play(uint64_t gen) / _pause / _stop
//     0 = 成功、3 = 世代不一致（player なしを含む）、1 = play が NO
//     （iOS は音声セッションの有効化の失敗を含む）。
//     play は有効化の間 g_lock を外す（trait doc の play の契約）。取り直した後は、世代の変化（3）、
//     有効化の失敗（1、状態は変えない）、取り消し（0、再生を始めない）の順に判定する。
//     取り消しは、有効化の間に同じ世代へ来た pause・stop・中断（g_cut が進む）。状態はそれらの結果
//     （pause → Paused、stop → Ready、中断 → Interrupted）を残す。play どうしは取り消さない。
//     stop は pause して currentTime を 0 に戻す。
//   void fandhe_apple_media_playback_snapshot(uint64_t *gen, int32_t *phase, double *pos, double *dur)
//     phase: 0 = Idle、1 = Ready、2 = Playing、3 = Paused、4 = Ended、5 = Failed(Decode)、
//     6 = Interrupted（iOS のみ）。
//     pos / dur は秒。Rust 側が NaN・負値を未取得へ写す。
//   void fandhe_apple_media_playback_shutdown(void)  冪等。
//   試験専用（本番は呼ばない。macOS の `cargo test` が使う）:
//   void fandhe_apple_media_playback_set_activate_hook(int32_t (*hook)(int32_t held))
//   void fandhe_apple_media_playback_interrupt_for_test(void)  iOS の中断の通知と同じ処理。
//
// 並行性（device-bridge-contracts.md 11）: player・世代・状態は 1 本の g_lock の内側で更新する。
// delegate は自分の世代を持ち、ロックの内側で g_gen と照合して古い世代の通知を捨てる。
// main への dispatch_sync は使わない（呼び出し元が main のためデッドロックする）。
// 再生内容はログへ出力しない。権限・entitlement は不要（再生のみ）。

#import <AVFoundation/AVFoundation.h>
#import <Foundation/Foundation.h>
#include <pthread.h>
#include <stdint.h>
#import <TargetConditionals.h>
#if TARGET_OS_IOS
#import <UIKit/UIKit.h>
// Rust 側（本 crate の `ios.rs`）の受け口。引数なし。g_lock を外した後に呼ぶ。
extern void fandhe_rust_media_playback_changed(void);
#endif

enum {
    PHASE_IDLE = 0,
    PHASE_READY,
    PHASE_PLAYING,
    PHASE_PAUSED,
    PHASE_ENDED,
    PHASE_FAILED_DECODE,
    PHASE_INTERRUPTED
};

// 状態を OS コールバックで変えた後の再描画通知。g_lock を保持して呼ばない。macOS は何もしない。
static void fandhe_notify_changed(void) {
#if TARGET_OS_IOS
    fandhe_rust_media_playback_changed();
#endif
}

@interface FandheAudioDelegate : NSObject <AVAudioPlayerDelegate>
@property(nonatomic) uint64_t gen;
@end

static pthread_mutex_t g_lock = PTHREAD_MUTEX_INITIALIZER;
static AVAudioPlayer *g_player = nil;
static FandheAudioDelegate *g_delegate = nil;
// 現在の世代。0 = player なし。g_lock の内側で更新する。
static uint64_t g_gen = 0;
static int32_t g_phase = PHASE_IDLE;
// 取り消しの数え。同じ世代への pause・stop・中断で進める。play が有効化の前後で照合する。
static uint64_t g_cut = 0;
// 有効化を待っている現在の世代の play の数。世代が変わったら 0 に戻す（古い play は 3 で抜ける）。
static uint32_t g_starting = 0;

// g_lock を保持して呼ぶ。player を止めて解放し、Idle に戻す。
static void fandhe_release_locked(void) {
    if (g_player != nil) {
        g_player.delegate = nil;
        [g_player stop];
    }
    g_player = nil;
    g_delegate = nil;
    g_gen = 0;
    g_phase = PHASE_IDLE;
    g_starting = 0;
}

@implementation FandheAudioDelegate
- (void)audioPlayerDidFinishPlaying:(AVAudioPlayer *)player successfully:(BOOL)flag {
    BOOL changed = NO;
    pthread_mutex_lock(&g_lock);
    if (self.gen == g_gen && g_phase == PHASE_PLAYING) {
        g_phase = flag ? PHASE_ENDED : PHASE_FAILED_DECODE;
        changed = YES;
    }
    pthread_mutex_unlock(&g_lock);
    if (changed) {
        fandhe_notify_changed();
    }
}
- (void)audioPlayerDecodeErrorDidOccur:(AVAudioPlayer *)player error:(NSError *)error {
    BOOL changed = NO;
    pthread_mutex_lock(&g_lock);
    if (self.gen == g_gen) {
        g_phase = PHASE_FAILED_DECODE;
        changed = YES;
    }
    pthread_mutex_unlock(&g_lock);
    if (changed) {
        fandhe_notify_changed();
    }
}
@end

// g_lock を保持して呼ぶ。再生中か play の有効化中のときだけ pause して Interrupted にし、変えたら YES。
// 判定は保持中の参照ではなく g_phase で行う（背景遷移と割り込みの通知が逆順・重複で届いても 2 回目は
// 何もしない。isPlaying は末尾到達直後に Ended と取り違えるため使わない）。有効化中は Interrupted からの
// 再開も止めるため、phase によらず取り消す。
static BOOL fandhe_interrupt_locked(void) {
    if (g_player == nil || (g_phase != PHASE_PLAYING && g_starting == 0)) {
        return NO;
    }
    [g_player pause];
    g_phase = PHASE_INTERRUPTED;
    g_cut++;
    return YES;
}

static void fandhe_interrupt_and_notify(void) {
    pthread_mutex_lock(&g_lock);
    BOOL changed = fandhe_interrupt_locked();
    pthread_mutex_unlock(&g_lock);
    if (changed) {
        fandhe_notify_changed();
    }
}

void fandhe_apple_media_playback_interrupt_for_test(void) { fandhe_interrupt_and_notify(); }

#if TARGET_OS_IOS
// observer のトークンは static で握り続ける（捨てると ARC が解放し購読が消える、契約表 1）。
static id g_background_observer = nil;
static id g_interruption_observer = nil;

// 登録は 1 回だけ。通知は main queue で届く。
static void fandhe_ensure_observers(void) {
    static dispatch_once_t once_token;
    dispatch_once(&once_token, ^{
        NSNotificationCenter *center = [NSNotificationCenter defaultCenter];
        g_background_observer =
            [center addObserverForName:UIApplicationDidEnterBackgroundNotification
                                object:nil
                                 queue:[NSOperationQueue mainQueue]
                            usingBlock:^(NSNotification *_Nonnull __unused note) {
                              fandhe_interrupt_and_notify();
                            }];
        g_interruption_observer =
            [center addObserverForName:AVAudioSessionInterruptionNotification
                                object:nil
                                 queue:[NSOperationQueue mainQueue]
                            usingBlock:^(NSNotification *_Nonnull note) {
                              NSDictionary *info = note.userInfo;
                              NSUInteger type =
                                  [info[AVAudioSessionInterruptionTypeKey] unsignedIntegerValue];
                              // Ended では再開しない（契約）。
                              if (type != AVAudioSessionInterruptionTypeBegan) {
                                  return;
                              }
                              // アプリ一時停止に由来する遅れた通知は無視する。復帰後の新しい再生を
                              // 止めうるため。背景遷移の購読が中断を確定済み。
                              // 最低 deployment target は 17.0 なので Reason キーだけで足りる。
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
                              NSNumber *reason = info[AVAudioSessionInterruptionReasonKey];
                              if (reason != nil &&
                                  reason.unsignedIntegerValue ==
                                      AVAudioSessionInterruptionReasonAppWasSuspended) {
                                  return;
                              }
#pragma clang diagnostic pop
                              fandhe_interrupt_and_notify();
                            }];
    });
}
#endif

int32_t fandhe_apple_media_playback_load(const uint8_t *bytes, size_t len, uint64_t gen) {
    @autoreleasepool {
#if TARGET_OS_IOS
        fandhe_ensure_observers();
#endif
        if (bytes == NULL || len == 0 || gen == 0) {
            return 2;
        }
        NSData *data = [NSData dataWithBytes:bytes length:len];
        pthread_mutex_lock(&g_lock);
        fandhe_release_locked();
        NSError *error = nil;
        AVAudioPlayer *player = [[AVAudioPlayer alloc] initWithData:data error:&error];
        if (player == nil || ![player prepareToPlay]) {
            pthread_mutex_unlock(&g_lock);
            return 1;
        }
        FandheAudioDelegate *delegate = [[FandheAudioDelegate alloc] init];
        delegate.gen = gen;
        player.delegate = delegate;
        g_player = player;
        g_delegate = delegate;
        g_gen = gen;
        g_phase = PHASE_READY;
        pthread_mutex_unlock(&g_lock);
        return 0;
    }
}

// 試験専用の差し込み口（本番は NULL のまま）。有効化の直前に g_lock の外で呼び、
// その時点で g_lock が他に取られていれば held = 1 を渡す。0 以外を返すと有効化の失敗として扱う。
// 読み書きは g_lock の内側で行う（play は外す前に写して渡す。外した後に読むとデータ競合になる）。
static int32_t (*g_activate_hook)(int32_t held) = NULL;

void fandhe_apple_media_playback_set_activate_hook(int32_t (*hook)(int32_t held)) {
    pthread_mutex_lock(&g_lock);
    g_activate_hook = hook;
    pthread_mutex_unlock(&g_lock);
}

// play の直前の音声セッションの有効化。g_lock を保持せずに呼ぶ。iOS は setActive:YES、macOS は何もしない。
// hook は g_lock の内側で写した g_activate_hook。
static BOOL fandhe_activate_session(int32_t (*hook)(int32_t)) {
    if (hook != NULL) {
        BOOL held = pthread_mutex_trylock(&g_lock) != 0;
        if (!held) {
            pthread_mutex_unlock(&g_lock);
        }
        if (hook(held ? 1 : 0) != 0) {
            return NO;
        }
    }
#if TARGET_OS_IOS
    return [[AVAudioSession sharedInstance] setActive:YES error:nil];
#else
    return YES;
#endif
}

// op: 0 = play、1 = pause、2 = stop。
static int32_t fandhe_op(uint64_t gen, int op) {
    @autoreleasepool {
        pthread_mutex_lock(&g_lock);
        if (g_player == nil || gen == 0 || gen != g_gen) {
            pthread_mutex_unlock(&g_lock);
            return 3;
        }
        int32_t rc = 0;
        if (op == 0) {
            // 有効化の間は g_lock を外す（main・snapshot を止めない）。取り直した後は冒頭の契約の順に判定する。
            uint64_t cut = g_cut;
            int32_t (*hook)(int32_t) = g_activate_hook;
            g_starting++;
            pthread_mutex_unlock(&g_lock);
            BOOL activated = fandhe_activate_session(hook);
            pthread_mutex_lock(&g_lock);
            if (g_player == nil || gen != g_gen) {
                pthread_mutex_unlock(&g_lock);
                return 3;
            }
            g_starting--;
            if (!activated) {
                pthread_mutex_unlock(&g_lock);
                return 1;
            }
            if (cut != g_cut) {
                pthread_mutex_unlock(&g_lock);
                return 0;
            }
            if ([g_player play]) {
                g_phase = PHASE_PLAYING;
            } else {
                rc = 1;
            }
        } else if (op == 1) {
            [g_player pause];
            if (g_phase == PHASE_PLAYING || g_starting > 0) {
                g_phase = PHASE_PAUSED;
            }
            g_cut++;
        } else {
            [g_player pause];
            g_player.currentTime = 0;
            g_phase = PHASE_READY;
            g_cut++;
        }
        pthread_mutex_unlock(&g_lock);
        return rc;
    }
}

int32_t fandhe_apple_media_playback_play(uint64_t gen) { return fandhe_op(gen, 0); }
int32_t fandhe_apple_media_playback_pause(uint64_t gen) { return fandhe_op(gen, 1); }
int32_t fandhe_apple_media_playback_stop(uint64_t gen) { return fandhe_op(gen, 2); }

void fandhe_apple_media_playback_snapshot(uint64_t *gen, int32_t *phase, double *pos, double *dur) {
    @autoreleasepool {
        pthread_mutex_lock(&g_lock);
        *gen = g_gen;
        *phase = g_phase;
        *pos = g_player != nil ? g_player.currentTime : -1.0;
        *dur = g_player != nil ? g_player.duration : -1.0;
        pthread_mutex_unlock(&g_lock);
    }
}

void fandhe_apple_media_playback_shutdown(void) {
    @autoreleasepool {
        pthread_mutex_lock(&g_lock);
        fandhe_release_locked();
        pthread_mutex_unlock(&g_lock);
    }
}
