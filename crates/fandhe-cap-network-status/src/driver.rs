//! Phase 11 の拡充ループ（親 #1130、Issue #1282）「ネットワーク接続状態」の effect ドライバ。
//! `crate::contract::NetworkStatus` を一定間隔で読み、結果を
//! `fandhe_core::screens::network_status_show`（端末依存ゼロ）へ注入する
//! （`registry.rs` の `effect` 区画から毎フレーム同期に呼ばれる）。
//!
//! **間隔つき pull**（`fandhe-cap-gamepad` の `driver.rs` と同型）: 最終読取時刻から `READ_INTERVAL` 未満なら OS を
//! 読まず残り時間で再描画を予約する。読んだら次回の再描画を必ず予約し（入力が無いと egui が
//! 描画せずポーリングが止まる、契約表 4）、状態が変わらなければ送信を省略する。
//!
//! dispatch（[`platform_network_status`]）は全対象 OS の最終形。iOS は
//! `ios.rs`（Apple 共用実装）を返し、Android は `android.rs`
//! （`ConnectivityManager`、#1284）を返す。Web は `web.rs`（`navigator.onLine`、#1285。#1456 で `fandhe-web-dom` から移した）を返す。
//!
//! wasm32 の画面 effect は、DOM 出力（`fandhe-web-dom` の `mount_with_effect`）が呼ぶ `Applier` 版で、間隔は
//! `web.rs` の `setInterval` が刻む（`std::time::Instant` は wasm32 で panic するため、下の間隔つき pull は native に限る）。

use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Mutex;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Instant;

#[cfg(not(target_arch = "wasm32"))]
use crate::contract::READ_INTERVAL;
#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "ios",
    target_os = "android",
    target_arch = "wasm32"
)))]
use crate::contract::UnsupportedNetworkStatus;
use crate::contract::{ConnectionKind, NetworkSnapshot, NetworkStatus};
use crate::error::NetworkStatusError;
use fandhe_core::screens::network_status_show::{
    KindView, NetworkStatusShowState, ReadFailure, Reading, apply_read,
};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// 現在のプラットフォームに応じた実装を返す（プロセスで 1 個。macOS の monitor を
/// 二重に作らないため `OnceLock` で保持する）。入口は状態型に依存しないため、画面の外のアプリや
/// 他の機能 crate（map-view・lan-discovery）も使う。
pub fn platform_network_status() -> Arc<dyn NetworkStatus> {
    use std::sync::OnceLock;
    static INSTANCE: OnceLock<Arc<dyn NetworkStatus>> = OnceLock::new();
    INSTANCE
        .get_or_init(|| {
            #[cfg(target_os = "windows")]
            {
                Arc::new(crate::windows::WindowsNetworkStatus)
            }
            #[cfg(target_os = "macos")]
            {
                Arc::new(crate::apple::AppleNetworkStatus)
            }
            #[cfg(target_os = "ios")]
            {
                crate::ios::implementation()
            }
            #[cfg(target_os = "android")]
            {
                crate::android::implementation()
            }
            #[cfg(target_arch = "wasm32")]
            {
                Arc::new(crate::web::WebNetworkStatus)
            }
            #[cfg(not(any(
                target_os = "windows",
                target_os = "macos",
                target_os = "ios",
                target_os = "android",
                target_arch = "wasm32"
            )))]
            {
                Arc::new(UnsupportedNetworkStatus)
            }
        })
        .clone()
}

fn to_kind(k: ConnectionKind) -> KindView {
    match k {
        ConnectionKind::Wifi => KindView::Wifi,
        ConnectionKind::Cellular => KindView::Cellular,
        ConnectionKind::Ethernet => KindView::Ethernet,
        ConnectionKind::Other => KindView::Other,
        ConnectionKind::Unknown => KindView::Unknown,
    }
}

/// 契約の結果を画面の入力へ写す。失敗は固定文言へ畳み、OS 固有値を画面へ漏らさない
/// （security.md A09）。
fn to_result(r: Result<NetworkSnapshot, NetworkStatusError>) -> Result<Reading, ReadFailure> {
    match r {
        Ok(NetworkSnapshot::Online { kind, metered }) => Ok(Reading::Online {
            kind: to_kind(kind),
            metered,
        }),
        Ok(NetworkSnapshot::Offline) => Ok(Reading::Offline),
        Ok(NetworkSnapshot::Unknown) => Ok(Reading::Unknown),
        Err(NetworkStatusError::Unsupported(_)) => Err(ReadFailure::Unsupported),
        Err(_) => Err(ReadFailure::Failed("接続状態の取得".to_string())),
    }
}

/// 最終読取時刻（プロセス全体で 1 つ。`fandhe-cap-gamepad` の `driver.rs::LAST_TICK` と同じ位置づけ）。
#[cfg(not(target_arch = "wasm32"))]
static LAST_READ: Mutex<Option<Instant>> = Mutex::new(None);

/// 間隔判定・読取・送信省略を行う本体（テストから時刻と実装を差し込めるよう切り出す）。
#[cfg(not(target_arch = "wasm32"))]
fn drive(
    state: &NetworkStatusShowState,
    sender: &CompletionSender<NetworkStatusShowState>,
    net: &dyn NetworkStatus,
    now: Instant,
    last: &mut Option<Instant>,
) {
    if let Some(prev) = *last {
        let elapsed = now.saturating_duration_since(prev);
        if elapsed < READ_INTERVAL {
            sender.request_repaint_after(READ_INTERVAL - elapsed);
            return;
        }
    }
    *last = Some(now);
    // 送信を省略する分岐でも次回の読み取りを予約する。
    sender.request_repaint_after(READ_INTERVAL);

    let result = to_result(net.read());
    let mut next = state.clone();
    apply_read(&mut next, result.clone());
    if next == *state {
        return;
    }
    let _ = sender.send(Box::new(move |s: &mut NetworkStatusShowState| {
        apply_read(s, result);
    }));
}

/// `registry.rs` の `effect` 区画から `network_status_show` 画面用に配線される effect ドライバ。
/// wasm32 では同名の関数（`Applier` 版）を下に別に定義する。
#[cfg(not(target_arch = "wasm32"))]
pub fn network_status_show_effect(
    state: &NetworkStatusShowState,
    sender: &CompletionSender<NetworkStatusShowState>,
) {
    let mut last = LAST_READ
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    drive(
        state,
        sender,
        platform_network_status().as_ref(),
        Instant::now(),
        &mut last,
    );
}

/// Web の画面 effect（`fandhe-web-dom` の `mount_with_effect` へ effect として渡す）。マウントごとに 1 度だけ
/// `web.rs` がタイマーを張り、最初の値と変化だけが届く。画面の状態への反映だけをここで行う。
#[cfg(target_arch = "wasm32")]
pub fn network_status_show_effect(
    _state: &NetworkStatusShowState,
    applier: &fandhe_platform_web::Applier<NetworkStatusShowState>,
) {
    crate::web::register_release();
    let mount_id = applier.mount_id();
    let applier = applier.clone();
    crate::web::start_screen(mount_id, move |r| {
        let result = to_result(r);
        applier.apply(move |s| apply_read(s, result));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::UnsupportedNetworkStatus as Unsupported;
    use fandhe_core::screens::network_status_show::{NetworkView, connection_text};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: Duration) {}
    }

    fn sender_with_channel() -> (
        CompletionSender<NetworkStatusShowState>,
        std::sync::mpsc::Receiver<fandhe_runtime::Completion<NetworkStatusShowState>>,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        (CompletionSender::new(tx, Arc::new(NoopWaker)), rx)
    }

    struct Fake {
        result: Result<NetworkSnapshot, NetworkStatusError>,
        reads: AtomicUsize,
    }

    impl Fake {
        fn new(result: Result<NetworkSnapshot, NetworkStatusError>) -> Self {
            Self {
                result,
                reads: AtomicUsize::new(0),
            }
        }
    }

    impl NetworkStatus for Fake {
        fn read(&self) -> Result<NetworkSnapshot, NetworkStatusError> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            match &self.result {
                Ok(s) => Ok(*s),
                Err(NetworkStatusError::Unsupported(n)) => Err(NetworkStatusError::Unsupported(n)),
                Err(_) => Err(NetworkStatusError::Internal("x")),
            }
        }
    }

    fn wifi() -> NetworkSnapshot {
        NetworkSnapshot::Online {
            kind: ConnectionKind::Wifi,
            metered: Some(false),
        }
    }

    fn apply_all(
        rx: &std::sync::mpsc::Receiver<fandhe_runtime::Completion<NetworkStatusShowState>>,
        s: &mut NetworkStatusShowState,
    ) {
        while let Ok(c) = rx.try_recv() {
            c(s);
        }
    }

    #[test]
    fn skips_os_read_within_interval() {
        let (tx, rx) = sender_with_channel();
        let fake = Fake::new(Ok(wifi()));
        let state = NetworkStatusShowState::default();
        let t0 = Instant::now();
        let mut last = None;
        drive(&state, &tx, &fake, t0, &mut last);
        drive(
            &state,
            &tx,
            &fake,
            t0 + Duration::from_millis(500),
            &mut last,
        );
        assert_eq!(fake.reads.load(Ordering::SeqCst), 1);
        drive(&state, &tx, &fake, t0 + READ_INTERVAL, &mut last);
        assert_eq!(fake.reads.load(Ordering::SeqCst), 2);
        drop(rx);
    }

    #[test]
    fn same_value_is_not_sent_and_change_is() {
        let (tx, rx) = sender_with_channel();
        let fake = Fake::new(Ok(wifi()));
        let mut state = NetworkStatusShowState::default();
        let t0 = Instant::now();
        let mut last = None;
        drive(&state, &tx, &fake, t0, &mut last);
        apply_all(&rx, &mut state);
        assert!(connection_text(&state).contains("接続あり"));
        // 同値: 送信されない。
        drive(&state, &tx, &fake, t0 + READ_INTERVAL, &mut last);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn failures_never_become_online() {
        for r in [
            Err(NetworkStatusError::Unsupported("network_status")),
            Err(NetworkStatusError::Internal("x")),
        ] {
            let (tx, rx) = sender_with_channel();
            let fake = Fake::new(r);
            let mut state = NetworkStatusShowState::default();
            drive(&state, &tx, &fake, Instant::now(), &mut None);
            apply_all(&rx, &mut state);
            assert!(!connection_text(&state).contains("接続あり"));
            assert!(matches!(
                state.view,
                NetworkView::Unsupported | NetworkView::Failed(_)
            ));
        }
    }

    #[test]
    fn online_is_not_kept_after_failure() {
        let (tx, rx) = sender_with_channel();
        let mut state = NetworkStatusShowState::default();
        let t0 = Instant::now();
        let mut last = None;
        drive(&state, &tx, &Fake::new(Ok(wifi())), t0, &mut last);
        apply_all(&rx, &mut state);
        let failing = Fake::new(Err(NetworkStatusError::Internal("x")));
        drive(&state, &tx, &failing, t0 + READ_INTERVAL, &mut last);
        apply_all(&rx, &mut state);
        assert!(!matches!(state.view, NetworkView::Online { .. }));
    }

    /// Web の dispatch が `Unsupported` へ落ちないこと（#1456。`#[fandhe::main]` の Web が未対応になった）。
    /// wasm32 のテストは CI で走らないため、分岐の存在を本ファイルの source で確かめる。
    #[test]
    fn wasm32_dispatch_returns_web_impl() {
        let src = include_str!("driver.rs");
        // この行自体に一致しないよう、探す文字列を分けて書く。
        let needle = concat!("Arc::new(crate::web::", "WebNetworkStatus)");
        let at = src.find(needle).expect("wasm32 の dispatch が無い");
        let (_, cfg) = src[..at].rsplit_once("#[cfg(").expect("cfg が無い");
        assert!(cfg.starts_with("target_arch = \"wasm32\")]"), "{cfg}");
    }

    #[test]
    fn unsupported_impl_reports_unsupported() {
        let (tx, rx) = sender_with_channel();
        let mut state = NetworkStatusShowState::default();
        drive(&state, &tx, &Unsupported, Instant::now(), &mut None);
        apply_all(&rx, &mut state);
        assert_eq!(state.view, NetworkView::Unsupported);
    }
}
