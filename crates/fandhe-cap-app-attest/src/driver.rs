//! Phase 11（親 #132）型サンプル「端末・アプリの真正性証明」（Issue #677）の effect ドライバ。
//! `fandhe_core::screens::app_attest_show`（端末依存ゼロ）の要求を観測し、ワーカースレッドで
//! `crate::contract::AppAttest` を呼んで `CompletionSender` 経由で結果を返す
//! （`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から `fn(&S, &CompletionSender<S>)` として
//! 呼ばれる契約、`app::EffectFn` 参照）。契約（結果の種類・期限・守る範囲）の SSOT は
//! `crate::contract`。
//!
//! # OS 別の分担（dispatch は #677 で最終形。後続の子は自分の OS のモジュールだけを埋める）
//!
//! - Android: `android`（#678。`AndroidKeyStore` の Key Attestation）
//! - iOS: 有料の開発者登録が切れているため deferred（対応表で管理。再開時は別 issue で分岐を足す）
//! - macOS・Windows・Linux・Web: 対応する公式 API が無い（no）ため `UnsupportedAppAttest` 固定
//!   （ダミーの成功実装へは倒さない）
//!
//! # 期限（契約表 3）
//!
//! 期限は本ドライバだけが持つ。起点は要求を観測した時の `Instant`（単調時計）。毎フレーム、
//! 処理中で結果が未着のとき `elapsed >= deadline` なら `Timeout` を確定してスロットを空にし、
//! まだなら `poll_and_finish` の再描画予約（`POLL_INTERVAL`）で次の判定に回る。要求の追跡は
//! `request_slot::RequestSlot`（pull 型）。確定後にワーカーが返す結果は画面側の世代・状態照合
//! （`finish_attest`）で捨てられる。ワーカー自身も期限超過を `Timeout` にし、期限後に届いた成功を
//! 成功として扱わない。
//!
//! # 秘密値（契約表 8）
//!
//! スロットに置くのは件数と合計バイト数だけで、challenge・証明データ本体は保持せずその場で捨てる。
//! 内部識別子や OS の文言は画面にもログにも出さない。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::contract::{
    ATTEST_DEADLINE, AppAttest, CHALLENGE_LEN, EMPTY, KEYSTORE, TIMEOUT, TOO_LARGE, check_result,
    validate_challenge,
};
use crate::error::AppAttestError;
use fandhe_core::screens::app_attest_show::{
    AppAttestState, AttestFailure, AttestPhase, finish_attest, mark_running, take_request,
};

use fandhe_runtime::CompletionSender;
use fandhe_runtime::request_slot::{POLL_INTERVAL, RequestSlot, poll_and_finish};

const FAILED_MESSAGE: &str = "証明データを取得できませんでした";

/// 取得結果の要約（件数・合計バイト数）。証明データ本体は持たない。
type Summary = (usize, usize);

/// 現在のプラットフォームに応じた `AppAttest` 実装を返す（dispatch の最終形）。
pub fn platform_app_attest() -> Arc<dyn AppAttest> {
    register_teardown();
    #[cfg(target_os = "android")]
    {
        crate::android::implementation()
    }
    #[cfg(not(target_os = "android"))]
    {
        Arc::new(crate::contract::UnsupportedAppAttest)
    }
}

/// ドライバの可変状態。要求の追跡（二重発送防止・完了照合・再生成時の破棄）は
/// [`RequestSlot`] に任せ、ここは期限の起点だけを持つ。テストが並列で干渉しないよう static から
/// 切り出して引数で渡す（`poll_and_finish` が `'static` を要るためスロットは leak）。
struct Session {
    slot: &'static RequestSlot<Result<Summary, AttestFailure>>,
    /// 進行中の要求を観測した時刻（単調時計）。
    started: Mutex<Option<Instant>>,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            slot: Box::leak(Box::new(RequestSlot::new())),
            started: Mutex::new(None),
        }
    }
}

impl Session {
    /// 保留中の要求と期限の起点を捨てる（[`reset_pending_tracking`] の本体）。
    fn reset(&self) {
        self.slot.reset();
        *self.started.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

static SESSION: std::sync::OnceLock<Session> = std::sync::OnceLock::new();

/// Activity 再生成時（`android_main` の再実行）と画面（`ProxyApp`）の破棄（`on_screen_drop`、#1741）に、保留中の要求を破棄する。
/// 画面状態は `default()`（世代 0）に戻るため、保留が残ると次の取得が発送されず飲み込まれる。
/// 古いワーカーの結果は照合で捨てられる。走っている OS 呼び出しは止めず走り切らせる。
pub fn reset_pending_tracking() {
    if let Some(s) = SESSION.get() {
        s.reset();
    }
}

/// `AppAttestError` を画面の失敗種別へ写す。内部識別子・OS コード・OS の文言は画面にもログにも出さず、
/// 上記以外は固定文言にする（security.md A09）。
pub(crate) fn to_failure(e: AppAttestError) -> AttestFailure {
    match e {
        AppAttestError::Unsupported => AttestFailure::Unsupported,
        AppAttestError::InvalidInput => AttestFailure::InvalidInput,
        AppAttestError::Internal(KEYSTORE) => AttestFailure::KeystoreFailed,
        AppAttestError::Internal(EMPTY) => AttestFailure::Empty,
        AppAttestError::Internal(TOO_LARGE) => AttestFailure::TooLarge,
        AppAttestError::Internal(TIMEOUT) => AttestFailure::Timeout,
        _ => AttestFailure::Failed(FAILED_MESSAGE.to_string()),
    }
}

/// ワーカーの本体: challenge 生成 → 検査 → 取得 → 期限・結果の照合。
fn run_worker(
    imp: &dyn AppAttest,
    started: Instant,
    deadline: Duration,
) -> Result<Summary, AttestFailure> {
    let mut buf = [0u8; CHALLENGE_LEN];
    imp.fill_random(&mut buf).map_err(to_failure)?;
    let challenge = validate_challenge(&buf).map_err(to_failure)?;
    let result = imp.attest(&challenge, deadline.saturating_sub(started.elapsed()));
    // 期限後に届いた結果は成功にしない。
    if started.elapsed() > deadline {
        return Err(AttestFailure::Timeout);
    }
    let a = check_result(result.map_err(to_failure)?).map_err(to_failure)?;
    // 証明データ本体はここで捨て、件数とサイズだけを返す。
    Ok((a.count(), a.total_bytes()))
}

/// 1 フレームぶんの処理。要求の発送・期限判定・完了の画面反映を行う。
fn drive(
    state: &AppAttestState,
    sender: &CompletionSender<AppAttestState>,
    imp: &Arc<dyn AppAttest>,
    session: &Session,
    deadline: Duration,
) {
    let slot = session.slot;
    if take_request(state).is_some() {
        // 保留ありは発送済み（`mark_running` の適用待ち）。二重に発送しない。
        if slot.snapshot().is_some() {
            return;
        }
        let request_id = slot.begin();
        let started = Instant::now();
        *session.started.lock().unwrap_or_else(|e| e.into_inner()) = Some(started);
        let _ = sender.send(Box::new(mark_running));
        sender.request_repaint_after(POLL_INTERVAL);

        let worker_imp = imp.clone();
        let spawned = std::thread::Builder::new()
            .name("app-attest".into())
            .spawn(move || {
                let result = run_worker(&*worker_imp, started, deadline);
                slot.deliver(request_id, result);
            });
        if spawned.is_err() {
            slot.deliver(
                request_id,
                Err(AttestFailure::Failed(FAILED_MESSAGE.to_string())),
            );
        }
        return;
    }
    if state.phase != AttestPhase::Running {
        return;
    }
    let generation = state.generation;
    // 期限判定: 単調時計。確定後に届く結果は照合で捨てられる。
    let started = *session.started.lock().unwrap_or_else(|e| e.into_inner());
    if let (Some(started), Some((request_id, None))) = (started, slot.snapshot()) {
        // 判定と除去を原子的に行う。false は deliver が先に着地済み（成功を消さず後続に任せる）。
        if started.elapsed() >= deadline && slot.clear_if_pending(request_id) {
            let _ = sender.send(Box::new(move |s: &mut AppAttestState| {
                finish_attest(s, generation, Err(AttestFailure::Timeout));
            }));
            return;
        }
    }
    poll_and_finish(
        slot,
        sender,
        |_| {},
        move |s: &mut AppAttestState, result| {
            finish_attest(s, generation, result);
            true
        },
    );
}

/// `registry.rs` の `effect` 区画から `app_attest_show` 画面用に配線される effect ドライバ。
pub fn app_attest_show_effect(state: &AppAttestState, sender: &CompletionSender<AppAttestState>) {
    register_teardown();
    static IMPL: std::sync::OnceLock<Arc<dyn AppAttest>> = std::sync::OnceLock::new();
    let imp = IMPL.get_or_init(platform_app_attest);
    drive(
        state,
        sender,
        imp,
        SESSION.get_or_init(Session::default),
        ATTEST_DEADLINE,
    );
}

/// 画面の破棄と Android の再生成時の破棄を登録表（`fandhe_runtime::teardown`）へ登録する（Issue #1453・#1741）。
/// 公開の入口・effect・公開型のメソッドの先頭で呼ぶ。初めて使われたときに登録され、2 回目以降は何もしない。
pub(crate) fn register_teardown() {
    let t = fandhe_runtime::teardown::Teardown::new("app-attest")
        .on_screen_drop(crate::reset_pending_tracking);
    #[cfg(target_os = "android")]
    let t = t.on_android_recreate(crate::reset_pending_tracking);
    fandhe_runtime::teardown::register(t);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    use crate::contract::{Attestation, Challenge, UnsupportedAppAttest};
    use fandhe_core::screens::app_attest_show::request_attest;
    use std::sync::mpsc;

    type Rx = mpsc::Receiver<fandhe_runtime::Completion<AppAttestState>>;

    fn channel() -> (CompletionSender<AppAttestState>, Rx) {
        let (tx, rx) = mpsc::channel();
        (
            fandhe_runtime::CompletionSender::new(tx, std::sync::Arc::new(NoopWaker)),
            rx,
        )
    }

    type AttestResult = fn() -> Result<Attestation, AppAttestError>;

    /// 指定の結果を返し、`sleep` だけ待つフェイク。`fill_random` は固定の印の値で埋め、
    /// `attest` が受け取った challenge を記録する。
    struct Fake {
        result: AttestResult,
        random: fn() -> Result<(), AppAttestError>,
        sleep: Duration,
        seen: Mutex<Vec<Vec<u8>>>,
    }
    impl AppAttest for Fake {
        fn fill_random(&self, buf: &mut [u8]) -> Result<(), AppAttestError> {
            (self.random)()?;
            buf.fill(0x5A);
            Ok(())
        }
        fn attest(&self, c: &Challenge, _: Duration) -> Result<Attestation, AppAttestError> {
            self.seen.lock().unwrap().push(c.as_bytes().to_vec());
            std::thread::sleep(self.sleep);
            (self.result)()
        }
    }

    fn chain() -> Result<Attestation, AppAttestError> {
        Ok(Attestation {
            certs: vec![vec![1; 700], vec![2; 500]],
        })
    }

    fn fake_with(result: AttestResult, sleep: Duration) -> Arc<Fake> {
        Arc::new(Fake {
            result,
            random: || Ok(()),
            sleep,
            seen: Mutex::new(Vec::new()),
        })
    }

    fn fake(result: AttestResult) -> Arc<dyn AppAttest> {
        fake_with(result, Duration::ZERO)
    }

    /// フレームを回して届いた完了を適用する。`Running` を抜けるか 5 秒で打ち切る。
    fn pump(
        state: &mut AppAttestState,
        sender: &CompletionSender<AppAttestState>,
        rx: &Rx,
        imp: &Arc<dyn AppAttest>,
        session: &Session,
        deadline: Duration,
    ) {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            drive(state, sender, imp, session, deadline);
            while let Ok(c) = rx.try_recv() {
                c(state);
            }
            if !matches!(state.phase, AttestPhase::Requested | AttestPhase::Running)
                || Instant::now() > end
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// 要求を立ててフレームを回し、完了まで適用した状態を返す。
    fn run(imp: Arc<dyn AppAttest>) -> AppAttestState {
        let (sender, rx) = channel();
        let session = Session::default();
        let mut state = AppAttestState::default();
        request_attest(&mut state);
        pump(
            &mut state,
            &sender,
            &rx,
            &imp,
            &session,
            Duration::from_secs(30),
        );
        state
    }

    fn failed(s: &AppAttestState) -> &AttestFailure {
        match &s.phase {
            AttestPhase::Failed(f) => f,
            p => panic!("失敗のはず: {p:?}"),
        }
    }

    #[test]
    fn no_request_does_nothing() {
        let (sender, rx) = channel();
        let imp = fake(chain);
        drive(
            &AppAttestState::default(),
            &sender,
            &imp,
            &Session::default(),
            Duration::from_secs(1),
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn success_shows_count_and_bytes() {
        let s = run(fake(chain));
        assert_eq!(
            s.phase,
            AttestPhase::Done {
                count: 2,
                total_bytes: 1200
            }
        );
    }

    #[test]
    fn challenge_comes_from_fill_random_with_expected_length() {
        let f = fake_with(chain, Duration::ZERO);
        let imp: Arc<dyn AppAttest> = f.clone();
        let (sender, rx) = channel();
        let mut state = AppAttestState::default();
        request_attest(&mut state);
        pump(
            &mut state,
            &sender,
            &rx,
            &imp,
            &Session::default(),
            Duration::from_secs(30),
        );
        assert_eq!(*f.seen.lock().unwrap(), vec![vec![0x5A; CHALLENGE_LEN]]);
    }

    #[test]
    fn fill_random_failure_is_failure_not_success() {
        let imp: Arc<dyn AppAttest> = Arc::new(Fake {
            result: chain,
            random: || Err(AppAttestError::Internal("app_attest")),
            sleep: Duration::ZERO,
            seen: Mutex::new(Vec::new()),
        });
        let s = run(imp);
        assert_eq!(failed(&s), &AttestFailure::Failed(FAILED_MESSAGE.into()));
    }

    #[test]
    fn errors_map_to_failures() {
        let cases: [(AttestResult, AttestFailure); 8] = [
            (
                || Err(AppAttestError::Unsupported),
                AttestFailure::Unsupported,
            ),
            (
                || Err(AppAttestError::InvalidInput),
                AttestFailure::InvalidInput,
            ),
            (
                || Err(AppAttestError::Internal(KEYSTORE)),
                AttestFailure::KeystoreFailed,
            ),
            (
                || Err(AppAttestError::Internal(EMPTY)),
                AttestFailure::Empty,
            ),
            (
                || Err(AppAttestError::Internal(TOO_LARGE)),
                AttestFailure::TooLarge,
            ),
            (
                || Err(AppAttestError::Internal(TIMEOUT)),
                AttestFailure::Timeout,
            ),
            (
                || Err(AppAttestError::PermissionDenied),
                AttestFailure::Failed(FAILED_MESSAGE.into()),
            ),
            (
                || Err(AppAttestError::Internal("app_attest")),
                AttestFailure::Failed(FAILED_MESSAGE.into()),
            ),
        ];
        for (f, expect) in cases {
            let s = run(fake(f));
            assert_eq!(failed(&s), &expect);
        }
    }

    #[test]
    fn empty_or_oversized_chain_is_not_success() {
        let cases: [(AttestResult, AttestFailure); 3] = [
            (|| Ok(Attestation { certs: vec![] }), AttestFailure::Empty),
            (
                || {
                    Ok(Attestation {
                        certs: vec![vec![1], vec![]],
                    })
                },
                AttestFailure::Empty,
            ),
            (
                || {
                    Ok(Attestation {
                        certs: vec![vec![1; 70_000]],
                    })
                },
                AttestFailure::TooLarge,
            ),
        ];
        for (f, expect) in cases {
            let s = run(fake(f));
            assert_eq!(failed(&s), &expect);
        }
    }

    #[test]
    fn internal_ids_and_cert_bytes_never_reach_screen_text() {
        let s = run(fake(|| Err(AppAttestError::Internal("app_attest"))));
        let text = fandhe_core::screens::app_attest_show::error_text(&s);
        assert!(
            !text.contains("secret") && !text.contains("app_attest"),
            "{text}"
        );
        let s = run(fake(chain));
        let text = fandhe_core::screens::app_attest_show::result_text(&s);
        assert!(!text.contains("[1") && !text.contains("0x"), "{text}");
    }

    #[test]
    fn worker_past_deadline_is_timeout() {
        let imp: Arc<dyn AppAttest> = fake_with(chain, Duration::from_millis(60));
        let (sender, rx) = channel();
        let mut state = AppAttestState::default();
        request_attest(&mut state);
        pump(
            &mut state,
            &sender,
            &rx,
            &imp,
            &Session::default(),
            Duration::from_millis(20),
        );
        assert_eq!(failed(&state), &AttestFailure::Timeout);
    }

    #[test]
    fn frame_deadline_times_out_and_late_worker_result_is_ignored() {
        let imp: Arc<dyn AppAttest> = fake_with(chain, Duration::from_millis(300));
        let (sender, rx) = channel();
        let session = Session::default();
        let mut state = AppAttestState::default();
        request_attest(&mut state);
        let deadline = Duration::from_millis(30);
        pump(&mut state, &sender, &rx, &imp, &session, deadline);
        assert_eq!(failed(&state), &AttestFailure::Timeout);
        // 遅れて届いたワーカーの結果は無視される（スロットは空・追加の完了なし）
        std::thread::sleep(Duration::from_millis(350));
        drive(&state, &sender, &imp, &session, deadline);
        assert!(rx.try_recv().is_err());
        assert_eq!(failed(&state), &AttestFailure::Timeout);
    }

    #[test]
    fn stale_generation_completion_is_ignored() {
        let mut state = AppAttestState::default();
        request_attest(&mut state);
        mark_running(&mut state);
        finish_attest(&mut state, 99, Ok((1, 1)));
        assert_eq!(state.phase, AttestPhase::Running);
    }

    #[test]
    fn double_drive_before_mark_applied_runs_once() {
        let (sender, rx) = channel();
        let imp = fake(chain);
        let session = Session::default();
        let mut state = AppAttestState::default();
        request_attest(&mut state);
        drive(&state, &sender, &imp, &session, Duration::from_secs(30));
        drive(&state, &sender, &imp, &session, Duration::from_secs(30));
        // mark_running 1 件のみ（2 回目は発送されない）
        let mut n = 0;
        while rx.try_recv().is_ok() {
            n += 1;
        }
        assert_eq!(n, 1);
    }

    /// 登録表の画面破棄（描画層が `ProxyApp` の `Drop` から回す）が [`SESSION`] の発送の守り（slot）を空ける（#1741）。
    /// OS 実装は呼ばない。[`SESSION`] を触るのはこの試験だけ。
    #[test]
    fn screen_drop_is_registered() {
        register_teardown();
        SESSION.get_or_init(Session::default).slot.begin();
        fandhe_runtime::teardown::run_screen_drop();
        assert!(SESSION.get().unwrap().slot.snapshot().is_none());
    }

    /// 処理中に一覧へ戻り（`ProxyApp` の破棄）、結果が届いた後に同じ画面を開き直すと、最初の「取得」から動く（#1741）。
    /// 追跡が残ると、取り出す画面の無い結果が slot に残り、開き直した画面の要求は `Requested` のまま発送されない。
    #[test]
    fn screen_drop_reopens_from_first_request() {
        let (sender, _old) = channel();
        let imp = fake(chain);
        let session = Session::default();
        let mut state = AppAttestState::default();
        request_attest(&mut state);
        drive(&state, &sender, &imp, &session, Duration::from_secs(30));
        let end = Instant::now() + Duration::from_secs(5);
        while !matches!(session.slot.snapshot(), Some((_, Some(_)))) {
            assert!(Instant::now() < end, "結果が届く");
            std::thread::yield_now();
        }
        session.reset();

        let (sender, rx) = channel();
        let mut state = AppAttestState::default();
        request_attest(&mut state);
        pump(
            &mut state,
            &sender,
            &rx,
            &imp,
            &session,
            Duration::from_secs(30),
        );
        assert_eq!(
            state.phase,
            AttestPhase::Done {
                count: 2,
                total_bytes: 1200
            }
        );
    }

    #[test]
    fn reset_lets_a_fresh_screen_dispatch_again() {
        let (sender, rx) = channel();
        let imp = fake(chain);
        let session = Session::default();
        session.slot.begin();
        let mut state = AppAttestState::default();
        request_attest(&mut state);
        drive(&state, &sender, &imp, &session, Duration::from_secs(30));
        assert!(rx.try_recv().is_err(), "記録が残ると飲み込まれる");
        session.slot.reset();
        drive(&state, &sender, &imp, &session, Duration::from_secs(30));
        assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok());
    }

    #[test]
    fn unsupported_impl_is_unsupported() {
        let s = run(Arc::new(UnsupportedAppAttest));
        assert_eq!(failed(&s), &AttestFailure::Unsupported);
    }

    #[test]
    fn fallback_platform_is_unsupported_off_android() {
        #[cfg(not(target_os = "android"))]
        {
            let imp = platform_app_attest();
            let c = validate_challenge(&[1; CHALLENGE_LEN]).unwrap();
            assert!(matches!(
                imp.attest(&c, Duration::ZERO),
                Err(AppAttestError::Unsupported)
            ));
        }
    }
}
