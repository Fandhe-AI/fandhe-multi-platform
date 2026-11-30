// Phase 11 の拡充ループ（親 #100）: OS 管理のバックグラウンドダウンロードを Apple（macOS / iOS）へ
// 橋渡しする（Issue #390 macOS、#391 iOS）。background `NSURLSession` は iOS と macOS で
// 同一 API のため 1 ファイルを共用する。iOS だけ背景起動の受け口（`TARGET_OS_IOS` の区画）を持つ。
//
// `crates/fandhe-cap-background-download/src/apple.rs` から C ABI 経由で呼ばれ、
// delegate の通知は同ファイルの `fandhe_rust_bgdl_*`（`#[no_mangle]`）へ返す。`build.rs` が `cc` で
// コンパイルする。コード → 契約上の結果の写像は Rust 側が SSOT で、ここでは写さない。
//
// 設計判断:
// - session は identifier 固定で 1 回だけ作る（`dispatch_once`）。再起動後も同じ identifier で
//   OS が転送中の task を返すので、`getAllTasks` で走行中のものを Rust へ再接続させる。
// - delegate queue は直列（`maxConcurrentOperationCount = 1`）。通知は順に Rust へ届く（契約表 11）。
//   Rust 側のロックを持ったままこちらを呼ばない契約なので、delegate から Rust を呼んでも詰まらない。
// - 世代は Rust が採番して `taskDescription` に入れる。各 delegate は task から世代を読み戻して
//   Rust へ渡し、照合は Rust が行う（開始から戻る前の通知も取りこぼさない）。
// - 保存先は NSCachesDirectory/<bundle id>/background-download の固定名 1 ファイル。素の実行体は
//   sandbox が無く ~/Library/Caches を共用するのでサブディレクトリで分ける。サーバー由来の名前は使わない。
//   パスはログにも画面にも出さない。
// - shutdown では session を invalidate しない（転送を OS に続けさせる）。プロセス終了で片付く資源のみ。
// - 各 C 関数は `@autoreleasepool` で囲む（契約表 5）。main queue への `dispatch_sync` はしない。
//
// 契約:
//   int32_t fandhe_apple_bgdl_init(void);            // 0 = 成功 / 1 = session を作れない
//   int32_t fandhe_apple_bgdl_start(const char *url, uint64_t gen, uint64_t deadline_ms);
//     // 0 / 1 = session なし / 2 = URL 不正 / 3 = 保存先を消せない / 4 = deadline_ms 内に前の世代の取り消しを終えられない
//   int32_t fandhe_apple_bgdl_cancel(uint64_t upto_gen, uint64_t deadline_ms);
//     // 0 = 成功（保存先が無いのも成功）/ 3 = 保存先を消せない / 4 = deadline_ms 内に OS task への取り消しを
//     // 終えられなかった。世代 1 以上 upto_gen 以下の task だけ取り消す。task の列挙 completion が
//     // `[task cancel]` を呼び終えるまで待ってから戻る（戻った時点で取り消し依頼が OS に渡っている）
//   void fandhe_apple_bgdl_register_events(void);   // iOS のみ、main thread から `UIApplicationMain` より前に
//     // 共通層（`fandhe-platform-apple` の `fandhe_ios_register_background_session`、Issue #1325）へ、download の
//     // session identifier の完了を受ける登録をする。冪等
//   void fandhe_apple_bgdl_handle_events(NSString *identifier, void (^handler)(void));   // iOS のみ
//     // main thread から呼ぶ（共通層の application delegate が
//     // `application:handleEventsForBackgroundURLSession:completionHandler:` を identifier の一致で転送する）。identifier が
//     // 違えば handler を即呼ぶ。一致すれば session を作り直し（冪等）、OS が保留中のイベントを配り終えた
//     // `URLSessionDidFinishEventsForBackgroundURLSession:` で handler を main thread から 1 回だけ呼ぶ
//     // （前の handler が残っていれば先にそれを呼ぶ）
//   delegate → Rust の終了コード: 0 = 完了 / 1 = 取り消し / 2 = 接続系 / 3 = 保存失敗 / 4 = その他
#import <Foundation/Foundation.h>
#import <stdbool.h>
#import <TargetConditionals.h>
#if TARGET_OS_IOS
#import <UIKit/UIKit.h>
#endif

// 戻り値 false は「この task を止めよ」（大きさの上限超過。Rust が Failed を確定済み）。
extern bool fandhe_rust_bgdl_progress(uint64_t gen, uint64_t received, int64_t total);
extern bool fandhe_rust_bgdl_accept(uint64_t gen, int32_t http_status, uint64_t bytes, const char *final_url);
extern bool fandhe_rust_bgdl_finished(uint64_t gen, int32_t code, uint64_t bytes);
extern void fandhe_rust_bgdl_reconnected(uint64_t gen);
extern void fandhe_rust_bgdl_enumerated(void);

static NSString *const kSessionId = @"com.fandhe.egui-proxy.background-download";
// `fandhe_cap_background_download::FILE_NAME` と一致させる。
static NSString *const kFileName = @"background-download";

static NSURLSession *g_session = nil;

// 保存先ファイルの操作（start の事前削除・完了時の移動・cancel の削除）を直列化するキュー。
// 判定（世代の照合）と削除を同じキューの内側で行い、cancel が並行する start の新しい保存済み
// ファイルを消さないようにする（契約表 2・11）。ここから Rust のロックは取らない向きのみ（逆向きは
// Rust がロックを外してから呼ぶ）。
static dispatch_queue_t g_file_q = nil;
// 最後に start された世代。file queue 上でのみ読み書きする。
static uint64_t g_latest_gen = 0;

static dispatch_queue_t file_queue(void) {
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        g_file_q = dispatch_queue_create("fandhe.bgdl.file", DISPATCH_QUEUE_SERIAL);
    });
    return g_file_q;
}

static uint64_t task_gen(NSURLSessionTask *task) {
    return (uint64_t)[task.taskDescription longLongValue];
}

// 保存先のファイル URL。ディレクトリは作っておく。取得できなければ nil。
static NSURL *dest_url(void) {
    NSURL *caches = [[[NSFileManager defaultManager] URLsForDirectory:NSCachesDirectory
                                                             inDomains:NSUserDomainMask] firstObject];
    if (caches == nil) {
        return nil;
    }
    NSString *sub = [[NSBundle mainBundle] bundleIdentifier] ?: @"fandhe-egui-proxy";
    NSURL *dir = [caches URLByAppendingPathComponent:sub isDirectory:YES];
    [[NSFileManager defaultManager] createDirectoryAtURL:dir
                             withIntermediateDirectories:YES
                                              attributes:nil
                                                   error:nil];
    return [dir URLByAppendingPathComponent:kFileName];
}

// 保存先を消す。存在しないのは冪等な成功（0）、それ以外の削除エラーは 3（保存先が残り得る）。
static int32_t remove_dest(void) {
    NSURL *dest = dest_url();
    if (dest == nil) {
        return 0;
    }
    NSError *err = nil;
    if ([[NSFileManager defaultManager] removeItemAtURL:dest error:&err]) {
        return 0;
    }
    BOOL missing = [err.domain isEqualToString:NSCocoaErrorDomain] &&
                   (err.code == NSFileNoSuchFileError || err.code == NSFileReadNoSuchFileError);
    return missing ? 0 : 3;
}

// 世代 1 以上 upto_gen 以下の task を取り消し、`[task cancel]` を呼び終えるまで待つ。期限切れなら true。
// `getAllTasks` の completion は非同期（delegate queue 上）。呼び出しは Rust のワーカースレッドで、
// main queue への待ち合わせは無い。completion は file queue と Rust の `OP`・`SHARED` ロックを取らない
// ので、待ちは詰まらず期限内に解ける（契約表 3・11）。`DISPATCH_TIME_NOW` 基点は mach の単調時計。
static bool cancel_tasks_upto(uint64_t upto_gen, uint64_t deadline_ms) {
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    [g_session getAllTasksWithCompletionHandler:^(NSArray<__kindof NSURLSessionTask *> *tasks) {
        for (NSURLSessionTask *task in tasks) {
            if (task_gen(task) > 0 && task_gen(task) <= upto_gen) {
                [task cancel];
            }
        }
        dispatch_semaphore_signal(done);
    }];
    dispatch_time_t limit = dispatch_time(DISPATCH_TIME_NOW, (int64_t)(deadline_ms * NSEC_PER_MSEC));
    return dispatch_semaphore_wait(done, limit) != 0;
}

@interface FandheBgdlDelegate : NSObject <NSURLSessionDownloadDelegate>
@end

@implementation FandheBgdlDelegate

- (void)URLSession:(NSURLSession *)session
                 downloadTask:(NSURLSessionDownloadTask *)task
                 didWriteData:(int64_t)bytesWritten
            totalBytesWritten:(int64_t)totalBytesWritten
    totalBytesExpectedToWrite:(int64_t)totalBytesExpectedToWrite {
    @autoreleasepool {
        int64_t total = totalBytesExpectedToWrite > 0 ? totalBytesExpectedToWrite : -1;
        if (!fandhe_rust_bgdl_progress(task_gen(task), (uint64_t)totalBytesWritten, total)) {
            // 後から届く NSURLErrorCancelled は世代の不一致で捨てられ、表示は失敗のまま残る（契約表 10）。
            [task cancel];
        }
    }
}

// 一時ファイルは delegate から戻ると消えるので、受け入れるなら同期で保存先へ移す。
- (void)URLSession:(NSURLSession *)session
                 downloadTask:(NSURLSessionDownloadTask *)task
    didFinishDownloadingToURL:(NSURL *)location {
    @autoreleasepool {
        uint64_t gen = task_gen(task);
        NSHTTPURLResponse *http = [task.response isKindOfClass:[NSHTTPURLResponse class]]
                                      ? (NSHTTPURLResponse *)task.response
                                      : nil;
        int32_t status = http != nil ? (int32_t)http.statusCode : -1;
        NSDictionary *attrs = [[NSFileManager defaultManager] attributesOfItemAtPath:location.path error:nil];
        uint64_t bytes = (uint64_t)[attrs fileSize];
        // background session は OS がリダイレクトを必ず追い、delegate の `willPerformHTTPRedirection` は
        // 呼ばれない（公式）。転送前には止められないので、最終 URL を Rust の `check_url` で確かめて
        // 許可外なら保存しない（#400）。
        NSString *finalUrl = task.currentRequest.URL.absoluteString ?: @"";
        // 受け入れ判定・移動・完了通知を file queue 内で一括で行い、cancel / start と直列化する。
        dispatch_sync(file_queue(), ^{
            if (gen < g_latest_gen ||
                !fandhe_rust_bgdl_accept(gen, status, bytes, finalUrl.UTF8String)) {
                return;  // 拒否（4xx・0 バイト・許可外のリダイレクト先・古い世代）。一時ファイルは OS が捨てる。
            }
            NSURL *dest = dest_url();
            BOOL moved = NO;
            if (dest != nil) {
                [[NSFileManager defaultManager] removeItemAtURL:dest error:nil];
                moved = [[NSFileManager defaultManager] moveItemAtURL:location toURL:dest error:nil];
            }
            bool adopted = fandhe_rust_bgdl_finished(gen, moved ? 0 : 3, moved ? bytes : 0);
            if (moved && !adopted) {
                // 移す間に取り消し・置き換えされた。嘘の成功を残さないよう保存先を消す。
                // 同じキュー内で、より新しい start が無いことは上の照合で確認済み。
                (void)remove_dest();
            }
        });
    }
}

#if TARGET_OS_IOS
// 背景起動の completion handler。main thread だけが触る。
static void (^g_events_handler)(void) = nil;

// OS が保留中のイベントを配り終えた。delegate queue 上で呼ばれるので main へ非同期に移して handler を呼ぶ
// （main への `dispatch_sync` はしない、契約表 11）。UI の更新は Rust 側が `request_repaint` で行う。
- (void)URLSessionDidFinishEventsForBackgroundURLSession:(NSURLSession *)session {
    dispatch_async(dispatch_get_main_queue(), ^{
        @autoreleasepool {
            void (^handler)(void) = g_events_handler;
            g_events_handler = nil;
            if (handler != nil) {
                handler();
            }
        }
    });
}
#endif

// 失敗・取り消しの通知。成功（error == nil）は上の didFinishDownloadingToURL で報告済み。
- (void)URLSession:(NSURLSession *)session task:(NSURLSessionTask *)task didCompleteWithError:(NSError *)error {
    @autoreleasepool {
        if (error == nil) {
            return;
        }
        int32_t code = 4;
        if ([error.domain isEqualToString:NSURLErrorDomain]) {
            code = error.code == NSURLErrorCancelled ? 1 : 2;
        }
        fandhe_rust_bgdl_finished(task_gen(task), code, 0);
    }
}

@end

int32_t fandhe_apple_bgdl_init(void) {
    @autoreleasepool {
        static dispatch_once_t once;
        dispatch_once(&once, ^{
            NSURLSessionConfiguration *config =
                [NSURLSessionConfiguration backgroundSessionConfigurationWithIdentifier:kSessionId];
            if (config == nil) {
                return;
            }
            NSOperationQueue *queue = [[NSOperationQueue alloc] init];
            queue.maxConcurrentOperationCount = 1;
            g_session = [NSURLSession sessionWithConfiguration:config
                                                      delegate:[[FandheBgdlDelegate alloc] init]
                                                 delegateQueue:queue];
            // 再起動前の転送が OS 側で続いていれば Rust へ再接続させる。
            [g_session getAllTasksWithCompletionHandler:^(NSArray<__kindof NSURLSessionTask *> *tasks) {
                for (NSURLSessionTask *task in tasks) {
                    if (task.state == NSURLSessionTaskStateRunning && task_gen(task) > 0) {
                        fandhe_rust_bgdl_reconnected(task_gen(task));
                    }
                }
                fandhe_rust_bgdl_enumerated();
            }];
        });
        return g_session != nil ? 0 : 1;
    }
}

int32_t fandhe_apple_bgdl_start(const char *url, uint64_t gen, uint64_t deadline_ms) {
    @autoreleasepool {
        if (g_session == nil) {
            return 1;
        }
        NSString *str = url != NULL ? [NSString stringWithUTF8String:url] : nil;
        NSURL *nsurl = str != nil ? [NSURL URLWithString:str] : nil;
        if (nsurl == nil) {
            return 2;
        }
        // 置き換え: 前の転送（世代 gen 未満）を、保存先の削除より前に止める（削除に失敗しても前の転送を
        // 残さない、#407）。OS への依頼が終わるまで期限つきで待ち、終わらなければ新しい task は作らない。
        // 世代で絞るので、後から作る新しい task（gen 以上）は巻き込まない。
        if (cancel_tasks_upto(gen - 1, deadline_ms)) {
            return 4;
        }
        // 前回の保存済みファイルを消す。消せなければ転送を始めず 3 を返す（古いファイルを残したまま
        // 後続の失敗で成功に見せないため）。
        __block int32_t removed = 0;
        dispatch_sync(file_queue(), ^{
            g_latest_gen = gen;
            removed = remove_dest();
        });
        if (removed != 0) {
            return 3;
        }
        NSURLSessionDownloadTask *task = [g_session downloadTaskWithURL:nsurl];
        task.taskDescription = [NSString stringWithFormat:@"%llu", (unsigned long long)gen];
        [task resume];
        return 0;
    }
}

int32_t fandhe_apple_bgdl_cancel(uint64_t upto_gen, uint64_t deadline_ms) {
    @autoreleasepool {
        // 待たずに戻ると、列挙の前にプロセスが終わったとき `[task cancel]` が一度も呼ばれず OS 管理の転送が
        // 残る。そのため `[task cancel]` の完了まで期限つきで待つ（契約表 3）。
        bool timed_out = g_session != nil && cancel_tasks_upto(upto_gen, deadline_ms);
        // 取り消し以降に start された新しい世代があれば、その保存済みファイルは消さない。
        // 期限切れでも保存先の削除は行う（嘘の成功を残さない）。結果は失敗として返す。
        __block int32_t code = 0;
        dispatch_sync(file_queue(), ^{
            if (g_latest_gen <= upto_gen) {
                code = remove_dest();
            }
        });
        if (code == 0 && timed_out) {
            code = 4;
        }
        return code;
    }
}

#if TARGET_OS_IOS
#import "fandhe_ios_app_events.h"

void fandhe_apple_bgdl_handle_events(NSString *identifier, void (^handler)(void)) {
    @autoreleasepool {
        if (handler == nil) {
            return;
        }
        if (![identifier isEqualToString:kSessionId]) {
            handler();  // 自分の session ではない。保持せず即返す。
            return;
        }
        // 各 handler を必ず 1 回だけ呼ぶ。前のものが残っていれば先に呼んでから差し替える。
        void (^previous)(void) = g_events_handler;
        g_events_handler = [handler copy];
        if (previous != nil) {
            previous();
        }
        // session を作り直す（`dispatch_once` で冪等）。作れなければ配るイベントは無いので handler を返す。
        if (fandhe_apple_bgdl_init() != 0) {
            void (^h)(void) = g_events_handler;
            g_events_handler = nil;
            if (h != nil) {
                h();
            }
        }
    }
}

void fandhe_apple_bgdl_register_events(void) {
    fandhe_ios_register_background_session(kSessionId, ^(void (^completionHandler)(void)) {
        fandhe_apple_bgdl_handle_events(kSessionId, completionHandler);
    });
}
#endif
