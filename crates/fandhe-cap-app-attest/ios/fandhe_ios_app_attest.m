// 「端末・アプリの真正性証明」: iOS 実装（DeviceCheck の `DCAppAttestService`）。
// 1 インストールで 1 つの鍵を使い回し、challenge の SHA-256 を clientDataHash にした attestation object を取る。
// `crates/fandhe-cap-app-attest/src/ios.rs` から C ABI で呼ばれ、`build.rs` の iOS 分岐でコンパイルする。
//
// 契約（どれもワーカースレッドから呼ぶ。main thread では呼ばない）:
//   fandhe_ios_app_attest_random(buf, len) -> 0 = 埋めた / 7 = 失敗（`SecRandomCopyBytes`）
//   fandhe_ios_app_attest_attest(challenge, challenge_len, timeout_ms, out, out_cap, out_len)
//     0 = 取得（`out` に attestation object、`*out_len` に長さ。0 バイトもありうる）/ 1 = 非対応
//     （`isSupported` が NO・`featureUnsupported`）/ 2 = `invalidInput` / 3 = `invalidKey` /
//     4 = `serverUnavailable` / 5 = 期限切れ / 6 = `out_cap` 超過 / 7 = それ以外。0 以外では `out` を書かない。
//   fandhe_ios_app_attest_copy(src, len, out, out_cap, out_len) -> 0 / 6。`len` が 0 なら `out` に触れない。
//
// 鍵: keyId を NSUserDefaults に残し、`invalidKey`（復元・移行で鍵が無い）のときだけ作り直す（理由は contract.rs）。
// メモリ安全: 期限後に遅れて来る completion は `__block` 変数と NSUserDefaults にしか書かない。
// ログ: challenge・keyId・attestation object・NSError は出力しない。

#import <CommonCrypto/CommonDigest.h>
#import <DeviceCheck/DeviceCheck.h>
#import <Foundation/Foundation.h>
#import <Security/Security.h>
#include <stdint.h>
#include <string.h>

int32_t fandhe_ios_app_attest_random(uint8_t *buf, size_t len) {
    if (buf == NULL || len == 0) {
        return 7;
    }
    return SecRandomCopyBytes(kSecRandomDefault, len, buf) == errSecSuccess ? 0 : 7;
}

// DCError を戻りコードへ写す。ドメインを確かめてからコードを見る。
static int32_t FandheAttestCode(NSError *error) {
    if (error == nil || ![error.domain isEqualToString:DCErrorDomain]) {
        return 7;
    }
    switch (error.code) {
        case DCErrorFeatureUnsupported:
            return 1;
        case DCErrorInvalidInput:
            return 2;
        case DCErrorInvalidKey:
            return 3;
        case DCErrorServerUnavailable:
            return 4;
        default:
            return 7;
    }
}

static NSString *const FandheKeyIdDefaultsKey = @"fandhe.app_attest.key_id";

int32_t fandhe_ios_app_attest_copy(const void *src, size_t len, uint8_t *out, size_t out_cap,
                                   size_t *out_len) {
    if (len > out_cap) {
        return 6;
    }
    // 長さ 0 では src が NULL でありうる。memcpy に NULL を渡すのは長さ 0 でも未定義動作。
    if (len > 0) {
        memcpy(out, src, len);
    }
    *out_len = len;
    return 0;
}

// 鍵を作り、keyId を NSUserDefaults に残す。期限後に届いた keyId も、保存済みの鍵が無ければ残す（捨てると消せない鍵が増える）。
static int32_t FandheGenerateKey(DCAppAttestService *service, dispatch_time_t deadline,
                                 NSString **keyIdOut) {
    __block NSString *keyId = nil;
    __block int32_t code = 7;
    dispatch_semaphore_t sem = dispatch_semaphore_create(0);
    [service generateKeyWithCompletionHandler:^(NSString *k, NSError *error) {
        if (k != nil && error == nil) {
            NSUserDefaults *defaults = [NSUserDefaults standardUserDefaults];
            if ([defaults stringForKey:FandheKeyIdDefaultsKey] == nil) {
                [defaults setObject:k forKey:FandheKeyIdDefaultsKey];
            }
            keyId = k;
            code = 0;
        } else {
            code = FandheAttestCode(error);
        }
        dispatch_semaphore_signal(sem);
    }];
    if (dispatch_semaphore_wait(sem, deadline) != 0) {
        return 5;
    }
    *keyIdOut = keyId;
    return code;
}

static int32_t FandheAttestKey(DCAppAttestService *service, NSString *keyId, NSData *hash,
                               dispatch_time_t deadline, NSData **objectOut) {
    __block NSData *object = nil;
    __block int32_t code = 7;
    dispatch_semaphore_t sem = dispatch_semaphore_create(0);
    [service attestKey:keyId
        clientDataHash:hash
     completionHandler:^(NSData *attestation, NSError *error) {
        if (attestation != nil && error == nil) {
            object = attestation;
            code = 0;
        } else {
            code = FandheAttestCode(error);
        }
        dispatch_semaphore_signal(sem);
    }];
    if (dispatch_semaphore_wait(sem, deadline) != 0) {
        return 5;
    }
    *objectOut = object;
    return code;
}

// 保存済みの鍵で attest する。鍵が無ければ作り、保存済みの鍵が `invalidKey` なら捨てて 1 回だけ作り直す。
static int32_t FandheAttestWithStoredKey(DCAppAttestService *service, NSData *hash,
                                         dispatch_time_t deadline, NSData **objectOut) {
    NSUserDefaults *defaults = [NSUserDefaults standardUserDefaults];
    NSString *keyId = [defaults stringForKey:FandheKeyIdDefaultsKey];
    if (keyId != nil) {
        int32_t code = FandheAttestKey(service, keyId, hash, deadline, objectOut);
        if (code != 3) {
            return code;
        }
        [defaults removeObjectForKey:FandheKeyIdDefaultsKey];
    }
    int32_t code = FandheGenerateKey(service, deadline, &keyId);
    if (code != 0) {
        return code;
    }
    return FandheAttestKey(service, keyId, hash, deadline, objectOut);
}

static int32_t FandheAttest(const uint8_t *challenge, size_t challenge_len, uint64_t timeout_ms,
                            uint8_t *out, size_t out_cap, size_t *out_len) {
    DCAppAttestService *service = [DCAppAttestService sharedService];
    if (!service.isSupported) {
        return 1;
    }
    // 乗算が溢れない上限（約 292 年）に丸める。
    if (timeout_ms > (uint64_t)(INT64_MAX / NSEC_PER_MSEC)) {
        timeout_ms = (uint64_t)(INT64_MAX / NSEC_PER_MSEC);
    }
    dispatch_time_t deadline =
        dispatch_time(DISPATCH_TIME_NOW, (int64_t)(timeout_ms * NSEC_PER_MSEC));

    uint8_t digest[CC_SHA256_DIGEST_LENGTH];
    CC_SHA256(challenge, (CC_LONG)challenge_len, digest);
    NSData *hash = [NSData dataWithBytes:digest length:sizeof(digest)];

    // 鍵の読み出しから保存までを直列にし、同時の要求が鍵を 2 つ作らないようにする。
    static dispatch_semaphore_t keyLock;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        keyLock = dispatch_semaphore_create(1);
    });
    if (dispatch_semaphore_wait(keyLock, deadline) != 0) {
        return 5;
    }
    NSData *object = nil;
    int32_t code = FandheAttestWithStoredKey(service, hash, deadline, &object);
    dispatch_semaphore_signal(keyLock);
    if (code != 0) {
        return code;
    }
    return fandhe_ios_app_attest_copy(object.bytes, object.length, out, out_cap, out_len);
}

int32_t fandhe_ios_app_attest_attest(const uint8_t *challenge, size_t challenge_len,
                                     uint64_t timeout_ms, uint8_t *out, size_t out_cap,
                                     size_t *out_len) {
    @autoreleasepool {
        if (challenge == NULL || challenge_len == 0 || challenge_len > UINT32_MAX ||
            out == NULL || out_len == NULL) {
            return 2;
        }
        return FandheAttest(challenge, challenge_len, timeout_ms, out, out_cap, out_len);
    }
}
