//! 型サンプル「iCloud キー値同期」の effect ドライバ。
//! `fandhe_core::screens::cloud_kv_sync_edit` の要求を `take_request` で観測して OS を 1 回呼び、結果と
//! 届いた外部変更を `CompletionSender` で注入する（`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から
//! 呼ばれる）。外部変更の通知は `crate::ios` が再描画を起こし、次のフレームでここが取り出す。

use fandhe_core::screens::cloud_kv_sync_edit::{
    ChangeKind, ChangeView, CloudKvSyncEditState, Done, Failure, Op, SAMPLE_KEY, apply_change,
    finish, take_request,
};
use fandhe_runtime::CompletionSender;

#[cfg(not(target_os = "ios"))]
use crate::contract::UnsupportedCloudKvSync;
use crate::contract::{ChangeReason, CloudKvSync, ExternalChange};
use crate::error::CloudKvSyncError;

/// 現在の OS の実装を返す（iOS 以外は `Unsupported`）。状態を持たないため呼び出しごとに作る。
pub fn platform_cloud_kv_sync() -> Box<dyn CloudKvSync> {
    #[cfg(target_os = "ios")]
    {
        crate::ios::implementation()
    }
    #[cfg(not(target_os = "ios"))]
    {
        Box::new(UnsupportedCloudKvSync)
    }
}

fn to_failure(e: CloudKvSyncError) -> Failure {
    match e {
        CloudKvSyncError::Unsupported => Failure::Unsupported,
        CloudKvSyncError::SyncFailed => Failure::SyncFailed,
        CloudKvSyncError::NotText => Failure::NotText,
        CloudKvSyncError::InvalidKey => Failure::Failed("キーが空か長すぎます".to_string()),
        CloudKvSyncError::Internal => Failure::Failed("iCloud のキー値ストア".to_string()),
    }
}

fn to_view(c: &ExternalChange) -> ChangeView {
    ChangeView {
        kind: match c.reason {
            ChangeReason::ServerChange => ChangeKind::Server,
            ChangeReason::InitialSync => ChangeKind::InitialSync,
            ChangeReason::QuotaViolation => ChangeKind::QuotaViolation,
            ChangeReason::AccountChange => ChangeKind::AccountChange,
            ChangeReason::Unknown => ChangeKind::Unknown,
        },
        key_count: c.keys.len(),
        includes_sample: c.keys.iter().any(|k| k == SAMPLE_KEY),
    }
}

fn drive(
    state: &CloudKvSyncEditState,
    sender: &CompletionSender<CloudKvSyncEditState>,
    kv: &dyn CloudKvSync,
) {
    // 受信側がドロップ済み（終了中）の送信失敗は無視してよい。
    for c in kv.take_external_changes() {
        let view = to_view(&c);
        let _ = sender.send(Box::new(move |s: &mut CloudKvSyncEditState| {
            apply_change(s, view)
        }));
    }
    let Some(req) = take_request(state) else {
        return;
    };
    let result = match req.op {
        Op::Save(v) => kv.set_string(SAMPLE_KEY, &v).map(|()| Done::Saved),
        Op::Read => kv.string(SAMPLE_KEY).map(Done::Read),
    }
    .map_err(to_failure);
    let generation = req.generation;
    let _ = sender.send(Box::new(move |s: &mut CloudKvSyncEditState| {
        finish(s, generation, result)
    }));
}

/// `registry.rs` の `effect` 区画から `cloud_kv_sync_edit` 画面用に配線される effect ドライバ。
pub fn cloud_kv_sync_edit_effect(
    state: &CloudKvSyncEditState,
    sender: &CompletionSender<CloudKvSyncEditState>,
) {
    drive(state, sender, platform_cloud_kv_sync().as_ref());
}

#[cfg(test)]
mod tests {
    use super::*;
    use fandhe_core::screens::cloud_kv_sync_edit::{SYNC_FAILED_STATUS, UNSUPPORTED_STATUS, save};
    use std::sync::Mutex;

    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    /// 書き込みの結果と外部変更を差し込める実装。
    struct Fake {
        write: Result<(), CloudKvSyncError>,
        changes: Mutex<Vec<ExternalChange>>,
    }

    impl CloudKvSync for Fake {
        fn set_string(&self, _key: &str, _value: &str) -> Result<(), CloudKvSyncError> {
            self.write
        }
        fn string(&self, _key: &str) -> Result<Option<String>, CloudKvSyncError> {
            Ok(None)
        }
        fn take_external_changes(&self) -> Vec<ExternalChange> {
            std::mem::take(&mut self.changes.lock().expect("lock"))
        }
    }

    fn run(state: &mut CloudKvSyncEditState, kv: &dyn CloudKvSync) {
        let (tx, rx) = std::sync::mpsc::channel();
        let sender = CompletionSender::new(tx, std::sync::Arc::new(NoopWaker));
        drive(state, &sender, kv);
        while let Ok(c) = rx.try_recv() {
            c(state);
        }
    }

    fn saving() -> CloudKvSyncEditState {
        let mut s = CloudKvSyncEditState::default();
        save(&mut s);
        s
    }

    #[test]
    fn unsupported_is_error_not_success() {
        let mut s = saving();
        run(&mut s, platform_cloud_kv_sync().as_ref());
        if cfg!(target_os = "ios") {
            return;
        }
        assert_eq!(s.error, UNSUPPORTED_STATUS);
        assert_eq!(s.pending, None);
    }

    #[test]
    fn sync_failure_is_not_folded_into_success() {
        let mut s = saving();
        let fake = Fake {
            write: Err(CloudKvSyncError::SyncFailed),
            changes: Mutex::default(),
        };
        run(&mut s, &fake);
        assert_eq!(s.error, SYNC_FAILED_STATUS);
        assert_eq!(s.status, "");
    }

    #[test]
    fn external_change_is_applied_without_request() {
        let mut s = CloudKvSyncEditState::default();
        let fake = Fake {
            write: Ok(()),
            changes: Mutex::new(vec![ExternalChange {
                reason: ChangeReason::from_raw(2),
                keys: vec![SAMPLE_KEY.to_string(), "other".to_string()],
            }]),
        };
        run(&mut s, &fake);
        assert!(s.change.contains("容量の上限"), "{}", s.change);
        assert!(s.change.contains("キー 2 件"), "{}", s.change);
        assert!(s.change.contains("このキーを含みます"), "{}", s.change);
        run(&mut s, &fake);
        assert_eq!(s.pending, None);
    }

    #[test]
    fn unknown_reason_is_not_mapped_to_a_known_one() {
        assert_eq!(ChangeReason::from_raw(-1), ChangeReason::Unknown);
        assert_eq!(ChangeReason::from_raw(4), ChangeReason::Unknown);
        assert_eq!(ChangeReason::from_raw(3), ChangeReason::AccountChange);
    }
}
