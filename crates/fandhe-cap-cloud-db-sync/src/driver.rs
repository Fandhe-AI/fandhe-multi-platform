//! 型サンプル「iCloud データベース同期」の effect ドライバ。
//! `fandhe_core::screens::cloud_db_sync_note` の要求を観測し、ワーカースレッドで `crate::contract::CloudDb` を
//! 呼んで `CompletionSender` 経由で結果を返す（`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から
//! `fn(&S, &CompletionSender<S>)` として呼ばれる契約）。契約の SSOT は `crate::contract`。
//!
//! iOS は `crate::ios`、ほかの OS は `UnsupportedCloudDb` を返す（ダミーの成功実装へは倒さない）。
//! 完了は世代照合つきで画面状態へ入れる（古い世代は捨てられる）。

use std::sync::Arc;

use crate::contract::{AccountIssue, CloudDb, CloudDbError, OP_TIMEOUT, validate_text};
use fandhe_core::screens::cloud_db_sync_note::{
    CloudDbNoteState, Failure, Op, Outcome, finish, mark_running, take_request,
};

use fandhe_runtime::CompletionSender;

/// 現在のプラットフォームに応じた `CloudDb` 実装を返す（プロセスで 1 個）。画面の状態型に依存しないため、
/// フレームワークの外のアプリも使える。
pub fn platform_cloud_db_sync() -> Arc<dyn CloudDb> {
    use std::sync::OnceLock;
    static INSTANCE: OnceLock<Arc<dyn CloudDb>> = OnceLock::new();
    INSTANCE
        .get_or_init(|| {
            #[cfg(target_os = "ios")]
            {
                crate::ios::implementation()
            }
            #[cfg(not(target_os = "ios"))]
            {
                Arc::new(crate::contract::UnsupportedCloudDb)
            }
        })
        .clone()
}

/// `CloudDbError` を画面の失敗種別へ写す。
fn to_failure(e: CloudDbError) -> Failure {
    match e {
        CloudDbError::Unsupported => Failure::Unsupported,
        CloudDbError::Account(AccountIssue::NoAccount) => Failure::NoAccount,
        CloudDbError::Account(AccountIssue::Restricted) => Failure::Restricted,
        CloudDbError::Account(AccountIssue::CouldNotDetermine) => Failure::CouldNotDetermine,
        CloudDbError::Account(AccountIssue::TemporarilyUnavailable) => {
            Failure::TemporarilyUnavailable
        }
        CloudDbError::InvalidInput => Failure::InvalidInput,
        CloudDbError::Conflict => Failure::Conflict,
        CloudDbError::Timeout => Failure::Timeout,
        CloudDbError::Failed => Failure::Failed,
    }
}

/// 操作 1 件を実行する。保存する文字列は OS へ渡す前に検査する。
fn run(db: &dyn CloudDb, op: Op) -> Result<Outcome, Failure> {
    match op {
        Op::Save(text) => {
            let text = validate_text(&text).map_err(to_failure)?;
            db.save_text(text, OP_TIMEOUT).map_err(to_failure)?;
            Ok(Outcome::Saved)
        }
        Op::Fetch => db
            .fetch_text(OP_TIMEOUT)
            .map(Outcome::Fetched)
            .map_err(to_failure),
    }
}

/// 要求 1 件を処理して完了を送る（テストから任意の実装を差し込めるよう切り出す）。
fn drive(
    state: &CloudDbNoteState,
    sender: &CompletionSender<CloudDbNoteState>,
    db: Arc<dyn CloudDb>,
) {
    let Some((generation, op)) = take_request(state) else {
        return;
    };
    // 次の再描画から `take_request` が `None` を返すようにし、二重に OS へ渡さない。
    let _ = sender.send(Box::new(mark_running));

    let worker_sender = sender.clone();
    let spawned = std::thread::Builder::new()
        .name("cloud-db-sync".to_string())
        .spawn(move || {
            let result = run(&*db, op);
            let _ = worker_sender.send(Box::new(move |s: &mut CloudDbNoteState| {
                finish(s, generation, result);
            }));
        });
    if spawned.is_err() {
        // スレッドを起こせなくても要求を残さない（ボタンが戻らなくなるため）。
        let _ = sender.send(Box::new(move |s: &mut CloudDbNoteState| {
            finish(s, generation, Err(Failure::Failed));
        }));
    }
}

/// `registry.rs` の `effect` 区画から `cloud_db_sync_note` 画面用に配線される effect ドライバ。
pub fn cloud_db_sync_note_effect(
    state: &CloudDbNoteState,
    sender: &CompletionSender<CloudDbNoteState>,
) {
    drive(state, sender, platform_cloud_db_sync());
}

#[cfg(test)]
mod tests {
    use super::*;
    use fandhe_core::screens::cloud_db_sync_note::{Phase, failure_text, fetch, save, set_input};
    use std::sync::Mutex;
    use std::time::Duration;

    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: Duration) {}
    }

    type Rx = std::sync::mpsc::Receiver<fandhe_runtime::Completion<CloudDbNoteState>>;

    fn channel() -> (CompletionSender<CloudDbNoteState>, Rx) {
        let (tx, rx) = std::sync::mpsc::channel();
        (CompletionSender::new(tx, Arc::new(NoopWaker)), rx)
    }

    /// 決めた結果を返し、受け取った呼び出しを記録するフェイク。
    struct Fake {
        save: Result<(), CloudDbError>,
        fetch: Result<Option<String>, CloudDbError>,
        calls: Mutex<Vec<String>>,
    }

    impl Fake {
        fn new(
            save: Result<(), CloudDbError>,
            fetch: Result<Option<String>, CloudDbError>,
        ) -> Arc<Self> {
            Arc::new(Self {
                save,
                fetch,
                calls: Mutex::new(Vec::new()),
            })
        }
    }

    impl CloudDb for Fake {
        fn save_text(&self, text: &str, _: Duration) -> Result<(), CloudDbError> {
            self.calls.lock().unwrap().push(format!("save:{text}"));
            self.save
        }
        fn fetch_text(&self, _: Duration) -> Result<Option<String>, CloudDbError> {
            self.calls.lock().unwrap().push("fetch".into());
            self.fetch.clone()
        }
    }

    /// 要求を立てて `drive` し、届いた完了（mark_running と結果）を適用した状態を返す。
    fn run_op(
        db: Arc<dyn CloudDb>,
        input: &str,
        op: fn(&mut CloudDbNoteState),
    ) -> CloudDbNoteState {
        let (sender, rx) = channel();
        let mut state = CloudDbNoteState::default();
        set_input(&mut state, input.into());
        op(&mut state);
        drive(&state, &sender, db);
        for _ in 0..2 {
            rx.recv_timeout(Duration::from_secs(5))
                .expect("mark_running と完了が届く")(&mut state);
        }
        state
    }

    #[test]
    fn no_request_does_nothing() {
        let (sender, rx) = channel();
        let fake = Fake::new(Ok(()), Ok(None));
        drive(&CloudDbNoteState::default(), &sender, fake.clone());
        assert!(rx.try_recv().is_err());
        assert!(fake.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn save_passes_trimmed_text_and_reports_saved() {
        let fake = Fake::new(Ok(()), Ok(None));
        let s = run_op(fake.clone(), "  メモ ", save);
        assert_eq!(*fake.calls.lock().unwrap(), vec!["save:メモ".to_string()]);
        assert_eq!(s.error, "");
        assert!(!s.status.is_empty());
    }

    #[test]
    fn oversized_text_is_rejected_before_os() {
        let fake = Fake::new(Ok(()), Ok(None));
        let long = "a".repeat(crate::contract::MAX_TEXT_BYTES + 1);
        let s = run_op(fake.clone(), &long, save);
        assert!(fake.calls.lock().unwrap().is_empty());
        assert_eq!(s.error, failure_text(Failure::InvalidInput));
    }

    #[test]
    fn fetch_distinguishes_value_and_missing_record() {
        let s = run_op(Fake::new(Ok(()), Ok(Some("値".into()))), "", fetch);
        assert!(s.status.ends_with("値"), "{}", s.status);
        let missing = run_op(Fake::new(Ok(()), Ok(None)), "", fetch);
        assert_ne!(missing.status, s.status);
        assert_eq!(missing.error, "");
    }

    #[test]
    fn every_error_maps_to_its_failure() {
        let cases = [
            (CloudDbError::Unsupported, Failure::Unsupported),
            (
                CloudDbError::Account(AccountIssue::NoAccount),
                Failure::NoAccount,
            ),
            (
                CloudDbError::Account(AccountIssue::Restricted),
                Failure::Restricted,
            ),
            (
                CloudDbError::Account(AccountIssue::CouldNotDetermine),
                Failure::CouldNotDetermine,
            ),
            (
                CloudDbError::Account(AccountIssue::TemporarilyUnavailable),
                Failure::TemporarilyUnavailable,
            ),
            (CloudDbError::InvalidInput, Failure::InvalidInput),
            (CloudDbError::Conflict, Failure::Conflict),
            (CloudDbError::Timeout, Failure::Timeout),
            (CloudDbError::Failed, Failure::Failed),
        ];
        for (e, f) in cases {
            let saved = run_op(Fake::new(Err(e), Ok(None)), "a", save);
            assert_eq!(saved.error, failure_text(f), "{e:?}");
            let fetched = run_op(Fake::new(Ok(()), Err(e)), "", fetch);
            assert_eq!(fetched.error, failure_text(f), "{e:?}");
            assert_eq!(fetched.status, "");
        }
    }

    #[test]
    fn second_drive_while_running_does_not_call_os_again() {
        let (sender, rx) = channel();
        let fake = Fake::new(Ok(()), Ok(None));
        let mut state = CloudDbNoteState::default();
        fetch(&mut state);
        drive(&state, &sender, fake.clone());
        rx.recv_timeout(Duration::from_secs(5))
            .expect("mark_running")(&mut state);
        drive(&state, &sender, fake.clone());
        rx.recv_timeout(Duration::from_secs(5)).expect("finish")(&mut state);
        assert_eq!(state.phase, Phase::Idle);
        assert_eq!(*fake.calls.lock().unwrap(), vec!["fetch".to_string()]);
    }

    #[test]
    fn fallback_platform_is_unsupported() {
        let db = platform_cloud_db_sync();
        assert_eq!(
            db.save_text("a", OP_TIMEOUT),
            Err(CloudDbError::Unsupported)
        );
        assert_eq!(db.fetch_text(OP_TIMEOUT), Err(CloudDbError::Unsupported));
    }
}
