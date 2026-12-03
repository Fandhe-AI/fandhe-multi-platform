//! `fetch` の応答の本文を上限つきで読む土台（http-get・http-request の Web 実装が共有する。http-request.md §9・§13）。
//!
//! 本文は `array_buffer()` で一括確保せず、`ReadableStream` でチャンクごとに読みながら数え、上限を超えるチャンクは
//! コピーする前に打ち切る（上限をメモリ枯渇の防止として効かせるため）。`Content-Length` があれば読む前にも確かめる。
//! 上限を超えたら `AbortController` を `abort` し、reader も `cancel` して転送を止める。
//! 期限のタイマー・`fetch` の呼び出し・失敗の写像は各機能 crate に残す（期限か通信の失敗かは呼び出し側が
//! `AbortSignal::aborted` で分ける）。本文・例外の `message` はログへ出さない。

// native では上限の判定の試験だけが使う。
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

/// 読んだ長さ `len` が上限 `max` を超えたか。上限ちょうどは通す。
fn over_limit(len: u64, max: u64) -> bool {
    len > max
}

/// 本文の読み取りの失敗。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyError {
    /// 本文が上限を超えた。転送は打ち切った。
    TooLarge,
    /// 読み取りに失敗した（通信の途中切れ・`abort`）。期限か通信の失敗かは呼び出し側が `AbortSignal` で分ける。
    Failed,
}

#[cfg(target_arch = "wasm32")]
pub use browser::read_body_limited;

#[cfg(target_arch = "wasm32")]
mod browser {
    use js_sys::Uint8Array;
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{
        AbortController, ReadableStreamDefaultReader, ReadableStreamReadResult, Response,
    };

    use super::{BodyError, over_limit};

    /// `response` の本文を `max_bytes` まで読む。本文が無ければ空を返す。
    ///
    /// `controller` は `fetch` に渡したもの。上限を超えたら `abort` して転送を止める。
    pub async fn read_body_limited(
        response: &Response,
        max_bytes: u64,
        controller: &AbortController,
    ) -> Result<Vec<u8>, BodyError> {
        // `Content-Length` は信頼できない（chunked では無い）ため、読みながらも数える。
        if let Ok(Some(header)) = response.headers().get("content-length")
            && header
                .parse::<u64>()
                .is_ok_and(|len| over_limit(len, max_bytes))
        {
            controller.abort();
            return Err(BodyError::TooLarge);
        }
        let Some(stream) = response.body() else {
            return Ok(Vec::new());
        };
        let reader: ReadableStreamDefaultReader = stream
            .get_reader()
            .dyn_into()
            .map_err(|_| BodyError::Failed)?;
        let mut bytes: Vec<u8> = Vec::new();
        loop {
            let read: ReadableStreamReadResult = JsFuture::from(reader.read())
                .await
                .map_err(|_| BodyError::Failed)?
                .unchecked_into();
            if read.get_done().unwrap_or(true) {
                return Ok(bytes);
            }
            let chunk = Uint8Array::new(&read.get_value());
            // コピーする前に確かめる（超えるチャンクを確保しない）。
            if over_limit(bytes.len() as u64 + u64::from(chunk.length()), max_bytes) {
                // 先に `abort` してストリームを失敗にし、`cancel` が解決しないまま待ち続けないようにする。
                // 結果は捨ててよい。返す失敗は決まっている。
                controller.abort();
                let _ = JsFuture::from(reader.cancel()).await;
                return Err(BodyError::TooLarge);
            }
            bytes.extend_from_slice(&chunk.to_vec());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::over_limit;

    #[test]
    fn limit_is_inclusive() {
        assert!(!over_limit(8, 8), "上限ちょうどは通す");
        assert!(over_limit(9, 8));
        assert!(!over_limit(0, 0));
    }
}
