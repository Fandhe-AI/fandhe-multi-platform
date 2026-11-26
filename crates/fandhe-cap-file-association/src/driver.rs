//! Phase 11 の拡充ループ（親 #102、Issue #416）型サンプル「ファイルの関連付け」の
//! effect ドライバ。`fandhe_core::screens::file_association_show`（端末依存ゼロ）へ、
//! `crate::contract::FileAssociation` が持つ受信状態を注入する
//! （`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から `fn(&S, &CompletionSender<S>)` として
//! 呼ばれる契約、url-scheme の driver と同型）。
//!
//! # pull 型のポーリング
//!
//! ファイルは OS から任意のタイミングで push されるが、画面へは本ドライバが
//! [`POLL_INTERVAL`] ごとに受け口（`FileInbox`）を読んで届ける。`seq` が前回と同じなら
//! 送信を省くが、その分岐でも次回のポーリングは必ず予約する
//! （`device-bridge-contracts.md`「4. ポーリング・再描画」）。非対応 OS は結果が
//! 変わらないため 1 回だけ送り、再描画は予約しない。
//!
//! # 実装のある OS
//!
//! [`platform_file_association`] が全 OS の最終形。macOS・iOS は `apple`（Issue #416・#417）、Windows は
//! `windows`、Android は `android` のスタブ（`Unsupported`）、Web は `web`（`launchQueue`、#1519 で `fandhe-web-dom` から移した）が返る。
//! DOM 出力の画面は同名の wasm32 版 `file_association_show_effect`（`fandhe_platform_web::Applier` を受け取る）が動かし、
//! 本ファイルのネイティブ版の effect は wasm32 では外す（`contract` の「Web（wasm32）」）。
//!
//! # 登録・解除（Windows のみ）
//!
//! url-scheme と同じ形。`take_request` で観測したら先に `mark_in_flight` を送って二重発行を
//! 防ぎ、別スレッドで OS を呼んで `finish_action` を送る。

#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(any(
    not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "android",
        target_os = "windows",
        target_arch = "wasm32"
    )),
    all(test, not(target_arch = "wasm32"))
))]
use crate::contract::UnsupportedFileAssociation;
use crate::contract::{FileAssociation, OpenFailure, OpenedFile};
#[cfg(not(target_arch = "wasm32"))]
use crate::error::FileAssociationError;
#[cfg(any(target_os = "windows", all(test, not(target_arch = "wasm32"))))]
use fandhe_core::screens::file_association_show::{
    Action, ActionFailure, ActionOutcome, finish_action, mark_in_flight, set_registrable,
    take_request,
};
use fandhe_core::screens::file_association_show::{
    FileAssociationShowState, LatestFile, OpenFailureKind, apply_snapshot, apply_unsupported,
};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// 受け口を読み直す間隔。
#[cfg(not(target_arch = "wasm32"))]
const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// 現在の OS の実装。振り分けは全 OS の最終形で、後続の子 issue は触らない。
pub fn platform_file_association() -> &'static dyn FileAssociation {
    #[cfg(target_os = "macos")]
    {
        &crate::apple::AppleFileAssociation
    }
    #[cfg(target_os = "ios")]
    {
        crate::ios::implementation()
    }
    #[cfg(target_os = "android")]
    {
        crate::android::implementation()
    }
    #[cfg(target_os = "windows")]
    {
        crate::windows::implementation()
    }
    #[cfg(target_arch = "wasm32")]
    {
        &crate::web::WebFileAssociation
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "android",
        target_os = "windows",
        target_arch = "wasm32"
    )))]
    {
        &UnsupportedFileAssociation
    }
}

/// 登録・解除のドライブ 1 回分。登録が要る OS と画面へ知らせ（一度だけ）、未発送の要求があれば
/// 別スレッドで処理する。
#[cfg(any(target_os = "windows", all(test, not(target_arch = "wasm32"))))]
fn drive_registration(
    state: &FileAssociationShowState,
    sender: &CompletionSender<FileAssociationShowState>,
    reg: &'static crate::windows::Registrar,
) {
    if !state.registrable() {
        let _ = sender.send(Box::new(set_registrable));
    }
    let Some(request) = take_request(state) else {
        return;
    };
    // 起動済みマーキング（二重起動防止、`background_task::drive_request` と同型）。
    let _ = sender.send(Box::new(mark_in_flight));
    let sender = sender.clone();
    std::thread::spawn(move || {
        let result = match request.action {
            Action::Register => (reg.register)(),
            Action::Unregister => (reg.unregister)(),
        }
        .map(|()| ActionOutcome::Done)
        .map_err(|e| ActionFailure::Failed(format!("失敗しました: {e}")));
        let _ = sender.send(Box::new(move |s: &mut FileAssociationShowState| {
            finish_action(s, request.generation, request.action, result);
        }));
    });
}

fn failure_kind(f: OpenFailure) -> OpenFailureKind {
    match f {
        OpenFailure::TooLarge => OpenFailureKind::TooLarge,
        OpenFailure::Unreadable => OpenFailureKind::Unreadable,
        OpenFailure::Folder => OpenFailureKind::Folder,
    }
}

/// スナップショットの最新結果を画面の形へ写す（core は device に依存しないため、ここで橋渡しする）。
fn latest_file(r: Result<OpenedFile, OpenFailure>) -> LatestFile {
    match r {
        Ok(f) => Ok((f.name, f.size, f.head, f.received_at_unix_ms)),
        Err(e) => Err(failure_kind(e)),
    }
}

/// 受け口を 1 回読み、変化があれば画面へ送る。
#[cfg(not(target_arch = "wasm32"))]
fn drive(
    state: &FileAssociationShowState,
    sender: &CompletionSender<FileAssociationShowState>,
    fa: &dyn FileAssociation,
) {
    match fa.snapshot() {
        Ok(snap) => {
            if state.seq() != Some(snap.seq) {
                let latest = snap.latest.map(latest_file);
                // 受信側（ProxyApp）がドロップ済みの送信失敗は無視してよい
                // （coding-rust.md: panic を API 契約にしない）。
                let _ = sender.send(Box::new(move |s: &mut FileAssociationShowState| {
                    apply_snapshot(s, snap.seq, latest, snap.rejected);
                }));
            }
            sender.request_repaint_after(POLL_INTERVAL);
        }
        Err(FileAssociationError::Unsupported) => {
            if !state.is_unsupported() {
                let _ = sender.send(Box::new(apply_unsupported));
            }
        }
        // 受け口の読み取りが他の理由で失敗する実装は現時点に無い。来た場合は成功を
        // 装わず、状態を変えずに次回へ回す。
        Err(_) => sender.request_repaint_after(POLL_INTERVAL),
    }
}

/// `registry.rs` の `effect` 区画から `file_association_show` 画面用に配線される effect ドライバ。
#[cfg(not(target_arch = "wasm32"))]
pub fn file_association_show_effect(
    state: &FileAssociationShowState,
    sender: &CompletionSender<FileAssociationShowState>,
) {
    #[cfg(target_os = "windows")]
    if let Some(reg) = crate::windows::registrar() {
        drive_registration(state, sender, reg);
    }
    drive(state, sender, platform_file_association());
}

/// DOM 出力の画面（wasm32）の effect。`fandhe-web-dom` の demo が `mount_with_effect` へ渡す（#1519 で `fandhe-web-dom` から移した。
/// 挙動は移す前と同じ）。マウントごとに 1 回だけ通知先を登録し、以後は受信のたびに `crate::web` から流れてくる。
/// `shutdown` を持たないので `register_teardown()` は使わない（通知先は `on_mount_release` で外れる）。
#[cfg(target_arch = "wasm32")]
pub fn file_association_show_effect(
    _state: &FileAssociationShowState,
    applier: &fandhe_platform_web::Applier<FileAssociationShowState>,
) {
    use fandhe_core::screens::file_association_show::set_web_hint;
    fn push(a: &fandhe_platform_web::Applier<FileAssociationShowState>, hint: bool) {
        let Ok(snap) = platform_file_association().snapshot() else {
            return;
        };
        a.apply(move |s| {
            if hint {
                set_web_hint(s);
            }
            apply_snapshot(s, snap.seq, snap.latest.map(latest_file), snap.rejected);
        });
    }
    let watcher = applier.clone();
    match crate::web::watch(applier.mount_id(), move || push(&watcher, false)) {
        None => {}
        Some(true) => push(applier, true),
        // 非対応は 1 回だけ送る。再描画のループを作らない。
        Some(false) => applier.apply(apply_unsupported),
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::contract::{FileInbox, FileSnapshot};

    struct InboxBacked(FileInbox);
    impl FileAssociation for InboxBacked {
        fn snapshot(&self) -> Result<FileSnapshot, FileAssociationError> {
            Ok(self.0.snapshot())
        }
    }

    fn sender_with_channel() -> (
        CompletionSender<FileAssociationShowState>,
        std::sync::mpsc::Receiver<fandhe_runtime::Completion<FileAssociationShowState>>,
    ) {
        use fandhe_runtime::RepaintWaker;
        struct NoopWaker;
        impl RepaintWaker for NoopWaker {
            fn wake(&self) {}
            fn wake_after(&self, _delay: std::time::Duration) {}
        }
        let (tx, rx) = std::sync::mpsc::channel();
        (
            CompletionSender::new(tx, std::sync::Arc::new(NoopWaker)),
            rx,
        )
    }

    #[test]
    fn sends_on_first_read_and_when_seq_changes_only() {
        let fa = InboxBacked(FileInbox::new());
        let (sender, rx) = sender_with_channel();
        let mut state = FileAssociationShowState::default();

        drive(&state, &sender, &fa);
        rx.recv().expect("初回は送る")(&mut state);
        assert_eq!(state.seq(), Some(0));

        drive(&state, &sender, &fa);
        assert!(rx.try_recv().is_err());

        // 拒否も seq を進めるので送る。
        fa.0.reject();
        drive(&state, &sender, &fa);
        rx.recv().expect("seq が変われば送る")(&mut state);
        assert_eq!(state.seq(), Some(1));
    }

    static REGISTER_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    static FAKE: crate::windows::Registrar = crate::windows::Registrar {
        register: || {
            REGISTER_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        },
        unregister: || Err(FileAssociationError::PermissionDenied),
    };

    #[test]
    fn registration_runs_once_per_request_and_reports_failure() {
        use fandhe_core::screens::file_association_show as show;
        let (sender, rx) = sender_with_channel();
        let mut state = FileAssociationShowState::default();

        drive_registration(&state, &sender, &FAKE);
        rx.recv().expect("registrable")(&mut state);
        assert!(state.registrable());
        assert!(rx.try_recv().is_err());

        show::register(&mut state);
        drive_registration(&state, &sender, &FAKE);
        rx.recv().expect("起動済みマーク")(&mut state);
        rx.recv().expect("完了")(&mut state);
        assert_eq!(REGISTER_CALLS.load(std::sync::atomic::Ordering::SeqCst), 1);
        drive_registration(&state, &sender, &FAKE);
        assert!(rx.try_recv().is_err());
        assert_eq!(show::registration_text(&state), "登録しました");

        // 権限拒否は失敗文言で届き、成功文言は出ない。
        show::unregister(&mut state);
        drive_registration(&state, &sender, &FAKE);
        rx.recv().expect("起動済みマーク")(&mut state);
        rx.recv().expect("完了")(&mut state);
        assert!(show::error_text(&state).starts_with("失敗しました"));
        assert_eq!(show::registration_text(&state), "");
    }

    /// 移す前の `fandhe-web-dom` の写像（#1519 で driver の `latest_file` にまとめた）を固める。
    #[test]
    fn latest_file_mapping() {
        assert_eq!(
            failure_kind(OpenFailure::TooLarge),
            OpenFailureKind::TooLarge
        );
        assert_eq!(
            failure_kind(OpenFailure::Unreadable),
            OpenFailureKind::Unreadable
        );
        assert_eq!(failure_kind(OpenFailure::Folder), OpenFailureKind::Folder);
        let ok = OpenedFile {
            name: "a.txt".into(),
            size: 3,
            head: vec![1],
            received_at_unix_ms: 9,
        };
        assert_eq!(latest_file(Ok(ok)), Ok(("a.txt".into(), 3, vec![1], 9)));
        assert_eq!(
            latest_file(Err(OpenFailure::Folder)),
            Err(OpenFailureKind::Folder)
        );
    }

    #[test]
    fn unsupported_is_sent_once() {
        let (sender, rx) = sender_with_channel();
        let mut state = FileAssociationShowState::default();

        drive(&state, &sender, &UnsupportedFileAssociation);
        rx.recv().expect("1 回送る")(&mut state);
        assert!(state.is_unsupported());

        drive(&state, &sender, &UnsupportedFileAssociation);
        assert!(rx.try_recv().is_err());
    }
}
