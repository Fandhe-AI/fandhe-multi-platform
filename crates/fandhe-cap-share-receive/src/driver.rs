//! `fandhe_core::screens::share_receive_show` の effect ドライバ（share-receive 機能 crate の `driver`）。
//!
//! 毎フレーム受け口（[`ShareReceive::snapshot`]）を読み、変化があれば `CompletionSender` 経由で画面へ送る。
//! 呼び出し元は `fandhe-gallery` の `screens/registry.rs` の `effect` 区画。画面の状態型
//! （`ShareGuide` を含む）を参照してよいのは本モジュールだけ（契約・OS 実装は `crate` 直下・`android` / `macos`。
//! `consumer-app-structure.md` §8.1）。
//!
//! Web は同名の wasm32 版 `share_receive_show_effect`（`fandhe_platform_web::Applier` を受け取る）が DOM 出力の画面を
//! 動かし、本ファイルのネイティブ版の effect は wasm32 では外す（crate doc の「Web（wasm32）」）。

#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use fandhe_core::screens::share_receive_show::{
    ShareGuide, ShareReceiveShowState, apply_snapshot, apply_unreadable, apply_unsupported,
    set_guide,
};
#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

#[cfg(not(target_arch = "wasm32"))]
use crate::{ShareReceive, ShareReceiveError, platform_share_receive};

/// 受け口を読み直す間隔。
#[cfg(not(target_arch = "wasm32"))]
const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// 現在の OS の受け取り方の案内（`platform_share_receive` と同じ cfg 集合。Web は wasm32 版の effect が持つ）。
#[cfg(not(target_arch = "wasm32"))]
fn platform_guide() -> ShareGuide {
    #[cfg(target_os = "macos")]
    {
        ShareGuide::MacServices
    }
    #[cfg(target_os = "android")]
    {
        ShareGuide::AndroidShare
    }
    #[cfg(target_os = "ios")]
    {
        ShareGuide::IosShare
    }
    #[cfg(not(any(target_os = "macos", target_os = "android", target_os = "ios")))]
    {
        ShareGuide::None
    }
}

/// 受け口を 1 回読み、変化があれば画面へ送る。
///
/// 読めない（`Unavailable`）ときは読めない表示を 1 回送り、ポーリングを続ける。次に読めたら
/// `seq` が同じでもスナップショットを送り直し、画面を通常の表示へ戻す（遷移は画面モジュールの doc）。
#[cfg(not(target_arch = "wasm32"))]
fn drive(
    state: &ShareReceiveShowState,
    sender: &CompletionSender<ShareReceiveShowState>,
    sr: &dyn ShareReceive,
    guide: ShareGuide,
) {
    match sr.snapshot() {
        Ok(snap) => {
            // 受信側（描画ループ）がドロップ済みの送信失敗は無視してよい
            // （coding-rust.md: panic を API 契約にしない）。
            if state.guide() != guide {
                let _ = sender.send(Box::new(move |s: &mut ShareReceiveShowState| {
                    set_guide(s, guide);
                }));
            }
            if state.seq() != Some(snap.seq) || state.is_unreadable() {
                let last = snap.last.map(|r| (r.text, r.received_at_unix_ms));
                let _ = sender.send(Box::new(move |s: &mut ShareReceiveShowState| {
                    apply_snapshot(s, snap.seq, last, snap.rejected);
                }));
            }
            sender.request_repaint_after(POLL_INTERVAL);
        }
        Err(ShareReceiveError::Unsupported) => {
            if !state.is_unsupported() {
                let _ = sender.send(Box::new(apply_unsupported));
            }
        }
        // 受け口を読めない（iOS の `Unavailable`）。未受信と区別して画面へ出し、次回に読み直す。
        Err(_) => {
            if !state.is_unreadable() {
                let _ = sender.send(Box::new(apply_unreadable));
            }
            sender.request_repaint_after(POLL_INTERVAL);
        }
    }
}

/// `fandhe-gallery` の `screens/registry.rs` の `effect` 区画から `share_receive_show` 画面用に
/// 配線される effect ドライバ（`fn(&S, &CompletionSender<S>)` の契約、`url_scheme` の `drive` と同型）。
#[cfg(not(target_arch = "wasm32"))]
pub fn share_receive_show_effect(
    state: &ShareReceiveShowState,
    sender: &CompletionSender<ShareReceiveShowState>,
) {
    drive(state, sender, platform_share_receive(), platform_guide());
}

/// DOM 出力の画面（wasm32）の effect。`fandhe-web-dom` の demo が `mount_with_effect` へ渡す。受け口と 1 回限りの読み込みは公開入口（`crate::web::WebShareReceive`）と共有し、読んだら
/// `?screen=share_receive_show` へ置き換える。effect は読み込みのたびに呼ばれるのでポーリングは要らない。
/// `shutdown`・マウントごとの資源を持たないので `register_teardown()`・`on_mount_release` は使わない。
#[cfg(target_arch = "wasm32")]
pub fn share_receive_show_effect(
    state: &fandhe_core::screens::share_receive_show::ShareReceiveShowState,
    applier: &fandhe_platform_web::Applier<
        fandhe_core::screens::share_receive_show::ShareReceiveShowState,
    >,
) {
    use fandhe_core::screens::share_receive_show::{
        ShareGuide, apply_snapshot, apply_unsupported, set_guide,
    };
    if state.is_unsupported() {
        return;
    }
    // secure context 外は PWA を入れられず共有先になれない。待たせず未対応として確定する。
    let Ok(snap) = crate::web::snapshot(crate::web::cleaned_url) else {
        applier.apply(apply_unsupported);
        return;
    };
    let need_guide = state.guide() == ShareGuide::None;
    let need_snapshot = state.seq() != Some(snap.seq);
    if need_guide || need_snapshot {
        applier.apply(move |s| {
            if need_guide {
                set_guide(s, ShareGuide::WebPwa);
            }
            if need_snapshot {
                apply_snapshot(
                    s,
                    snap.seq,
                    snap.last.map(|t| (t.text, t.received_at_unix_ms)),
                    snap.rejected,
                );
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ShareInbox, ShareSnapshot, UnsupportedShareReceive};
    use std::sync::Arc;
    use std::sync::mpsc::{Receiver, channel};

    use fandhe_runtime::{Completion, RepaintWaker};

    struct NoopWaker;
    impl RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: Duration) {}
    }

    struct InboxBacked(ShareInbox);
    impl ShareReceive for InboxBacked {
        fn snapshot(&self) -> Result<ShareSnapshot, ShareReceiveError> {
            Ok(self.0.snapshot())
        }
    }

    fn sender_with_channel() -> (
        CompletionSender<ShareReceiveShowState>,
        Receiver<Completion<ShareReceiveShowState>>,
    ) {
        let (tx, rx) = channel();
        (CompletionSender::new(tx, Arc::new(NoopWaker)), rx)
    }

    fn drain(
        rx: &Receiver<Completion<ShareReceiveShowState>>,
        state: &mut ShareReceiveShowState,
    ) -> usize {
        let mut n = 0;
        while let Ok(c) = rx.try_recv() {
            c(state);
            n += 1;
        }
        n
    }

    #[test]
    fn sends_on_first_read_then_only_when_seq_changes() {
        let (tx, rx) = sender_with_channel();
        let src = InboxBacked(ShareInbox::new());
        let mut state = ShareReceiveShowState::default();

        drive(&state, &tx, &src, ShareGuide::None);
        assert_eq!(drain(&rx, &mut state), 1);
        assert_eq!(state.seq(), Some(0));

        drive(&state, &tx, &src, ShareGuide::None);
        assert_eq!(drain(&rx, &mut state), 0);

        // 拒否でも seq が変われば送る。
        let _ = src.0.receive_bytes(Some(&[0xff]), 1);
        drive(&state, &tx, &src, ShareGuide::None);
        assert_eq!(drain(&rx, &mut state), 1);
        assert_eq!(state.seq(), Some(1));
    }

    #[test]
    fn guide_is_sent_once() {
        let (tx, rx) = sender_with_channel();
        let src = InboxBacked(ShareInbox::new());
        let mut state = ShareReceiveShowState::default();

        drive(&state, &tx, &src, ShareGuide::MacServices);
        // guide + snapshot
        assert_eq!(drain(&rx, &mut state), 2);
        assert_eq!(state.guide(), ShareGuide::MacServices);

        drive(&state, &tx, &src, ShareGuide::MacServices);
        assert_eq!(drain(&rx, &mut state), 0);
    }

    struct Flaky(ShareInbox, std::sync::atomic::AtomicBool);
    impl ShareReceive for Flaky {
        fn snapshot(&self) -> Result<ShareSnapshot, ShareReceiveError> {
            if self.1.load(std::sync::atomic::Ordering::Relaxed) {
                Err(ShareReceiveError::Unavailable)
            } else {
                Ok(self.0.snapshot())
            }
        }
    }

    #[test]
    fn unavailable_is_shown_once_then_recovers() {
        let (tx, rx) = sender_with_channel();
        let src = Flaky(ShareInbox::new(), std::sync::atomic::AtomicBool::new(false));
        let mut state = ShareReceiveShowState::default();

        drive(&state, &tx, &src, ShareGuide::None);
        drain(&rx, &mut state);
        assert!(!state.is_unreadable());

        src.1.store(true, std::sync::atomic::Ordering::Relaxed);
        drive(&state, &tx, &src, ShareGuide::None);
        assert_eq!(drain(&rx, &mut state), 1);
        assert!(state.is_unreadable());
        drive(&state, &tx, &src, ShareGuide::None);
        assert_eq!(drain(&rx, &mut state), 0);

        // seq は変わらないが、読めたら戻す。
        src.1.store(false, std::sync::atomic::Ordering::Relaxed);
        drive(&state, &tx, &src, ShareGuide::None);
        assert_eq!(drain(&rx, &mut state), 1);
        assert!(!state.is_unreadable());
        assert_eq!(state.seq(), Some(0));
    }

    #[test]
    fn unsupported_is_sent_once() {
        let (tx, rx) = sender_with_channel();
        let mut state = ShareReceiveShowState::default();

        drive(&state, &tx, &UnsupportedShareReceive, ShareGuide::None);
        assert_eq!(drain(&rx, &mut state), 1);
        assert!(state.is_unsupported());

        drive(&state, &tx, &UnsupportedShareReceive, ShareGuide::None);
        assert_eq!(drain(&rx, &mut state), 0);
    }
}
