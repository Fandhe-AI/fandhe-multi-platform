// `fandhe_apple_ble_peripheral.m` の専用キューの検査。`apple_queue.rs` がビルドして起動する。
// `CBPeripheralManager` を偽物に差し替え、許可ダイアログも電波も出さない。

#import <CoreBluetooth/CoreBluetooth.h>

// 公開がすぐ成功する `CBPeripheralManager`。
@interface FakeManager : NSObject
@property(nonatomic, weak) id delegate;
@property(nonatomic, readonly) CBManagerState state;
@end

@implementation FakeManager
- (instancetype)initWithDelegate:(id)delegate queue:(dispatch_queue_t)queue options:(NSDictionary *)options {
    self = [super init];
    self.delegate = delegate;
    dispatch_async(queue, ^{
      [self.delegate peripheralManagerDidUpdateState:(id)self];
    });
    return self;
}
- (CBManagerState)state {
    return CBManagerStatePoweredOn;
}
- (void)addService:(CBMutableService *)service {
    [self.delegate peripheralManager:(id)self didAddService:service error:nil];
}
- (void)startAdvertising:(NSDictionary *)data {
    [self.delegate peripheralManagerDidStartAdvertising:(id)self error:nil];
}
- (void)stopAdvertising {
}
- (void)removeAllServices {
}
- (void)respondToRequest:(CBATTRequest *)request withResult:(CBATTError)result {
}
@end

#define CBPeripheralManager FakeManager
#include "../apple/fandhe_apple_ble_peripheral.m"

static dispatch_semaphore_t g_notified;
static int32_t g_stop_in_event = -1;

// 番号 3 は、公開中の通知の中から自分を止める。
void fandhe_rust_ble_peripheral_event(uint64_t session, int32_t code) {
    if (session == 3 && code == kFandheBlePeripheralAdvertising) {
        g_stop_in_event = fandhe_apple_ble_peripheral_stop(session);
        dispatch_semaphore_signal(g_notified);
    }
}

static void start(uint64_t session) {
    const char *uuid = "DB43AF8A-2474-4E87-B6C8-742420170E01";
    fandhe_apple_ble_peripheral_start(session, uuid, uuid, "name", "value");
}

static int g_failed = 0;

static void expect(const char *what, int32_t actual, int32_t expected) {
    if (actual != expected) {
        printf("%s: %d（期待 %d）\n", what, actual, expected);
        g_failed = 1;
    }
}

int main(void) {
    g_notified = dispatch_semaphore_create(0);

    expect("始める前の stop", fandhe_apple_ble_peripheral_stop(0), 1);

    // 開始がキューで待っている間でも、`start` が戻った後の停止は必ず止める。
    dispatch_suspend(FandheBlePeripheralQueue());
    start(1);
    start(2);
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{
      dispatch_resume(FandheBlePeripheralQueue());
    });
    expect("置き換えられた番号", fandhe_apple_ble_peripheral_stop(1), 1);
    expect("今の番号", fandhe_apple_ble_peripheral_stop(2), 0);
    expect("止めた後", fandhe_apple_ble_peripheral_stop(2), 1);

    // 通知の中から止めても固まらず、依頼した停止が実行される。
    start(3);
    if (dispatch_semaphore_wait(g_notified, dispatch_time(DISPATCH_TIME_NOW, 10 * NSEC_PER_SEC)) != 0) {
        puts("公開中の通知が届かない");
        return 1;
    }
    expect("通知の中の stop", g_stop_in_event, 3);
    expect("依頼した停止の後", fandhe_apple_ble_peripheral_stop(3), 1);

    return g_failed;
}
