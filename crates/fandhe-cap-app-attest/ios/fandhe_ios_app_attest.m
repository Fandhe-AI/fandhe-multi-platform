// app-attest の iOS の OS 層（DCAppAttestService と keyId の保存）。Rust 側は src/ios.rs（状態機械は
// src/ios_key.rs）で、build.rs が iOS でだけコンパイルする。鍵の扱いは docs/architecture/app-attest-ios.md。
//
// C ABI の契約（Rust 側の SAFETY コメントの根拠）:
//   ポインタはどれも呼び出しの間だけ使い、保持しない。完了ハンドラは Rust のメモリに触れず、
//   書き込みは呼び出したスレッドが完了を待った後に行う。
//   出力 (out, cap, out_len): *out_len に結果の全長を書き、全長が cap 以下のときだけ out へ写す。
//   戻りコード: 0=成功 / 1=featureUnsupported / 2=invalidInput / 3=invalidKey / 4=serverUnavailable /
//     5=その他（main thread からの呼び出し・結果が無いを含む） /
//     6=鍵は作ったが keyId を渡せない（generate_key のみ。Rust 側は鍵を作った回数に数える）
//   bool fandhe_ios_app_attest_supported(void)
//   int32_t fandhe_ios_app_attest_generate_key(uint8_t *out, size_t cap, size_t *out_len)
//     OS の完了まで返らない。main thread 以外から呼ぶ（完了が main に来ると待ちが解けない）。
//   int32_t fandhe_ios_app_attest_prove(bool assertion, const uint8_t *key, size_t key_len,
//       const uint8_t *challenge, size_t challenge_len, uint8_t *out, size_t cap, size_t *out_len)
//     key（UTF-8 の keyId）の attestation か assertion。clientDataHash は challenge の SHA-256。
//     generate_key と同じく完了まで返らず、main thread 以外から呼ぶ。
//   int32_t fandhe_ios_app_attest_load(uint8_t *out, size_t cap, size_t *out_len)
//     保存を読む。0=読めた / 1=無い / 2=読めない（I/O・保護で開けない）。
//   int32_t fandhe_ios_app_attest_store(const uint8_t *data, size_t len)
//     len が 0 なら保存を消す（data は読まない）。それ以外は原子的に書く。0=成功 / 1=失敗。
//   void fandhe_ios_app_attest_random(uint8_t *buf, size_t len)   arc4random_buf
// keyId・challenge・証明データ・NSError の文言はログに出さない。

#import <CommonCrypto/CommonDigest.h>
#import <DeviceCheck/DeviceCheck.h>
#import <Foundation/Foundation.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

static int32_t FandheAttestCode(NSError *error) {
  if (error == nil || ![error.domain isEqualToString:DCErrorDomain]) {
    return 5;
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
      return 5;
  }
}

// data の全長を *out_len に書き、cap に収まるときだけ写す（0 バイトでは memcpy を呼ばない）。
static void FandheAttestCopyOut(NSData *data, uint8_t *out, size_t cap, size_t *out_len) {
  *out_len = data.length;
  if (data.length > 0 && data.length <= cap) {
    memcpy(out, data.bytes, data.length);
  }
}

bool fandhe_ios_app_attest_supported(void) {
  return DCAppAttestService.sharedService.isSupported;
}

int32_t fandhe_ios_app_attest_generate_key(uint8_t *out, size_t cap, size_t *out_len) {
  @autoreleasepool {
    *out_len = 0;
    if ([NSThread isMainThread]) {
      return 5;
    }
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    __block NSString *keyId = nil;
    __block NSError *failure = nil;
    [DCAppAttestService.sharedService
        generateKeyWithCompletionHandler:^(NSString *k, NSError *e) {
          keyId = k;
          failure = e;
          dispatch_semaphore_signal(done);
        }];
    dispatch_semaphore_wait(done, DISPATCH_TIME_FOREVER);
    if (keyId == nil) {
      return FandheAttestCode(failure);
    }
    NSData *bytes = [keyId dataUsingEncoding:NSUTF8StringEncoding];
    if (bytes == nil) {
      return 6;
    }
    FandheAttestCopyOut(bytes, out, cap, out_len);
    return 0;
  }
}

int32_t fandhe_ios_app_attest_prove(bool assertion, const uint8_t *key, size_t key_len,
                                    const uint8_t *challenge, size_t challenge_len, uint8_t *out,
                                    size_t cap, size_t *out_len) {
  @autoreleasepool {
    *out_len = 0;
    if ([NSThread isMainThread]) {
      return 5;
    }
    NSString *keyId = [[NSString alloc] initWithBytes:key
                                               length:key_len
                                             encoding:NSUTF8StringEncoding];
    if (keyId == nil) {
      return 5;
    }
    uint8_t digest[CC_SHA256_DIGEST_LENGTH];
    CC_SHA256(challenge, (CC_LONG)challenge_len, digest);
    NSData *hash = [NSData dataWithBytes:digest length:sizeof digest];
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    __block NSData *result = nil;
    __block NSError *failure = nil;
    void (^handler)(NSData *, NSError *) = ^(NSData *r, NSError *e) {
      result = r;
      failure = e;
      dispatch_semaphore_signal(done);
    };
    DCAppAttestService *service = DCAppAttestService.sharedService;
    if (assertion) {
      [service generateAssertion:keyId clientDataHash:hash completionHandler:handler];
    } else {
      [service attestKey:keyId clientDataHash:hash completionHandler:handler];
    }
    dispatch_semaphore_wait(done, DISPATCH_TIME_FOREVER);
    if (result == nil) {
      return FandheAttestCode(failure);
    }
    FandheAttestCopyOut(result, out, cap, out_len);
    return 0;
  }
}

// Application Support の下の決まった名前のディレクトリ（作らない）。
static NSURL *FandheAttestDir(void) {
  NSURL *base = [NSFileManager.defaultManager URLsForDirectory:NSApplicationSupportDirectory
                                                     inDomains:NSUserDomainMask]
                    .firstObject;
  return [base URLByAppendingPathComponent:@"fandhe-app-attest" isDirectory:YES];
}

static NSURL *FandheAttestFile(NSURL *dir) {
  return [dir URLByAppendingPathComponent:@"key" isDirectory:NO];
}

int32_t fandhe_ios_app_attest_load(uint8_t *out, size_t cap, size_t *out_len) {
  @autoreleasepool {
    *out_len = 0;
    NSURL *dir = FandheAttestDir();
    if (dir == nil) {
      return 2;
    }
    NSError *error = nil;
    NSData *data = [NSData dataWithContentsOfURL:FandheAttestFile(dir) options:0 error:&error];
    if (data == nil) {
      BOOL missing = [error.domain isEqualToString:NSCocoaErrorDomain] &&
                     error.code == NSFileReadNoSuchFileError;
      return missing ? 1 : 2;
    }
    FandheAttestCopyOut(data, out, cap, out_len);
    return 0;
  }
}

int32_t fandhe_ios_app_attest_store(const uint8_t *data, size_t len) {
  @autoreleasepool {
    NSURL *dir = FandheAttestDir();
    if (dir == nil) {
      return 1;
    }
    NSFileManager *fm = NSFileManager.defaultManager;
    if (len == 0) {
      NSError *error = nil;
      BOOL removed = [fm removeItemAtURL:FandheAttestFile(dir) error:&error];
      BOOL missing = [error.domain isEqualToString:NSCocoaErrorDomain] &&
                     error.code == NSFileNoSuchFileError;
      return removed || missing ? 0 : 1;
    }
    // 鍵はバックアップからの復元・端末の移行で残らないため、keyId もバックアップに入れない。
    // 除外を付けられないときは書かない（メモリの状態を正として続ける）。
    if (![fm createDirectoryAtURL:dir withIntermediateDirectories:YES attributes:nil error:nil] ||
        ![dir setResourceValue:@YES forKey:NSURLIsExcludedFromBackupKey error:nil]) {
      return 1;
    }
    NSData *bytes = [NSData dataWithBytes:data length:len];
    NSDataWritingOptions options =
        NSDataWritingAtomic | NSDataWritingFileProtectionCompleteUntilFirstUserAuthentication;
    return [bytes writeToURL:FandheAttestFile(dir) options:options error:nil] ? 0 : 1;
  }
}

void fandhe_ios_app_attest_random(uint8_t *buf, size_t len) { arc4random_buf(buf, len); }
