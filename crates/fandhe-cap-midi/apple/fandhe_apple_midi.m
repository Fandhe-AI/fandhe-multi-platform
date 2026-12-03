// Phase 11 の拡充ループ（親 #1137）型サンプル「MIDI 入力」: macOS（Issue #1398）・iOS（Issue #1399）共用の実装。
// CoreMIDI で接続中の MIDI 入力ソースを購読し、UMP（MIDI 1.0 プロトコル）のワード列を Rust へ渡す。
//
// `crates/fandhe-cap-midi/src/apple.rs` から C ABI 経由で呼ばれる。`build.rs::build_macos`
// （macOS）・`build_ios` がコンパイルし CoreMIDI をリンクする。iOS は iOS 14 以降で動き、
// それ未満は失敗。iOS ではペアリング UI（CABTMIDICentralViewController）を使わず、
// ペア済み・他アプリで接続済みのソースだけを受ける。背景遷移中の受信継続は守らない範囲。
//
// 契約:
//   fandhe_apple_midi_start(uint64_t epoch)
//     購読を epoch のものに置き換える操作をキューへ積んで戻る。epoch は Rust が開始ごとに採番する 0 以外の値。
//     結果は fandhe_rust_midi_sources で 1 回届く。
//   fandhe_apple_midi_stop(void)
//     全ソースを切断する操作をキューへ積んで戻る。冪等。client / port はプロセス寿命で 1 つだけ持ち、
//     破棄しない（Apple の注意に従う）。
//   fandhe_rust_midi_ump(const uint32_t *words, uint32_t count, uint64_t epoch)  -- Rust 側が公開
//     受信コールバック 1 回につき 1 回、全パケットの words を連結して渡す（UMP のメッセージは
//     パケットをまたがない）。epoch は接続したときの値。今の購読と違えば Rust が捨てる。
//   fandhe_rust_midi_sources(uint32_t count, uint32_t failed, uint64_t epoch)  -- Rust 側が公開
//     接続できたソース数と、できなかった数。開始のとき 1 回と、SetupChanged のたびに呼ぶ。
//     client / port を作れない、または OS が古いときは (0, 1)。OSStatus の生値は渡さない（security.md A09）。
//
// 並行性（device-bridge-contracts.md 11）: CoreMIDI の操作と下の static は、直列キュー 1 本の中だけで触る。
// 切断は実行中の受信ブロックの終わりを待つため、受信スレッドや Rust のロックの中では行わない。
//
// 演奏内容（ノート・ベロシティ・バイト列）はログへ出力しない。権限・entitlement は不要の見込み
// （#1397 で確認）。MIDINetworkSession は有効にしない（ローカルネットワークの許可を求めない）。

#import <CoreMIDI/CoreMIDI.h>
#import <Foundation/Foundation.h>
#include <stdlib.h>
#include <string.h>

extern void fandhe_rust_midi_ump(const uint32_t *words, uint32_t count, uint64_t epoch);
extern void fandhe_rust_midi_sources(uint32_t count, uint32_t failed, uint64_t epoch);

// 以下はキューの中だけで読み書きする。g_epoch は購読中の開始の番号で、0 = 停止中。
static uint64_t g_epoch = 0;
static MIDIClientRef g_client = 0;
static MIDIPortRef g_port = 0;
static NSMutableSet<NSNumber *> *g_connected = nil;

static dispatch_queue_t fandhe_queue(void) {
    static dispatch_queue_t queue;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        queue = dispatch_queue_create("fandhe-midi", DISPATCH_QUEUE_SERIAL_WITH_AUTORELEASE_POOL);
    });
    return queue;
}

// 受信ブロック。@autoreleasepool の内側で処理し、1 回のコールバックを Rust への 1 呼び出しにまとめる。
static void fandhe_deliver(const MIDIEventList *list, uint64_t epoch) {
    if (list == NULL) {
        return;
    }
    @autoreleasepool {
        uint32_t stack_buf[256];
        uint32_t *buf = stack_buf;
        size_t cap = 256;
        size_t n = 0;
        BOOL heap = NO;
        BOOL ok = YES;
        const MIDIEventPacket *p = &list->packet[0];
        for (UInt32 i = 0; i < list->numPackets && ok; i++) {
            size_t wc = p->wordCount;
            if (n + wc > cap) {
                size_t newcap = cap * 2 > n + wc ? cap * 2 : n + wc;
                uint32_t *nb = heap ? realloc(buf, newcap * sizeof(uint32_t))
                                    : malloc(newcap * sizeof(uint32_t));
                if (nb == NULL) {
                    ok = NO;
                    break;
                }
                if (!heap) {
                    memcpy(nb, buf, n * sizeof(uint32_t));
                    heap = YES;
                }
                buf = nb;
                cap = newcap;
            }
            memcpy(buf + n, p->words, wc * sizeof(uint32_t));
            n += wc;
            p = MIDIEventPacketNext(p);
        }
        if (ok && n > 0) {
            fandhe_rust_midi_ump(buf, (uint32_t)n, epoch);
        }
        if (heap) {
            free(buf);
        }
    }
}

// 現在のソースと接続済み集合の差分を接続 / 切断し、結果を Rust へ渡す。
static void fandhe_refresh(void) {
    NSMutableSet<NSNumber *> *now = [NSMutableSet set];
    ItemCount total = MIDIGetNumberOfSources();
    for (ItemCount i = 0; i < total; i++) {
        MIDIEndpointRef e = MIDIGetSource(i);
        if (e != 0) {
            [now addObject:@(e)];
        }
    }
    for (NSNumber *old in [g_connected copy]) {
        if (![now containsObject:old]) {
            MIDIPortDisconnectSource(g_port, (MIDIEndpointRef)old.unsignedIntValue);
            [g_connected removeObject:old];
        }
    }
    uint32_t failed = 0;
    for (NSNumber *e in now) {
        if (![g_connected containsObject:e]) {
            // refcon は値渡しで、解放が要らない。
            OSStatus st = MIDIPortConnectSource(g_port, (MIDIEndpointRef)e.unsignedIntValue,
                                                (void *)(uintptr_t)g_epoch);
            if (st == noErr) {
                [g_connected addObject:e];
            } else {
                failed++;
            }
        }
    }
    fandhe_rust_midi_sources((uint32_t)g_connected.count, failed, g_epoch);
}

static void fandhe_disconnect_all(void) {
    for (NSNumber *e in g_connected) {
        MIDIPortDisconnectSource(g_port, (MIDIEndpointRef)e.unsignedIntValue);
    }
    [g_connected removeAllObjects];
}

// client / port が無ければ作る（プロセス寿命で 1 つ）。
static BOOL fandhe_ensure_client(void) {
    if (g_port != 0) {
        return YES;
    }
    if (@available(macOS 11.0, iOS 14.0, *)) {
        g_connected = [NSMutableSet set];
        OSStatus st = MIDIClientCreateWithBlock(
            CFSTR("fandhe-midi"), &g_client, ^(const MIDINotification *msg) {
                if (msg->messageID != kMIDIMsgSetupChanged) {
                    return;
                }
                dispatch_async(fandhe_queue(), ^{
                    if (g_epoch != 0) {
                        fandhe_refresh();
                    }
                });
            });
        if (st != noErr) {
            return NO;
        }
        st = MIDIInputPortCreateWithProtocol(
            g_client, CFSTR("fandhe-midi-in"), kMIDIProtocol_1_0, &g_port,
            ^(const MIDIEventList *list, void *refcon) {
                fandhe_deliver(list, (uint64_t)(uintptr_t)refcon);
            });
        if (st != noErr) {
            g_port = 0;
            // 残すと再試行で二重に作られる。
            MIDIClientDispose(g_client);
            return NO;
        }
        return YES;
    }
    return NO;
}

void fandhe_apple_midi_start(uint64_t epoch) {
    dispatch_async(fandhe_queue(), ^{
        fandhe_disconnect_all();
        if (fandhe_ensure_client()) {
            g_epoch = epoch;
            fandhe_refresh();
        } else {
            fandhe_rust_midi_sources(0, 1, epoch);
        }
    });
}

void fandhe_apple_midi_stop(void) {
    dispatch_async(fandhe_queue(), ^{
        g_epoch = 0;
        fandhe_disconnect_all();
    });
}
