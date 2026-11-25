//! 実行時に作った WAV を `<audio>` で鳴らす土台（#1517）。
//!
//! 契約は crate doc の「WAV を鳴らす `<audio>`」節。media-playback・media-cast の Web 実装が呼び、
//! Blob・blob URL・`<audio>` の生成と解放を自分で持たない。`pagehide` と `visibilitychange` の扱い・期限・
//! 結果の写像は各機能に残す。どの終了経路も [`Audio`] の drop 1 か所を通す。
//!
//! `play()` の例外の分類（[`play_error_from_name`]）はブラウザに触れない純関数で、全ターゲットで試験する。

/// `play()` が拒まれた理由。各機能はこれを自分の失敗の型へ写す。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayError {
    /// 自動再生のブロック（`NotAllowedError`）。
    Blocked,
    /// 確定前の `pause()`・`src` の差し替えによる中断（`AbortError`）。
    Aborted,
    /// この音源を再生できない（`NotSupportedError`）。
    Unsupported,
    /// それ以外（`name` が無い・未知の `name`）。
    Other,
}

/// 例外の `name` だけを [`PlayError`] へ分ける。`message` は受け取らない（ログへ出さない）。
pub fn play_error_from_name(name: Option<&str>) -> PlayError {
    match name {
        Some("NotAllowedError") => PlayError::Blocked,
        Some("AbortError") => PlayError::Aborted,
        Some("NotSupportedError") => PlayError::Unsupported,
        _ => PlayError::Other,
    }
}

#[cfg(target_arch = "wasm32")]
pub use web::{Audio, AudioEvent, AudioOpenError, AudioPlacement, open_audio, play_audio};

#[cfg(target_arch = "wasm32")]
mod web {
    use std::future::Future;

    use js_sys::{Array, Reflect, Uint8Array};
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{Blob, BlobPropertyBag, Event, HtmlMediaElement, Url};

    use super::{PlayError, play_error_from_name};

    /// `document.body` 直下へ足すときの不可視の指定（mount root の再構築で消えないよう root の外に置く）。
    const HIDDEN_STYLE: &str =
        "position:fixed;left:0;top:0;width:1px;height:1px;opacity:0;pointer-events:none";

    const EVENTS: [&str; 3] = ["ended", "error", "pause"];

    /// `<audio>` を置く場所。今の 2 画面の違いを保つため呼び出し側が選ぶ。
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum AudioPlacement {
        /// DOM に入れない（media-playback）。
        Detached,
        /// `document.body` 直下へ不可視・`aria-hidden` で足す（Remote Playback が要る media-cast）。
        HiddenInBody,
    }

    /// [`open_audio`] が開けなかった理由。
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum AudioOpenError {
        /// `window`・`document` が無い。
        Unsupported,
        /// `<audio>`・Blob・blob URL を作れない、`document.body` が無い・足せない。
        Other,
    }

    /// 要素のイベント（[`open_audio`] の `on_event`）。
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum AudioEvent {
        /// `ended`（最後まで再生した）。
        Ended,
        /// `error`（読み込み・デコードの失敗）。
        Error,
        /// `pause`（`pause()`・OS や受信機の UI から止められた）。
        Pause,
    }

    /// WAV を流す `<audio>` 1 つ。blob URL と要素のイベントの購読を持つ。
    ///
    /// drop で、購読を外す → `pause()`（待ち中の `play()` の Promise を確定させる）→ `src` を外す →
    /// DOM から除く → blob URL を revoke の順に後片付けする。要らなくなった要求・画面のどの終了経路も、
    /// 持っている `Audio` を drop すればよい。
    pub struct Audio {
        el: HtmlMediaElement,
        url: Option<String>,
        listener: Option<Closure<dyn FnMut(Event)>>,
    }

    fn error_name(e: &JsValue) -> Option<String> {
        Reflect::get(e, &JsValue::from_str("name"))
            .ok()
            .and_then(|v| v.as_string())
    }

    fn wav_url(wav: &[u8]) -> Option<String> {
        let opts = BlobPropertyBag::new();
        opts.set_type("audio/wav");
        let parts = Array::of1(&Uint8Array::from(wav));
        let blob = Blob::new_with_u8_array_sequence_and_options(&parts, &opts).ok()?;
        Url::create_object_url_with_blob(&blob).ok()
    }

    /// `wav` から `audio/wav` の Blob と blob URL を作り、`<audio>` の `src` に渡す。バイト数の上限は
    /// 呼び出し側が先に確かめる。`loop` は返した要素へ呼び出し側が立てる。
    ///
    /// `on_event` は `src` を渡す前に購読する（直後に届く `error` を落とさない）。コールバックは
    /// イベントの中で呼ばれるため、画面の状態へは非同期に書き戻すこと。`Err` のときは作りかけの
    /// 要素・URL・購読を残さない。
    pub fn open_audio(
        wav: &[u8],
        placement: AudioPlacement,
        mut on_event: impl FnMut(AudioEvent) + 'static,
    ) -> Result<Audio, AudioOpenError> {
        let document = web_sys::window()
            .and_then(|w| w.document())
            .ok_or(AudioOpenError::Unsupported)?;
        let el: HtmlMediaElement = document
            .create_element("audio")
            .map_err(|_| AudioOpenError::Other)?
            .dyn_into()
            .map_err(|_| AudioOpenError::Other)?;
        let closure = Closure::<dyn FnMut(Event)>::new(move |e: Event| {
            on_event(match e.type_().as_str() {
                "ended" => AudioEvent::Ended,
                "error" => AudioEvent::Error,
                _ => AudioEvent::Pause,
            })
        });
        for ev in EVENTS {
            let _ = el.add_event_listener_with_callback(ev, closure.as_ref().unchecked_ref());
        }
        // ここから先の失敗は drop が後片付けする。
        let mut audio = Audio {
            el,
            url: None,
            listener: Some(closure),
        };
        if placement == AudioPlacement::HiddenInBody {
            let _ = audio.el.set_attribute("aria-hidden", "true");
            let _ = audio.el.set_attribute("style", HIDDEN_STYLE);
            let body = document.body().ok_or(AudioOpenError::Other)?;
            body.append_child(&audio.el)
                .map_err(|_| AudioOpenError::Other)?;
        }
        let url = wav_url(wav).ok_or(AudioOpenError::Other)?;
        audio.el.set_src(&url);
        audio.url = Some(url);
        Ok(audio)
    }

    /// [`Audio::element`] の `play()` を同期に呼ぶ（transient activation を保つため、ボタンを押した処理の中で呼ぶ）。
    /// 同期例外は `Err`、返した `Future` は Promise の reject を [`play_error_from_name`] で分けて返す。
    ///
    /// 要素を受け取るのは、呼び出し側が自分の表の借用を外してから呼べるようにするため。`Future` は `Audio` を
    /// 借りないので、待っている間に drop してよい（drop の `pause()` が `Aborted` で確定させる）。
    pub fn play_audio(
        el: &HtmlMediaElement,
    ) -> Result<impl Future<Output = Result<(), PlayError>> + 'static, PlayError> {
        let promise = el
            .play()
            .map_err(|e| play_error_from_name(error_name(&e).as_deref()))?;
        Ok(async move {
            JsFuture::from(promise)
                .await
                .map(drop)
                .map_err(|e| play_error_from_name(error_name(&e).as_deref()))
        })
    }

    impl Audio {
        /// `<audio>` の要素。`paused`・`currentTime`・`duration`・`error`・`loop`・`remote` を読み書きし、
        /// [`play_audio`] へ渡す。`src` を外す・DOM から除くのは drop に任せる。
        pub fn element(&self) -> &HtmlMediaElement {
            &self.el
        }
    }

    impl Drop for Audio {
        fn drop(&mut self) {
            if let Some(closure) = self.listener.take() {
                for ev in EVENTS {
                    let _ = self
                        .el
                        .remove_event_listener_with_callback(ev, closure.as_ref().unchecked_ref());
                }
                // 実行中のコールバックの中から drop されうるため、`Closure` の drop は次のタスクへ延ばす。
                wasm_bindgen_futures::spawn_local(async move { drop(closure) });
            }
            let _ = self.el.pause();
            let _ = self.el.remove_attribute("src");
            self.el.remove();
            if let Some(url) = self.url.take() {
                let _ = Url::revoke_object_url(&url);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_names_split_into_four_kinds() {
        let cases = [
            ("NotAllowedError", PlayError::Blocked),
            ("AbortError", PlayError::Aborted),
            ("NotSupportedError", PlayError::Unsupported),
            ("NotFoundError", PlayError::Other),
        ];
        for (name, want) in cases {
            assert_eq!(play_error_from_name(Some(name)), want, "{name}");
        }
        assert_eq!(play_error_from_name(None), PlayError::Other);
    }
}
