// 「端末・アプリの真正性証明」: iOS 実装（DeviceCheck の `DCAppAttestService`）。
// 要求ごとに App Attest の鍵を作り、challenge の SHA-256 を clientDataHash にした attestation object を 1 回取る。
// `crates/fandhe-cap-app-attest/src/ios.rs` から C ABI で呼ばれ、`build.rs` の iOS 分岐でコンパイルする。
// entitlement `com.apple.developer.devicecheck.appattest-environment` は本 crate の `Cargo.toml` の宣言。
//
// 契約（どちらもワーカースレッドから呼ぶ。main thread では呼ばない）:
//   fandhe_ios_app_attest_random(buf, len) -> 0 = 埋めた / 7 = 失敗（`SecRandomCopyBytes`）
//   fandhe_ios_app_attest_attest(challenge, challenge_len, timeout_ms, out, out_cap, out_len)
//     0 = 取得（`out` に attestation object、`*out_len` に長さ）/ 1 = 非対応（`isSupported` が NO・
//     `featureUnsupported`）/ 2 = `invalidInput` / 3 = `invalidKey` / 4 = `serverUnavailable` / 5 = 期限切れ /
//     6 = `out_cap` 超過 / 7 = それ以外。0 以外のとき `out`・`*out_len` は書かない。
//     期限は鍵生成と attestation で同じ期限（単調時計）を共用する。
//
// メモリ安全: completion は期限切れの後に遅れて呼ばれうる。書くのは block が保持する `__block` 変数だけで、
// 呼び出し元の `out` には semaphore を受けた後に本関数が書く。
// 鍵: App Attest に鍵を消す API は無く、keyId は捨てるだけ（鍵はアプリの削除で消える）。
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

    __block NSString *keyId = nil;
    __block int32_t keyCode = 7;
    dispatch_semaphore_t keySem = dispatch_semaphore_create(0);
    [service generateKeyWithCompletionHandler:^(NSString *k, NSError *error) {
        if (k != nil && error == nil) {
            keyId = k;
            keyCode = 0;
        } else {
            keyCode = FandheAttestCode(error);
        }
        dispatch_semaphore_signal(keySem);
    }];
    if (dispatch_semaphore_wait(keySem, deadline) != 0) {
        return 5;
    }
    if (keyCode != 0) {
        return keyCode;
    }

    uint8_t digest[CC_SHA256_DIGEST_LENGTH];
    CC_SHA256(challenge, (CC_LONG)challenge_len, digest);
    NSData *hash = [NSData dataWithBytes:digest length:sizeof(digest)];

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
    if (code != 0) {
        return code;
    }
    if (object.length > out_cap) {
        return 6;
    }
    memcpy(out, object.bytes, object.length);
    *out_len = object.length;
    return 0;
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
