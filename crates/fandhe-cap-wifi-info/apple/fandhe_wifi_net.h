// Wi-Fi 1 件の受け渡し。macOS・iOS の .m が共有し、配置は `src/macos.rs` の `RawNet` と同じ。
#pragma once

#include <stddef.h>
#include <stdint.h>
#include <string.h>

#define FANDHE_SSID_MAX 32

typedef struct {
    uint8_t ssid[FANDHE_SSID_MAX];
    int32_t ssid_len;
    int32_t rssi;
} FandheWifiNet;

// SSID の生バイトを書く。無い（present = 0）・32 バイト超・長さがあるのに bytes が NULL は ssid_len = -1。
// 空の NSData は bytes が NULL になり得るため、長さ 0 では memcpy を呼ばない（NULL を渡すと未定義動作）。
static inline void FandheWifiNetSetSsid(FandheWifiNet *out, int present, const void *bytes,
                                        size_t len) {
    memset(out->ssid, 0, sizeof(out->ssid));
    if (!present || len > FANDHE_SSID_MAX || (bytes == NULL && len > 0)) {
        out->ssid_len = -1;
        return;
    }
    if (len > 0) {
        memcpy(out->ssid, bytes, len);
    }
    out->ssid_len = (int32_t)len;
}
