// 「iCloud データベース同期」: iOS 実装（CloudKit のプライベートデータベースの 1 レコード）。
//
// `crates/fandhe-cap-cloud-db-sync/src/ios.rs` から C ABI 経由で呼ばれる。`build.rs` の iOS 分岐でコンパイルし、
// CloudKit をリンクする。コンテナは Info.plist の `FandheICloudContainers` の `cloud-db` から引く
// （gen が宣言の `icloud-containers` とアプリの `icloud-container-prefix` から entitlements と同じ値で出す）。
//
// 契約:
//   fandhe_ios_cloud_db_save(uint64_t timeout_ms, const uint8_t *text, size_t len) -> int32_t
//   fandhe_ios_cloud_db_fetch(uint64_t timeout_ms, uint8_t *buf, size_t cap, size_t *out_len) -> int32_t
//     ワーカースレッドから呼ぶブロッキング関数。期限はアカウントの問い合わせ・読み・保存で共有する。
//   戻り値: 0 成功（fetch は `buf` に UTF-8、`*out_len` に長さ）/ 1 レコードが無い（fetch だけ）/
//           2 サインインしていない / 3 制限 / 4 状態を確かめられない / 5 一時的に使えない /
//           6 競合（保存の間にサーバーの版が変わった）/ 7 期限切れ / 8 その他の失敗
//           （コンテナが引けない・entitlement 不足・ネットワーク・スキーマ未用意・多重起動・`cap` 超えを含む）。
//           0 以外のとき `buf`・`*out_len` は書き換えない。写像は Rust 側 `decode`。
//
// 保存は読んだ版を `saveRecord:` に渡す。このメソッドはサーバーの版が読んだ版と同じときだけ上書きし、
// 変わっていれば `CKErrorServerRecordChanged` を返す（6 に写し、サーバーの値を残す）。
// 期限切れ: 便宜 API は取り消せないため、期限後に保存が届くことがある（7 は「保存されていない」を意味しない）。
// メモリ安全: completion は期限切れの後に遅れて呼ばれうる。書くのは block が保持する `__block` 変数だけで、
// 呼び出し元の `buf`・`out_len` には semaphore を受けた後に本関数が書く。
// ログ: 文字列・NSError は出力しない。

#import <CloudKit/CloudKit.h>
#import <Foundation/Foundation.h>
#include <stdatomic.h>
#include <stdint.h>

static NSString *const kRecordType = @"FandheNote";
static NSString *const kRecordName = @"fandhe-cloud-db-sync-note";
static NSString *const kTextKey = @"text";

static atomic_bool g_in_flight = false;

// 期限まで待つ。届けば true。
static BOOL FandheWait(dispatch_semaphore_t sem, dispatch_time_t deadline) {
    return dispatch_semaphore_wait(sem, deadline) == 0;
}

// CloudKit の操作のエラーを戻り値へ写す。`CKErrorDomain` を確かめてからコードを見る。
static int32_t FandheCodeForError(NSError *error) {
    if (![error.domain isEqualToString:CKErrorDomain]) {
        return 8;
    }
    switch (error.code) {
        case CKErrorNotAuthenticated:
            return 2;
        case CKErrorAccountTemporarilyUnavailable:
            return 5;
        case CKErrorServerRecordChanged:
            return 6;
        default:
            return 8;
    }
}

// Info.plist の表からコンテナを作る。引けない・CloudKit がこの関数へ例外を投げたときは nil。
// entitlements の不整合（例: CloudKit の環境が文字列でない）の例外は CloudKit 内の dispatch_once の
// ブロックから出るため、libdispatch がその場で abort し、ここでは受けられない（署名側で防ぐ。cargo-fandhe の ios_device.rs）。
static CKContainer *FandheContainer(void) {
    id table = [NSBundle.mainBundle objectForInfoDictionaryKey:@"FandheICloudContainers"];
    id ident = [table isKindOfClass:[NSDictionary class]] ? table[@"cloud-db"] : nil;
    if (![ident isKindOfClass:[NSString class]]) {
        return nil;
    }
    @try {
        return [CKContainer containerWithIdentifier:ident];
    } @catch (NSException *__unused e) {
        return nil;
    }
}

// アカウントの状態を毎回 OS に問い合わせる。使えるなら 0、使えなければ 2〜5、期限切れは 7。
static int32_t FandheAccount(CKContainer *container, dispatch_time_t deadline) {
    __block int32_t code = 4;
    dispatch_semaphore_t sem = dispatch_semaphore_create(0);
    [container accountStatusWithCompletionHandler:^(CKAccountStatus status, NSError *error) {
        if (error == nil) {
            switch (status) {
                case CKAccountStatusAvailable:
                    code = 0;
                    break;
                case CKAccountStatusNoAccount:
                    code = 2;
                    break;
                case CKAccountStatusRestricted:
                    code = 3;
                    break;
                case CKAccountStatusTemporarilyUnavailable:
                    code = 5;
                    break;
                default:
                    code = 4;
                    break;
            }
        }
        dispatch_semaphore_signal(sem);
    }];
    return FandheWait(sem, deadline) ? code : 7;
}

// レコードを読む。0 で `*out` に入れる。無ければ 1。
static int32_t FandheFetchRecord(CKDatabase *db, dispatch_time_t deadline, CKRecord **out) {
    __block int32_t code = 8;
    __block CKRecord *found = nil;
    dispatch_semaphore_t sem = dispatch_semaphore_create(0);
    CKRecordID *rid = [[CKRecordID alloc] initWithRecordName:kRecordName];
    [db fetchRecordWithID:rid
        completionHandler:^(CKRecord *record, NSError *error) {
        if (error == nil && record != nil) {
            found = record;
            code = 0;
        } else if ([error.domain isEqualToString:CKErrorDomain] && error.code == CKErrorUnknownItem) {
            code = 1;
        } else if (error != nil) {
            code = FandheCodeForError(error);
        }
        dispatch_semaphore_signal(sem);
    }];
    if (!FandheWait(sem, deadline)) {
        return 7;
    }
    if (code == 0) {
        *out = found;
    }
    return code;
}

static dispatch_time_t FandheDeadline(uint64_t timeout_ms) {
    // 乗算が溢れない上限に丸める。
    if (timeout_ms > (uint64_t)(INT64_MAX / NSEC_PER_MSEC)) {
        timeout_ms = (uint64_t)(INT64_MAX / NSEC_PER_MSEC);
    }
    return dispatch_time(DISPATCH_TIME_NOW, (int64_t)(timeout_ms * NSEC_PER_MSEC));
}

// 使えるデータベースを返す。使えなければ `*code` に戻り値を入れて nil。
static CKDatabase *FandheOpen(dispatch_time_t deadline, int32_t *code) {
    CKContainer *container = FandheContainer();
    if (container == nil) {
        *code = 8;
        return nil;
    }
    *code = FandheAccount(container, deadline);
    return *code == 0 ? container.privateCloudDatabase : nil;
}

static int32_t FandheSave(uint64_t timeout_ms, NSString *text) {
    dispatch_time_t deadline = FandheDeadline(timeout_ms);
    int32_t code = 8;
    CKDatabase *db = FandheOpen(deadline, &code);
    if (db == nil) {
        return code;
    }
    CKRecord *record = nil;
    code = FandheFetchRecord(db, deadline, &record);
    if (code == 1) {
        CKRecordID *rid = [[CKRecordID alloc] initWithRecordName:kRecordName];
        record = [[CKRecord alloc] initWithRecordType:kRecordType recordID:rid];
    } else if (code != 0) {
        return code;
    }
    record[kTextKey] = text;
    __block int32_t saved = 8;
    dispatch_semaphore_t sem = dispatch_semaphore_create(0);
    [db saveRecord:record
        completionHandler:^(CKRecord *__unused r, NSError *error) {
        saved = error == nil ? 0 : FandheCodeForError(error);
        dispatch_semaphore_signal(sem);
    }];
    return FandheWait(sem, deadline) ? saved : 7;
}

static int32_t FandheFetch(uint64_t timeout_ms, uint8_t *buf, size_t cap, size_t *out_len) {
    dispatch_time_t deadline = FandheDeadline(timeout_ms);
    int32_t code = 8;
    CKDatabase *db = FandheOpen(deadline, &code);
    if (db == nil) {
        return code;
    }
    CKRecord *record = nil;
    code = FandheFetchRecord(db, deadline, &record);
    if (code != 0) {
        return code;
    }
    id text = record[kTextKey];
    if (text == nil) {
        return 1;
    }
    if (![text isKindOfClass:[NSString class]]) {
        return 8;
    }
    NSData *bytes = [(NSString *)text dataUsingEncoding:NSUTF8StringEncoding];
    if (bytes == nil || bytes.length > cap) {
        return 8;
    }
    // 長さ 0 の NSData は bytes が NULL になりうる。NULL を memcpy に渡さない。
    if (bytes.length > 0) {
        memcpy(buf, bytes.bytes, bytes.length);
    }
    *out_len = bytes.length;
    return 0;
}

// 多重起動を 1 件に絞る（2 件目は 8）。
static BOOL FandheEnter(void) {
    bool expected = false;
    return atomic_compare_exchange_strong(&g_in_flight, &expected, true);
}

int32_t fandhe_ios_cloud_db_save(uint64_t timeout_ms, const uint8_t *text, size_t len) {
    @autoreleasepool {
        if (text == NULL || !FandheEnter()) {
            return 8;
        }
        NSString *s = [[NSString alloc] initWithBytes:text length:len encoding:NSUTF8StringEncoding];
        int32_t code = s == nil ? 8 : FandheSave(timeout_ms, s);
        atomic_store(&g_in_flight, false);
        return code;
    }
}

int32_t fandhe_ios_cloud_db_fetch(uint64_t timeout_ms, uint8_t *buf, size_t cap, size_t *out_len) {
    @autoreleasepool {
        if (buf == NULL || out_len == NULL || !FandheEnter()) {
            return 8;
        }
        int32_t code = FandheFetch(timeout_ms, buf, cap, out_len);
        atomic_store(&g_in_flight, false);
        return code;
    }
}
