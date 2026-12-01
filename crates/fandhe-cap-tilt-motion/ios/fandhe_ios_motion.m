// Phase 10（親 #827）型サンプル「傾きで玉が転がる」: iOS 側の実センサ実装（Issue #832）。
//
// `src/ios.rs`（`IosMotion`）から C ABI 経由で
// 呼ばれる。CoreMotion は Rust バインディングを持たないため、この 1 ファイルの
// ObjC コードに実装を閉じ、`extern "C"` 宣言 1 点のみを Rust 側へ公開する
// （`fandhe_ios_camera.m` と同型、coding-rust.md の FFI 例外規定）。
//
// `build.rs` が iOS ターゲット（`CARGO_CFG_TARGET_OS == "ios"`）かつ feature
// `device` 有効時のみ `cc` でコンパイルし、`fandhe_ios_motion` という静的ライブラリへ
// リンクする（他ターゲットのビルドには一切関与しない）。
//
// 契約（`ios.rs` のコメントと対）:
//   fandhe_ios_motion_read(&out_x, &out_y) -> 0 で成功。*out_x / *out_y に
//   -1.0..=1.0 の傾き（現在の UI 向き基準の座標系、符号変換は ios.rs 側の契約）を
//   書く。1 = 端末が device motion 非対応（シミュレータ等）。2 = 値なし: サンプルが
//   まだ届いていない、または最新のサンプルが背景へ回った・前面へ戻った時刻より前（#1678）。
//   0 以外では out 引数を書き換えない。呼び出しは egui の update ループ（iOS ではメインスレッド）から
//   のみを想定する（`CMMotionManager` の起動・停止は main スレッドから行う
//   CoreMotion の作法に合わせる。`UIApplication.connectedScenes` の読み出しも
//   main スレッド専用のため同じ前提に乗せる）。
//
// `CMDeviceMotion.gravity` は端末そのものの物理座標系（portrait 直立時の x: 画面
// 右方向・y: 画面上方向）を返し、UI が landscape / 回転済みでも回転しない
// （Apple のドキュメント上の既定仕様）。アプリは landscape・iPad 回転を許可して
// いるため、現在の `UIInterfaceOrientation` を都度読み、gravity ベクトルを
// 「現在の UI 向きでの画面右・画面上」基準へ回転してから返す（Bugbot 指摘
// Medium、PR #844: portrait 前提の Y 反転のみだと landscape で玉が誤った軸へ
// 転がる）。
//
// センサ値はプロセス内の `CMMotionManager` の最新スナップショットを読むだけで、
// ファイル保存・ネットワーク送信・ログ出力は一切行わない（security.md A01）。
// バックグラウンド遷移時の明示停止は行わない: iOS はアプリが suspend されると
// センサ更新も止まるため、フォアグラウンド復帰以外の要件が出るまでは
// `stopDeviceMotionUpdates` を呼ばない
// （ponytail: 明示停止なしの単純化。バックグラウンドでの電力最適化が要件化したら
// `UIApplicationDidEnterBackgroundNotification` で止める）。
// 止めない代わりに、背景へ回った・前面へ戻った時刻（`systemUptime`）より前のサンプルを値なし（2）にし、
// suspend 前の古い値を返し続けない（Android の `onPause` 後の `NoReading` と揃える、#1678）。
// サンプルの `timestamp` と比べる形は `fandhe_ios_motion_raw_sensors.m` と同じ。

#import <CoreMotion/CoreMotion.h>
#import <UIKit/UIKit.h>

// 現在フォアグラウンドの `UIWindowScene` の `interfaceOrientation` を返す
// （main スレッド専用 API、`fandhe_ios_motion_read` の呼び出し前提と同じ）。
// 該当シーンが見つからない場合（`Info.plist` に `UIApplicationSceneManifest` が
// 無い旧ライフサイクル構成、または起動直後で `connectedScenes` がまだ空の 1
// フレーム目）は、旧ライフサイクルでも動く `UIApplication.statusBarOrientation`
// （非 Scene 構成の唯一のフォールバック。deprecated だが値の型は同じ
// `UIInterfaceOrientation` で変換不要）へ落ちる（codex-review 指摘 P1、PR #844:
// この経路が無いと常に portrait 扱いになり横向きで傾きが誤った軸に乗る）。
static UIInterfaceOrientation FandheCurrentInterfaceOrientation(void) {
    for (UIScene *scene in UIApplication.sharedApplication.connectedScenes) {
        if (![scene isKindOfClass:[UIWindowScene class]]) {
            continue;
        }
        if (scene.activationState != UISceneActivationStateForegroundActive) {
            continue;
        }
        return ((UIWindowScene *)scene).interfaceOrientation;
    }
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
    return UIApplication.sharedApplication.statusBarOrientation;
#pragma clang diagnostic pop
}

// 端末の物理座標系（portrait 直立基準）の gravity 成分 (gx, gy) を、現在の UI 向き
// での「画面右方向・画面上方向」基準へ回転する。Apple の定義では LandscapeLeft は
// ホームボタン/ノッチが左辺に来る向きのため、画面右・画面上方向は (gy, -gx) へ
// 変換する（LandscapeRight はその逆で (-gy, gx)。codex-review 指摘 P1、PR #844:
// 変換式が左右逆で、水平置き（gravity=(1,0)）が上方向加速と誤変換されていた）。
static void FandheRotateGravityToInterfaceOrientation(float gx, float gy,
                                                        UIInterfaceOrientation orientation,
                                                        float *out_x, float *out_y) {
    switch (orientation) {
        case UIInterfaceOrientationLandscapeLeft:
            *out_x = gy;
            *out_y = -gx;
            break;
        case UIInterfaceOrientationLandscapeRight:
            *out_x = -gy;
            *out_y = gx;
            break;
        case UIInterfaceOrientationPortraitUpsideDown:
            *out_x = -gx;
            *out_y = -gy;
            break;
        case UIInterfaceOrientationPortrait:
        case UIInterfaceOrientationUnknown:
        default:
            *out_x = gx;
            *out_y = gy;
            break;
    }
}

// プロセス内で 1 個だけ生成する `CMMotionManager`（`dispatch_once` で初期化、
// `fandhe_ios_camera.m` の `g_capture_in_flight` と同じくプロセス単位の単純化）。
// Apple の「manager はアプリで 1 つ」に従い、`fandhe_ios_motion_raw_sensors.m`
// （ジャイロ・磁気・線形加速度の生値、Issue #900）とも共有する。常に保持する。
static CMMotionManager *_Nullable g_motion_manager = nil;
// device motion 自体が非対応（シミュレータ等）だった場合に `true` を保持し、
// 以後の呼び出しでは device motion を開始せず毎回 1 を返す。
static BOOL g_motion_unavailable = NO;
// tilt が一度でも device motion を読んだら立てる（tilt は停止しないため戻さない）。
// 立っている間は生値側の線形加速度が止めても device motion を維持する。
static _Atomic BOOL g_tilt_uses_device_motion = NO;

// deviceMotion の handler が受け取った非同期エラー（0 = なし、2 = 権限拒否、3 = 失敗）。
// 次のサンプルが正常に届けば 0 へ戻す。線形加速度の read が失敗として返すために読む（Issue #900）。
// g_device_motion_gen / g_latest_motion と同じ `FandheLatestMotionLock` で保護する。
static int32_t g_device_motion_failure = 0;
// device motion セッションの世代。start / stop ごとに進め、handler は自分が開始した世代が
// 現行のときだけ failure を書く（停止後・再開後に遅れて届いたエラーで古い失敗を残さない）。
static uint64_t g_device_motion_gen = 0;
// handler 方式では pull 用の `manager.deviceMotion` に頼れないため、handler が受け取った最新
// サンプルをここへ保持する（@synchronized で保護）。tilt と線形加速度の read が共通で読む。
static CMDeviceMotion *g_latest_motion = nil;
static NSObject *g_latest_motion_lock = nil;

// tilt が値なしとする境目（`systemUptime`）。`timestamp` がこれより前のサンプルは返さない。
// 書き手は main キューの observer、読み手は main スレッド専用の `fandhe_ios_motion_read` のため排他は要らない。
static NSTimeInterval g_tilt_since = 0;

// 背景へ回った・前面へ戻ったときに境目を進める observer を 1 回だけ登録する（main スレッドから呼ぶ）。
// プロセスの寿命ぶん残す（tilt は device motion を止めないため外す時点が無い）。
static void FandheTiltObserveLifecycleOnce(void) {
    static BOOL observing = NO;
    if (observing) {
        return;
    }
    observing = YES;
    for (NSNotificationName name in @[
             UIApplicationDidEnterBackgroundNotification, UIApplicationWillEnterForegroundNotification
         ]) {
        [NSNotificationCenter.defaultCenter addObserverForName:name
                                                        object:nil
                                                         queue:NSOperationQueue.mainQueue
                                                    usingBlock:^(NSNotification *note) {
                                                      (void)note;
                                                      g_tilt_since = NSProcessInfo.processInfo.systemUptime;
                                                    }];
    }
}

static NSObject *FandheLatestMotionLock(void) {
    static dispatch_once_t once;
    dispatch_once(&once, ^{
      g_latest_motion_lock = [[NSObject alloc] init];
    });
    return g_latest_motion_lock;
}

CMDeviceMotion *_Nullable fandhe_ios_device_motion_latest(void) {
    @synchronized(FandheLatestMotionLock()) {
        return g_latest_motion;
    }
}

// 共有 manager を返す（`fandhe_ios_motion_raw_sensors.m` が extern 宣言して使う）。
CMMotionManager *fandhe_ios_shared_motion_manager(void) {
    static dispatch_once_t onceToken;
    dispatch_once(&onceToken, ^{
      g_motion_manager = [[CMMotionManager alloc] init];
      g_motion_unavailable = !g_motion_manager.isDeviceMotionAvailable;
    });
    return g_motion_manager;
}

// device motion を未起動のときだけ開始する。0 = 起動済み、1 = 非対応。
// tilt は止めない。線形加速度だけの利用は `fandhe_ios_device_motion_release_if_unused` で止める。
int32_t fandhe_ios_device_motion_ensure_started(void) {
    CMMotionManager *manager = fandhe_ios_shared_motion_manager();
    if (g_motion_unavailable) {
        return 1;
    }
    if (!manager.isDeviceMotionActive) {
        manager.deviceMotionUpdateInterval = 1.0 / 60.0;
        // handler が最新サンプルを保持し、`fandhe_ios_motion_read` が毎フレーム
        // それを読む（モジュール冒頭コメント参照）。既定の
        // reference frame で十分なため（gravity 成分のみ使う）、参照系を
        // 明示指定する `startDeviceMotionUpdatesUsingReferenceFrame:` は使わない。
        static NSOperationQueue *queue = nil;
        static dispatch_once_t queueOnce;
        dispatch_once(&queueOnce, ^{
          queue = [[NSOperationQueue alloc] init];
          queue.maxConcurrentOperationCount = 1;
        });
        uint64_t gen;
        @synchronized(FandheLatestMotionLock()) {
            g_device_motion_failure = 0;
            g_latest_motion = nil;
            gen = ++g_device_motion_gen;
        }
        [manager startDeviceMotionUpdatesToQueue:queue
                                     withHandler:^(CMDeviceMotion *motion, NSError *error) {
                                       // 世代照合と結果保存を同じ排他区間で行う（stop / start との間に
                                       // 割り込まれて古い世代が新しい失敗を上書きしない）。
                                       @synchronized(FandheLatestMotionLock()) {
                                           if (gen != g_device_motion_gen) {
                                               return;
                                           }
                                           if (error == nil) {
                                               g_latest_motion = motion;
                                               g_device_motion_failure = 0;
                                           } else if ([error.domain isEqualToString:CMErrorDomain] &&
                                                      (error.code == CMErrorNotAuthorized ||
                                                       error.code == CMErrorMotionActivityNotAuthorized)) {
                                               g_device_motion_failure = 2;
                                           } else {
                                               g_device_motion_failure = 3;
                                           }
                                       }
                                     }];
    }
    return 0;
}

// deviceMotion の直近の非同期エラー（0 = なし、2 = 権限拒否、3 = 失敗）。どのスレッドからでも可。
int32_t fandhe_ios_device_motion_failure(void) {
    @synchronized(FandheLatestMotionLock()) {
        return g_device_motion_failure;
    }
}

// 消費者（線形加速度）の開始時に、それ以前に残った失敗を捨てる。tilt が device motion を
// 維持している間も古い失敗が新しい利用へ持ち越されないようにする。どのスレッドからでも可。
void fandhe_ios_device_motion_clear_failure(void) {
    @synchronized(FandheLatestMotionLock()) {
        g_device_motion_failure = 0;
    }
}

// 線形加速度だけが device motion を使っていた場合に停止する（tilt 利用中は維持）。どのスレッドからでも可。
void fandhe_ios_device_motion_release_if_unused(void) {
    if (!g_tilt_uses_device_motion) {
        @synchronized(FandheLatestMotionLock()) {
            g_device_motion_gen++;
            g_device_motion_failure = 0;
            g_latest_motion = nil;
        }
        [fandhe_ios_shared_motion_manager() stopDeviceMotionUpdates];
    }
}

int32_t fandhe_ios_motion_read(float *out_x, float *out_y) {
    g_tilt_uses_device_motion = YES;
    if (fandhe_ios_device_motion_ensure_started() != 0) {
        return 1;
    }
    FandheTiltObserveLifecycleOnce();

    CMDeviceMotion *motion = fandhe_ios_device_motion_latest();
    if (motion == nil || motion.timestamp < g_tilt_since) {
        // 最初のサンプルの前と、背景へ回った・前面へ戻った後の次のサンプルの前（ファイル冒頭コメント参照）。
        // (0.0, 0.0) や古い値を成功にしない（#1678）。
        return 2;
    }

    // `gravity` は端末の物理座標系（portrait 直立時の x: 画面右方向、y: 画面上方向
    // が正）の単位ベクトルで、UI の回転に追従しない。現在の UI 向きへ回転してから
    // 返す（ファイル冒頭コメント参照、Bugbot 指摘 Medium 是正）。符号変換（y 反転）
    // は呼び出し側（`ios.rs`、`tilt_ball` の画面座標系との対応）の契約のまま。
    UIInterfaceOrientation orientation = FandheCurrentInterfaceOrientation();
    FandheRotateGravityToInterfaceOrientation((float)motion.gravity.x, (float)motion.gravity.y,
                                               orientation, out_x, out_y);
    return 0;
}
