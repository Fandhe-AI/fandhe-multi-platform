// 「指定した Wi-Fi への接続」: iOS 実装（`src/ios.rs` から C ABI で呼ばれる）。
// `NEHotspotConfigurationManager applyConfiguration:` で依頼し、成功なら `NEHotspotNetwork fetchCurrent` で
// 今の SSID を読み直して、依頼した SSID とバイト一致したときだけ成功にする（apply の nil は設定の保存で、
// 接続できたことを意味しない）。entitlement は `Cargo.toml` の `[package.metadata.fandhe.ios]`
// （HotspotConfiguration と、fetchCurrent が要る wifi-info）。
//
// 契約: fandhe_ios_wifi_connect(ssid, ssid_len, password, password_len) -> int32_t
// - 前提: ワーカースレッドから呼ぶブロッキング関数。completion を main queue で待つため、main thread で
//   呼ばれたら OS へ何も渡さず 5。期限は持たない。引数は呼び出しの間だけ読む。`password_len == 0` は暗号なし
// - 戻り値: 0 = 今の SSID が一致 / 5 = それ以外すべて（拒否・見つからない・前景でない・`Pending`・
//   fetchCurrent の nil を含む。contract の三値の節に合わせて畳む）
// - ログ: SSID・パスワード・NSError を出力しない

#import <Foundation/Foundation.h>
#import <NetworkExtension/NetworkExtension.h>
#include <stdint.h>

int32_t fandhe_ios_wifi_connect(const uint8_t *ssid, size_t ssid_len, const uint8_t *password,
                                size_t password_len) {
    if ([NSThread isMainThread] || ssid == NULL || ssid_len == 0 ||
        (password_len > 0 && password == NULL)) {
        return 5;
    }
    @autoreleasepool {
        NSData *wanted = [NSData dataWithBytes:ssid length:ssid_len];
        NSString *ssidString = [[NSString alloc] initWithData:wanted encoding:NSUTF8StringEncoding];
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
        __block BOOL applied = NO;
        dispatch_semaphore_t applySem = dispatch_semaphore_create(0);
        dispatch_async(dispatch_get_main_queue(), ^{
            [NEHotspotConfigurationManager.sharedManager
                applyConfiguration:config
                 completionHandler:^(NSError *error) {
                     applied = error == nil ||
                               ([error.domain isEqualToString:NEHotspotConfigurationErrorDomain] &&
                                error.code == NEHotspotConfigurationErrorAlreadyAssociated);
                     dispatch_semaphore_signal(applySem);
                 }];
        });
        dispatch_semaphore_wait(applySem, DISPATCH_TIME_FOREVER);
        if (!applied) {
            return 5;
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
        return [current isEqualToData:wanted] ? 0 : 5;
    }
}
