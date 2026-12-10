// 「Wi-Fi 情報」: iOS 実装。
// NetworkExtension の `NEHotspotNetwork fetchCurrent` で、今つないでいる Wi-Fi の SSID だけを読む。
// iOS は周辺のスキャン結果と dBm を公開しないため、周辺は読まず電波強度は未取得（0）で返す。
// SSID の取得には Access Wi-Fi Information entitlement（宣言から生成側が .app に載せる）と、
// 正確な位置情報の許可が要るため、読む前に CoreLocation で許可を判定する。BSSID・SSID・NSError はログに出さない。
//
// `crates/fandhe-cap-wifi-info/src/ios.rs` から C ABI 経由で呼ばれる。`build.rs` が iOS 分岐でコンパイルする。
//
// 契約:
//   FandheWifiNet は macOS 版（`macos/fandhe_macos_wifi_info.m`）と同じ配置。
//   fandhe_ios_wifi_info_read(current, has_current)
//     ワーカースレッドから呼ぶブロッキング関数（main thread で呼ぶと 5）。許可ダイアログと fetchCurrent の
//     応答を待つ間は戻らない（期限を持たない）。
//     戻り値: 0 = OK（未接続も成功）/ 1 = 非対応（シミュレータ。Wi-Fi が無く fetchCurrent が常に nil）/
//             2 = 許可なし（拒否・制限・「正確な位置情報」がオフ）/ 4 = 位置情報サービスがオフ / 5 = 内部失敗。
//             0 以外のとき out_* は書き換えない。
//     成功時、*has_current は接続中なら 1 で current を書く。nil は未接続として 0。
//   前提: entitlement が無いと fetchCurrent は nil を返し、未接続と区別できない（生成側が必ず載せる）。
//
// メモリ安全: 渡されたポインタは呼び出しの間だけ使い、保持しない。応答は要求ごとの waiter が 1 回だけ signal する。

#import <CoreLocation/CoreLocation.h>
#import <Foundation/Foundation.h>
#import <NetworkExtension/NetworkExtension.h>
#include <stdint.h>
#include <TargetConditionals.h>

#define FANDHE_SSID_MAX 32

typedef struct {
    uint8_t ssid[FANDHE_SSID_MAX];
    int32_t ssid_len;
    int32_t rssi;
} FandheWifiNet;

// 位置情報の許可の応答を 1 回だけ受ける要求ごとの待ち合わせ。manager と delegate の寿命をここに閉じる。
@interface FandheIosWifiAuthWaiter : NSObject <CLLocationManagerDelegate>
@property(nonatomic, strong) CLLocationManager *manager;
@property(nonatomic, strong) dispatch_semaphore_t semaphore;
@property(nonatomic, assign) BOOL requested;
@property(nonatomic, assign) BOOL done;
@property(nonatomic, assign) CLAuthorizationStatus status;
@property(nonatomic, assign) CLAccuracyAuthorization accuracy;
@end

@implementation FandheIosWifiAuthWaiter

// 生成時に 1 回、許可が変わるたびに main thread で呼ばれる。
- (void)locationManagerDidChangeAuthorization:(CLLocationManager *)manager {
    if (self.done) {
        return;
    }
    CLAuthorizationStatus status = manager.authorizationStatus;
    if (status == kCLAuthorizationStatusNotDetermined) {
        if (!self.requested) {
            self.requested = YES;
            [manager requestWhenInUseAuthorization];
        }
        return;
    }
    self.done = YES;
    self.status = status;
    self.accuracy = manager.accuracyAuthorization;
    manager.delegate = nil;
    self.manager = nil;
    dispatch_semaphore_signal(self.semaphore);
}

@end

int32_t fandhe_ios_wifi_info_read(FandheWifiNet *current, int32_t *has_current) {
    if (current == NULL || has_current == NULL) {
        return 5;
    }
    @autoreleasepool {
        // 許可・fetchCurrent の応答待ちで main thread を塞がない。
        if ([NSThread isMainThread]) {
            return 5;
        }
        if (![CLLocationManager locationServicesEnabled]) {
            return 4;
        }

        FandheIosWifiAuthWaiter *waiter = [FandheIosWifiAuthWaiter new];
        waiter.semaphore = dispatch_semaphore_create(0);
        dispatch_async(dispatch_get_main_queue(), ^{
            CLLocationManager *manager = [CLLocationManager new];
            waiter.manager = manager;
            manager.delegate = waiter;
        });
        dispatch_semaphore_wait(waiter.semaphore, DISPATCH_TIME_FOREVER);
        CLAuthorizationStatus status = waiter.status;
        if (status == kCLAuthorizationStatusDenied || status == kCLAuthorizationStatusRestricted) {
            return 2;
        }
        if (status != kCLAuthorizationStatusAuthorizedWhenInUse &&
            status != kCLAuthorizationStatusAuthorizedAlways) {
            return 5;
        }
        // 「おおよそ」の許可では SSID が nil になり未接続と見分けられないため、拒否として扱う。
        if (waiter.accuracy != CLAccuracyAuthorizationFullAccuracy) {
            return 2;
        }

#if TARGET_OS_SIMULATOR
        return 1;
#else
        __block NSData *ssid = nil;
        __block BOOL connected = NO;
        dispatch_semaphore_t fetched = dispatch_semaphore_create(0);
        [NEHotspotNetwork fetchCurrentWithCompletionHandler:^(NEHotspotNetwork *network) {
            if (network != nil) {
                connected = YES;
                ssid = [network.SSID dataUsingEncoding:NSUTF8StringEncoding];
            }
            dispatch_semaphore_signal(fetched);
        }];
        dispatch_semaphore_wait(fetched, DISPATCH_TIME_FOREVER);

        if (!connected) {
            *has_current = 0;
            return 0;
        }
        memset(current, 0, sizeof(*current));
        if (ssid != nil && ssid.length <= FANDHE_SSID_MAX) {
            current->ssid_len = (int32_t)ssid.length;
            memcpy(current->ssid, ssid.bytes, ssid.length);
        } else {
            current->ssid_len = -1;
        }
        *has_current = 1;
        return 0;
#endif
    }
}
