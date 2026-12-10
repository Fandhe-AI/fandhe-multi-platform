// 「iCloud キー値同期」: iOS 実装。`NSUbiquitousKeyValueStore defaultStore` の文字列を読み書きし、
// 他の端末からの変更（didChangeExternallyNotification）を Rust へ渡す。値・キー・NSError はログに出さない。
// `crates/fandhe-cap-cloud-kv-sync/src/ios.rs` から C ABI で呼ばれ、`build.rs` が iOS でコンパイルする。
//
// 契約:
//   fandhe_ios_cloud_kv_sync_start()
//     初回だけ observer を付け、synchronize で初回の同期を促す。observer は外さない。何度呼んでもよい。
//     通知ごとに fandhe_rust_cloud_kv_sync_changed(reason, keys, len) を呼ぶ。reason は ChangeReasonKey
//     の値（無ければ -1）、keys は ChangedKeysKey の各キーを「u64 の長さ + UTF-8」で並べたもの（`src/keys_wire.rs`。呼び出しの間だけ有効）。
//   fandhe_ios_cloud_kv_sync_set(key, key_len, val, val_len) -> 0 = 成功 / 1 = synchronize が false / 3 = UTF-8 でない・OS の例外
//   fandhe_ios_cloud_kv_sync_get(key, key_len, out, out_len) -> 0 = 値あり / 1 = 未保存 / 2 = 文字列でない / 3 = 内部失敗
//     0 のとき *out は malloc した val の UTF-8（NUL 終端なし）で、呼び出し側が fandhe_ios_cloud_kv_sync_free で返す。
//   前提: entitlement（ubiquity-kvstore-identifier）は宣言から生成側が .app に載せる。無いと synchronize が false。

#import <Foundation/Foundation.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

extern void fandhe_rust_cloud_kv_sync_changed(int32_t reason, const uint8_t *keys, size_t len);

static NSString *utf8(const uint8_t *p, size_t len) {
    if (p == NULL && len != 0) {
        return nil;
    }
    return [[NSString alloc] initWithBytes:(p ? (const void *)p : "") length:len encoding:NSUTF8StringEncoding];
}

void fandhe_ios_cloud_kv_sync_start(void) {
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        NSUbiquitousKeyValueStore *store = [NSUbiquitousKeyValueStore defaultStore];
        [[NSNotificationCenter defaultCenter]
            addObserverForName:NSUbiquitousKeyValueStoreDidChangeExternallyNotification
                        object:store
                         queue:nil
                    usingBlock:^(NSNotification *note) {
                        @autoreleasepool {
                            NSNumber *reason = note.userInfo[NSUbiquitousKeyValueStoreChangeReasonKey];
                            NSArray *keys = note.userInfo[NSUbiquitousKeyValueStoreChangedKeysKey];
                            NSMutableData *joined = [NSMutableData data];
                            if ([keys isKindOfClass:[NSArray class]]) {
                                for (id k in keys) {
                                    NSData *d = [k isKindOfClass:[NSString class]]
                                                    ? [(NSString *)k dataUsingEncoding:NSUTF8StringEncoding
                                                                  allowLossyConversion:YES]
                                                    : nil;
                                    if (d == nil) {
                                        continue;
                                    }
                                    uint64_t n = d.length;
                                    [joined appendBytes:&n length:sizeof n];
                                    [joined appendData:d];
                                }
                            }
                            int32_t r = [reason isKindOfClass:[NSNumber class]] ? (int32_t)reason.integerValue : -1;
                            fandhe_rust_cloud_kv_sync_changed(r, joined.bytes, joined.length);
                        }
                    }];
        [store synchronize];
    });
}

int32_t fandhe_ios_cloud_kv_sync_set(const uint8_t *key, size_t key_len, const uint8_t *val, size_t val_len) {
    @autoreleasepool {
        NSString *k = utf8(key, key_len);
        NSString *v = utf8(val, val_len);
        if (k == nil || v == nil) {
            return 3;
        }
        // OS の上限（キー長・値の大きさ）を超えると例外になる。C ABI の外へ出さず 3 にする。
        @try {
            NSUbiquitousKeyValueStore *store = [NSUbiquitousKeyValueStore defaultStore];
            [store setString:v forKey:k];
            return [store synchronize] ? 0 : 1;
        } @catch (NSException *e) {
            return 3;
        }
    }
}

int32_t fandhe_ios_cloud_kv_sync_get(const uint8_t *key, size_t key_len, uint8_t **out, size_t *out_len) {
    if (out == NULL || out_len == NULL) {
        return 3;
    }
    @autoreleasepool {
        NSString *k = utf8(key, key_len);
        if (k == nil) {
            return 3;
        }
        id obj = nil;
        @try {
            obj = [[NSUbiquitousKeyValueStore defaultStore] objectForKey:k];
        } @catch (NSException *e) {
            return 3;
        }
        if (obj == nil) {
            return 1;
        }
        if (![obj isKindOfClass:[NSString class]]) {
            return 2;
        }
        NSData *d = [(NSString *)obj dataUsingEncoding:NSUTF8StringEncoding];
        if (d == nil) {
            return 3;
        }
        uint8_t *buf = malloc(d.length > 0 ? d.length : 1);
        if (buf == NULL) {
            return 3;
        }
        if (d.length > 0) {
            memcpy(buf, d.bytes, d.length);
        }
        *out = buf;
        *out_len = d.length;
        return 0;
    }
}

void fandhe_ios_cloud_kv_sync_free(uint8_t *p) {
    free(p);
}
