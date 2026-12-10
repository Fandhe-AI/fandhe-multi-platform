// 「指定した Wi-Fi への接続」: iOS 実装（`src/ios.rs` から C ABI で呼ばれる）。
// `NEHotspotConfigurationManager applyConfiguration:` で依頼し、成功なら `NEHotspotNetwork fetchCurrent` で
// 今の SSID を 1 回読んで返す。一致の判定は `src/ios.rs`（順は contract の「OS ごとの写像」の iOS）。
// entitlement は `Cargo.toml` の `[package.metadata.fandhe.ios]`（HotspotConfiguration と wifi-info）。
//
// 契約: fandhe_ios_wifi_connect(ssid, ssid_len, password, password_len, current, current_cap, current_len)
// - 前提: ワーカースレッドから呼ぶブロッキング関数。completion を main queue で待つため、main thread で
//   呼ばれたら OS へ何も渡さず 5。期限は持たない。入力は呼び出しの間だけ読む。`password_len == 0` は暗号なし
// - 戻り値: 0 = apply が成功（`AlreadyAssociated` を含む）/ 6 = 利用者が取り消した（`userDenied`）/
//   5 = それ以外の失敗
// - 0 のとき `current` に今の SSID を書き `*current_len` に長さを入れる。読めない・`current_cap` を超えるなら 0
// - ログ: SSID・パスワード・NSError を出力しない

#import <Foundation/Foundation.h>
#import <NetworkExtension/NetworkExtension.h>
#include <stdint.h>
#include <string.h>

int32_t fandhe_ios_wifi_connect(const uint8_t *ssid, size_t ssid_len, const uint8_t *password,
                                size_t password_len, uint8_t *current_out, size_t current_cap,
                                size_t *current_len) {
    if ([NSThread isMainThread] || ssid == NULL || ssid_len == 0 ||
        (password_len > 0 && password == NULL) || current_out == NULL || current_len == NULL) {
        return 5;
    }
    *current_len = 0;
    @autoreleasepool {
        NSString *ssidString = [[NSString alloc] initWithBytes:ssid
                                                        length:ssid_len
                                                      encoding:NSUTF8StringEncoding];
        if (ssidString == nil) {
            return 5;
        }
        NEHotspotConfiguration *config;
        if (password_len == 0) {
            config = [[NEHotspotConfiguration alloc] initWithSSID:ssidString];
        } else {
            NSString *passphrase = [[NSString alloc] initWithBytes:password
                                                            length:password_len
                                                          encoding:NSUTF8StringEncoding];
            if (passphrase == nil) {
                return 5;
            }
            config = [[NEHotspotConfiguration alloc] initWithSSID:ssidString
                                                       passphrase:passphrase
                                                            isWEP:NO];
        }
        if (config == nil) {
            return 5;
        }

        // apply。completion は 1 回だけ呼ばれる前提で、書くのは block が保持する `__block` 変数だけ。
        __block int32_t applied = 5;
        dispatch_semaphore_t applySem = dispatch_semaphore_create(0);
        dispatch_async(dispatch_get_main_queue(), ^{
            [NEHotspotConfigurationManager.sharedManager
                applyConfiguration:config
                 completionHandler:^(NSError *error) {
                     BOOL ne = [error.domain isEqualToString:NEHotspotConfigurationErrorDomain];
                     if (error == nil ||
                         (ne && error.code == NEHotspotConfigurationErrorAlreadyAssociated)) {
                         applied = 0;
                     } else if (ne && error.code == NEHotspotConfigurationErrorUserDenied) {
                         applied = 6;
                     }
                     dispatch_semaphore_signal(applySem);
                 }];
        });
        dispatch_semaphore_wait(applySem, DISPATCH_TIME_FOREVER);
        if (applied != 0) {
            return applied;
        }

        // 読み直し（completion は main queue で呼ばれる）。
        __block NSData *current = nil;
        dispatch_semaphore_t fetchSem = dispatch_semaphore_create(0);
        dispatch_async(dispatch_get_main_queue(), ^{
            [NEHotspotNetwork fetchCurrentWithCompletionHandler:^(NEHotspotNetwork *network) {
                current = [network.SSID dataUsingEncoding:NSUTF8StringEncoding];
                dispatch_semaphore_signal(fetchSem);
            }];
        });
        dispatch_semaphore_wait(fetchSem, DISPATCH_TIME_FOREVER);
        if (current.length > 0 && current.length <= current_cap) {
            memcpy(current_out, current.bytes, current.length);
            *current_len = current.length;
        }
        return 0;
    }
}
