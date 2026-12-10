// NFC タグ読み取りの iOS 実装（CoreNFC `NFCNDEFReaderSession`、最初の 1 枚で終わる）。
// `crates/fandhe-cap-nfc/src/ios.rs` から C ABI で呼ばれ、本 crate の `build.rs` がコンパイルする（iOS のみ）。
//
// 契約:
//   fandhe_ios_nfc_start(id, max_bytes) -> 0: main queue へ積んで戻る。要求ごとに完了を必ず 1 回だけ
//     fandhe_rust_nfc_complete(id, code, bytes, len) で渡す（セッションの無効化を見届けてから）。
//   fandhe_ios_nfc_cancel(id) -> 0: その要求のセッションを無効化し、完了を CANCELLED で渡す。
//   結果コードは Java の NfcReadHelper.CODE_*（Rust の `crate::bridge`）と同じ値。
//   `bytes` は NDEF メッセージを組み直したもの（ID は載せない）で、呼び出しの間だけ有効。
// 状態はすべて main queue で触る（セッションの delegate も main queue）。
// ログ: タグの中身・NSError は出さない。

#import <CoreNFC/CoreNFC.h>
#import <Foundation/Foundation.h>
#import <UIKit/UIKit.h>

enum {
    CODE_OK = 0,
    CODE_EMPTY = 1,
    CODE_UNSUPPORTED = 2,
    CODE_DISABLED = 3,
    CODE_UNREADABLE = 5,
    CODE_TOO_LARGE = 6,
    CODE_INTERRUPTED = 7,
    CODE_FAILED = 8,
    CODE_CANCELLED = 9,
};

void fandhe_rust_nfc_complete(uint64_t request_id, int32_t code, const uint8_t *bytes, size_t len);

/// 要求 1 件のセッションの delegate。読めた結果は無効化まで持ち、無効化で 1 回だけ渡す。
@interface FandheNfcRead : NSObject <NFCNDEFReaderSessionDelegate>
@property(nonatomic) uint64_t requestId;
@property(nonatomic) NSUInteger maxBytes;
@property(nonatomic, strong) NFCNDEFReaderSession *session;
@property(nonatomic) BOOL hasResult;
@property(nonatomic) int32_t code;
@property(nonatomic, strong) NSData *bytes;
@property(nonatomic) BOOL cancelled;
@property(nonatomic) BOOL interrupted;
@property(nonatomic, strong) id backgroundObserver;
@end

static FandheNfcRead *gCurrent;
// 完了を渡すまで delegate を生かす（セッションが delegate を強く持つかは文書に無い）。
static NSMutableSet<FandheNfcRead *> *gLive;

/// NDEF メッセージを組み直す（SR は 255 バイト以下のとき、ID は載せない）。`max` を超えたら TOO_LARGE。
static int32_t encode_message(NFCNDEFMessage *message, NSUInteger max, NSData **out) {
    NSArray<NFCNDEFPayload *> *records = message.records;
    if (records.count == 0) {
        return CODE_EMPTY;
    }
    NSMutableData *data = [NSMutableData data];
    for (NSUInteger i = 0; i < records.count; i++) {
        NFCNDEFPayload *r = records[i];
        NSUInteger tnf = (NSUInteger)r.typeNameFormat, typeLen = r.type.length, payloadLen = r.payload.length;
        if (tnf > 7 || typeLen > 255) {
            return CODE_UNREADABLE;
        }
        BOOL shortRecord = payloadLen <= 255;
        NSUInteger need = 2 + (shortRecord ? 1 : 4) + typeLen;
        if (need > max || payloadLen > max - need || data.length > max - need - payloadLen) {
            return CODE_TOO_LARGE;
        }
        uint8_t header = (uint8_t)tnf | (i == 0 ? 0x80 : 0) | (i + 1 == records.count ? 0x40 : 0) |
                         (shortRecord ? 0x10 : 0);
        uint8_t head[6] = {header, (uint8_t)typeLen};
        NSUInteger headLen = 2;
        if (shortRecord) {
            head[headLen++] = (uint8_t)payloadLen;
        } else {
            uint32_t be = CFSwapInt32HostToBig((uint32_t)payloadLen);
            memcpy(head + headLen, &be, 4);
            headLen += 4;
        }
        [data appendBytes:head length:headLen];
        [data appendData:r.type];
        [data appendData:r.payload];
    }
    *out = data;
    return CODE_OK;
}

/// 無効化の理由を結果コードへ写す。未知のコードは FAILED（成功に畳まない）。
static int32_t code_for_invalidation(NSError *error) {
    if (![error.domain isEqualToString:NFCErrorDomain]) {
        return CODE_FAILED;
    }
    switch (error.code) {
    case NFCNdefReaderSessionErrorZeroLengthMessage:
        return CODE_EMPTY;
    case NFCReaderErrorUnsupportedFeature:
        return CODE_UNSUPPORTED;
    case NFCReaderErrorRadioDisabled:
        return CODE_DISABLED;
    case NFCReaderTransceiveErrorTagConnectionLost:
    case NFCReaderTransceiveErrorRetryExceeded:
    case NFCReaderTransceiveErrorTagResponseError:
    case NFCReaderTransceiveErrorTagNotConnected:
    case NFCReaderTransceiveErrorPacketTooLong:
        return CODE_UNREADABLE;
    // 利用者がシステムのシートで取り消した・セッションが外から終わった（背面への移動など）は中断。
    case NFCReaderSessionInvalidationErrorUserCanceled:
    case NFCReaderSessionInvalidationErrorSessionTerminatedUnexpectedly:
        return CODE_INTERRUPTED;
    default:
        return CODE_FAILED;
    }
}

static void finish(FandheNfcRead *read, int32_t code, NSData *bytes) {
    if (read.backgroundObserver) {
        [[NSNotificationCenter defaultCenter] removeObserver:read.backgroundObserver];
        read.backgroundObserver = nil;
    }
    if (gCurrent == read) {
        gCurrent = nil;
    }
    read.session = nil;
    [gLive removeObject:read];
    fandhe_rust_nfc_complete(read.requestId, code, bytes.bytes, bytes.length);
}

@implementation FandheNfcRead

- (void)readerSession:(NFCNDEFReaderSession *)session didDetectNDEFs:(NSArray<NFCNDEFMessage *> *)messages {
    if (self.hasResult || self.cancelled || self.interrupted) {
        return;
    }
    NSData *bytes = nil;
    self.code = messages.count == 0 ? CODE_EMPTY : encode_message(messages.firstObject, self.maxBytes, &bytes);
    self.bytes = bytes;
    self.hasResult = YES;
    // invalidateAfterFirstRead で OS も閉じるが、無効化の通知を早めるため自分でも閉じる。
    [session invalidateSession];
}

- (void)readerSession:(NFCNDEFReaderSession *)session didInvalidateWithError:(NSError *)error {
    if (self.session == nil) {
        return;
    }
    if (self.hasResult) {
        finish(self, self.code, self.bytes);
    } else if (self.cancelled) {
        finish(self, CODE_CANCELLED, nil);
    } else if (self.interrupted) {
        finish(self, CODE_INTERRUPTED, nil);
    } else {
        finish(self, code_for_invalidation(error), nil);
    }
}

@end

int32_t fandhe_ios_nfc_start(uint64_t request_id, uint32_t max_bytes) {
    dispatch_async(dispatch_get_main_queue(), ^{
        // 前の要求のセッションが残っていれば閉じる（その完了は Rust 側で id 不一致として捨てられる）。
        if (gCurrent) {
            gCurrent.cancelled = YES;
            [gCurrent.session invalidateSession];
        }
        // 端末が NFC を読めるかは要求のたびに OS へ問う（シミュレータ・iPad は偽）。
        if (!NFCNDEFReaderSession.readingAvailable) {
            fandhe_rust_nfc_complete(request_id, CODE_UNSUPPORTED, NULL, 0);
            return;
        }
        FandheNfcRead *read = [FandheNfcRead new];
        read.requestId = request_id;
        read.maxBytes = max_bytes;
        read.session = [[NFCNDEFReaderSession alloc] initWithDelegate:read
                                                                queue:dispatch_get_main_queue()
                                             invalidateAfterFirstRead:YES];
        if (read.session == nil) {
            fandhe_rust_nfc_complete(request_id, CODE_FAILED, NULL, 0);
            return;
        }
        // 背面へ移ったら期限を待たずに閉じて中断にする。
        __weak FandheNfcRead *weakRead = read;
        read.backgroundObserver = [[NSNotificationCenter defaultCenter]
            addObserverForName:UIApplicationDidEnterBackgroundNotification
                        object:nil
                         queue:[NSOperationQueue mainQueue]
                    usingBlock:^(__unused NSNotification *note) {
                        FandheNfcRead *r = weakRead;
                        if (r.session && !r.hasResult && !r.cancelled) {
                            r.interrupted = YES;
                            [r.session invalidateSession];
                        }
                    }];
        if (gLive == nil) {
            gLive = [NSMutableSet set];
        }
        [gLive addObject:read];
        gCurrent = read;
        [read.session beginSession];
    });
    return 0;
}

int32_t fandhe_ios_nfc_cancel(uint64_t request_id) {
    dispatch_async(dispatch_get_main_queue(), ^{
        FandheNfcRead *read = gCurrent;
        if (read && read.requestId == request_id && read.session) {
            read.cancelled = YES;
            [read.session invalidateSession];
        }
    });
    return 0;
}
