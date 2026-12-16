// macOS のカメラ撮影（AVCaptureSession + AVCapturePhotoOutput）。プレビューは出さない。
// `src/macos.rs` から呼ばれ、`build.rs` がコンパイルする。契約は `docs/architecture/desktop-camera-capture.md`。
//
// C ABI（Rust 側の `// SAFETY:` の根拠）:
// - 下の 4 関数は値だけを受け取り、どのスレッドから呼んでもよい。ただし同時には呼ばない
//   （`desktop.rs` が撮影を 1 件に絞る）。
// - `fandhe_rust_camera_capture_event(id, kind, jpeg, len)` は任意のスレッドから呼ぶ。`jpeg` は呼び出しの間だけ有効な
//   `len` バイト（`len` が 0 なら読まない）。
// - kind: 0 = 操作が終わった / 1 = カメラの許可が無い / 2 = 操作が失敗した / 3 = 撮影を続けられない（操作の完了ではない）
//   / 4 = 映像 1 枚の明るさ（`jpeg` は 0〜255 の 1 バイト。露出が落ち着いたかは Rust が決める）
//
// 画素・デバイス名・NSError の文言は、Rust へ渡さずログにも出さない。

#import <AVFoundation/AVFoundation.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#include <stdint.h>

extern void fandhe_rust_camera_capture_event(uint64_t id, int32_t kind, const uint8_t *jpeg, size_t len);

@interface FandheMacCameraDelegate : NSObject <AVCapturePhotoCaptureDelegate>
@property(nonatomic) uint64_t requestId;
@property(nonatomic, strong) NSData *jpeg;
@end

@implementation FandheMacCameraDelegate
- (void)captureOutput:(AVCapturePhotoOutput *)output
    didFinishProcessingPhoto:(AVCapturePhoto *)photo
                       error:(NSError *)error {
    self.jpeg = error == nil ? [photo fileDataRepresentation] : nil;
}

// 1 回の撮影で必ず最後に呼ばれる。
- (void)captureOutput:(AVCapturePhotoOutput *)output
    didFinishCaptureForResolvedSettings:(AVCaptureResolvedPhotoSettings *)resolvedSettings
                                  error:(NSError *)error {
    NSData *jpeg = error == nil ? self.jpeg : nil;
    fandhe_rust_camera_capture_event(self.requestId, jpeg.length > 0 ? 0 : 2, jpeg.bytes, jpeg.length);
}
@end

// 映像 1 枚ごとに、16 画素おきの平均の明るさを知らせる（kind 4）。
@interface FandheMacCameraFrames : NSObject <AVCaptureVideoDataOutputSampleBufferDelegate>
@property(nonatomic) uint64_t requestId;
@end

@implementation FandheMacCameraFrames
- (void)captureOutput:(AVCaptureOutput *)output
    didOutputSampleBuffer:(CMSampleBufferRef)sampleBuffer
           fromConnection:(AVCaptureConnection *)connection {
    CVPixelBufferRef pixels = CMSampleBufferGetImageBuffer(sampleBuffer);
    if (pixels == NULL || CVPixelBufferLockBaseAddress(pixels, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess) {
        return;
    }
    // 下の videoSettings で 32BGRA を頼んでいるが、届いた枚で確かめる。違う形の枚は読まずに捨てる
    // （1 画素 4 バイトとして読むとバッファの外へ出うる）。
    const uint8_t *base = CVPixelBufferGetBaseAddress(pixels);
    size_t width = CVPixelBufferGetWidth(pixels);
    size_t height = CVPixelBufferGetHeight(pixels);
    size_t stride = CVPixelBufferGetBytesPerRow(pixels);
    if (base == NULL || CVPixelBufferGetPixelFormatType(pixels) != kCVPixelFormatType_32BGRA ||
        stride / 4 < width) {
        CVPixelBufferUnlockBaseAddress(pixels, kCVPixelBufferLock_ReadOnly);
        return;
    }
    uint64_t sum = 0;
    uint64_t count = 0;
    for (size_t y = 0; y < height; y += 16) {
        for (size_t x = 0; x < width; x += 16) {
            const uint8_t *p = base + y * stride + x * 4;
            sum += (p[0] + 2 * p[1] + p[2]) / 4;
            count++;
        }
    }
    CVPixelBufferUnlockBaseAddress(pixels, kCVPixelBufferLock_ReadOnly);
    if (count > 0) {
        uint8_t luma = (uint8_t)(sum / count);
        fandhe_rust_camera_capture_event(self.requestId, 4, &luma, 1);
    }
}
@end

// 開いているカメラ（同時に 1 件）。
static AVCaptureSession *g_session = nil;
static AVCapturePhotoOutput *g_output = nil;
static FandheMacCameraFrames *g_frames = nil;
static NSArray *g_observers = nil;
static FandheMacCameraDelegate *g_delegate = nil;

// カメラの許可を求める。0 = 応答を後で知らせる / 1 = カメラが無い（許可の窓を出さない）。
int32_t fandhe_macos_camera_authorize(uint64_t id) {
    @autoreleasepool {
        if ([AVCaptureDevice defaultDeviceWithMediaType:AVMediaTypeVideo] == nil) {
            return 1;
        }
        [AVCaptureDevice requestAccessForMediaType:AVMediaTypeVideo
                                 completionHandler:^(BOOL granted) {
                                   fandhe_rust_camera_capture_event(id, granted ? 0 : 1, NULL, 0);
                                 }];
        return 0;
    }
}

// カメラを開く。0 = 映像が流れている（明るさを kind 4 で知らせる。映像の出力を足せないカメラでは知らせない）
// / 1 = カメラが無い / それ以外 = 失敗。
// どれでも `fandhe_macos_camera_close` を呼ぶ。
int32_t fandhe_macos_camera_open(uint64_t id) {
    @autoreleasepool {
        AVCaptureDevice *device = [AVCaptureDevice defaultDeviceWithMediaType:AVMediaTypeVideo];
        if (device == nil) {
            return 1;
        }
        AVCaptureDeviceInput *input = [AVCaptureDeviceInput deviceInputWithDevice:device error:nil];
        AVCaptureSession *session = [[AVCaptureSession alloc] init];
        AVCapturePhotoOutput *output = [[AVCapturePhotoOutput alloc] init];
        if ([session canSetSessionPreset:AVCaptureSessionPresetPhoto]) {
            session.sessionPreset = AVCaptureSessionPresetPhoto;
        }
        if (input == nil || ![session canAddInput:input]) {
            return 2;
        }
        [session addInput:input];
        if (![session canAddOutput:output]) {
            return 2;
        }
        [session addOutput:output];
        // 自動露出が合う前の 1 枚を撮らないよう、映像の明るさを見る（`isAdjustingExposure` は内蔵カメラで偽のまま）。
        // 足せないカメラでは足さずに開く。明るさは届かず、Rust 側の時計の期限で撮る。
        AVCaptureVideoDataOutput *frames = [[AVCaptureVideoDataOutput alloc] init];
        frames.videoSettings = @{(NSString *)kCVPixelBufferPixelFormatTypeKey : @(kCVPixelFormatType_32BGRA)};
        if ([session canAddOutput:frames]) {
            [session addOutput:frames];
            g_frames = [FandheMacCameraFrames new];
            g_frames.requestId = id;
            [frames setSampleBufferDelegate:g_frames
                                      queue:dispatch_queue_create("fandhe.camera.frames", DISPATCH_QUEUE_SERIAL)];
        }
        void (^onFailure)(NSNotification *) = ^(NSNotification *__unused n) {
            fandhe_rust_camera_capture_event(id, 3, NULL, 0);
        };
        NSNotificationCenter *nc = [NSNotificationCenter defaultCenter];
        g_observers = @[
            [nc addObserverForName:AVCaptureSessionRuntimeErrorNotification
                            object:session
                             queue:nil
                        usingBlock:onFailure],
            [nc addObserverForName:AVCaptureDeviceWasDisconnectedNotification
                            object:device
                             queue:nil
                        usingBlock:onFailure],
        ];
        g_session = session;
        g_output = output;
        [session startRunning];
        return session.isRunning ? 0 : 2;
    }
}

// 1 枚撮る。0 = 結果を後で知らせる / それ以外 = 失敗。
int32_t fandhe_macos_camera_shoot(uint64_t id) {
    @autoreleasepool {
        g_delegate = [FandheMacCameraDelegate new];
        g_delegate.requestId = id;
        @try {
            // 既定の設定は JPEG。映像が止まっているなどの条件違反は例外で届く。
            [g_output capturePhotoWithSettings:[AVCapturePhotoSettings photoSettings] delegate:g_delegate];
            return 0;
        } @catch (NSException *__unused e) {
            return 2;
        }
    }
}

// カメラを閉じる。1 = 閉じた（開いていないときを含む）/ 0 = まだ動いている（次の呼び出しで閉じ直す）。
int32_t fandhe_macos_camera_close(void) {
    @autoreleasepool {
        for (id observer in g_observers) {
            [[NSNotificationCenter defaultCenter] removeObserver:observer];
        }
        g_observers = nil;
        // 完全に止まるまで戻らない。
        [g_session stopRunning];
        if (g_session.isRunning) {
            return 0;
        }
        g_session = nil;
        g_output = nil;
        g_frames = nil;
        g_delegate = nil;
        return 1;
    }
}
