//! 型サンプル「年齢区分の確認」の effect ドライバ。
//! `fandhe_core::screens::age_range_check` の要求を観測し、[`AgeRange::request`] をワーカースレッドで 1 回呼んで
//! 結果を世代付きで `CompletionSender` から返す（`registry.rs` の `effect` 区画から毎フレーム呼ばれる）。
//!
//! 問い合わせは利用者が OS の共有確認に答えるまで戻らないため、UI スレッドでは呼ばない。期限は掛けない。
//! 画面を離れた後に届いた完了は送り先が無く捨てられ、古い世代の完了は画面側が無視する。
//! dispatch は iOS が `ios`、それ以外は `UnsupportedAgeRange`。

use crate::contract::{AgeRange, AgeRangeOutcome, Declaration};
use crate::error::AgeRangeError;
use fandhe_core::screens::age_range_check::{
    AgeRangeCheckState, CoreOutcome, finish_request, mark_checking, take_request,
};
use fandhe_runtime::CompletionSender;

/// OS 別の [`AgeRange`] 実装を返す。画面の状態型に依存しないため、フレームワークの外のアプリも使える。
pub fn platform_age_range() -> Box<dyn AgeRange> {
    #[cfg(target_os = "ios")]
    return crate::ios::implementation();
    #[cfg(not(target_os = "ios"))]
    return Box::new(crate::contract::UnsupportedAgeRange);
}

fn declaration_text(d: Declaration) -> &'static str {
    match d {
        Declaration::SelfDeclared => "本人",
        Declaration::GuardianDeclared => "保護者",
        Declaration::Confirmed => "確認済み",
        Declaration::Unknown => "不明",
    }
}

/// 契約の結果を画面の入力へ写す。失敗は OS のエラー名だけを渡す。
fn to_outcome(r: Result<AgeRangeOutcome, AgeRangeError>) -> Result<CoreOutcome, &'static str> {
    match r {
        Ok(AgeRangeOutcome::Shared {
            lower,
            upper,
            declaration,
        }) => Ok(CoreOutcome::Shared {
            lower,
            upper,
            declaration: declaration_text(declaration),
        }),
        Ok(AgeRangeOutcome::NotShared(reason)) => Ok(CoreOutcome::NotShared(reason)),
        Err(AgeRangeError::Unsupported) => Ok(CoreOutcome::Unsupported),
        Err(AgeRangeError::Internal(name)) => Err(name),
    }
}

/// 要求があれば処理中へ進め、`run` に問い合わせ本体を渡す（テストでは同期に、本番はワーカーで回す）。
/// `run` が `false`（ワーカーを作れない）なら失敗で閉じ、処理中のまま残さない。
fn drive(
    state: &AgeRangeCheckState,
    sender: &CompletionSender<AgeRangeCheckState>,
    run: impl FnOnce(Box<dyn FnOnce() + Send>) -> bool,
    imp: Box<dyn AgeRange>,
) {
    let Some(generation) = take_request(state) else {
        return;
    };
    let _ = sender.send(Box::new(mark_checking));
    let worker = sender.clone();
    let started = run(Box::new(move || {
        let outcome = to_outcome(imp.request());
        let _ = worker.send(Box::new(move |s: &mut AgeRangeCheckState| {
            finish_request(s, generation, outcome);
        }));
    }));
    if !started {
        let _ = sender.send(Box::new(move |s: &mut AgeRangeCheckState| {
            finish_request(s, generation, Err("thread"));
        }));
    }
}

/// `registry.rs` から配線される effect ドライバ。
pub fn age_range_check_effect(
    state: &AgeRangeCheckState,
    sender: &CompletionSender<AgeRangeCheckState>,
) {
    if take_request(state).is_none() {
        return;
    }
    drive(
        state,
        sender,
        |job| {
            std::thread::Builder::new()
                .name("age-range".into())
                .spawn(job)
                .is_ok()
        },
        platform_age_range(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::UnsupportedAgeRange;
    use fandhe_core::screens::age_range_check::{CheckPhase, UNSUPPORTED_STATUS, request};

    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    struct Fake(Result<AgeRangeOutcome, AgeRangeError>);
    impl AgeRange for Fake {
        fn request(&self) -> Result<AgeRangeOutcome, AgeRangeError> {
            self.0
        }
    }

    /// 1 回押下して同期にドライバを回し、反映後の状態を返す。
    fn run(imp: Box<dyn AgeRange>) -> AgeRangeCheckState {
        let mut s = AgeRangeCheckState::default();
        request(&mut s);
        let (tx, rx) = std::sync::mpsc::channel();
        let sender = CompletionSender::new(tx, std::sync::Arc::new(NoopWaker));
        drive(
            &s,
            &sender,
            |job| {
                job();
                true
            },
            imp,
        );
        while let Ok(apply) = rx.try_recv() {
            apply(&mut s);
        }
        assert_eq!(s.phase, CheckPhase::Idle);
        s
    }

    #[test]
    fn no_request_never_calls_os() {
        let s = AgeRangeCheckState::default();
        let (tx, rx) = std::sync::mpsc::channel();
        let sender = CompletionSender::new(tx, std::sync::Arc::new(NoopWaker));
        drive(
            &s,
            &sender,
            |_| panic!("呼ばれない"),
            Box::new(UnsupportedAgeRange),
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn worker_spawn_failure_does_not_stay_checking() {
        let mut s = AgeRangeCheckState::default();
        request(&mut s);
        let (tx, rx) = std::sync::mpsc::channel();
        let sender = CompletionSender::new(tx, std::sync::Arc::new(NoopWaker));
        drive(&s, &sender, |_| false, Box::new(UnsupportedAgeRange));
        while let Ok(apply) = rx.try_recv() {
            apply(&mut s);
        }
        assert_eq!(s.phase, CheckPhase::Idle);
        assert_eq!(s.error, "確かめられませんでした: thread");
    }

    #[test]
    fn shared_cancel_unsupported_and_failure_are_distinct() {
        let shared = run(Box::new(Fake(Ok(AgeRangeOutcome::Shared {
            lower: Some(13),
            upper: Some(15),
            declaration: Declaration::GuardianDeclared,
        }))));
        assert_eq!(
            shared.status,
            "共有されました: 下限 13 歳 / 上限 15 歳（申告: 保護者）"
        );
        let cancel = run(Box::new(Fake(Ok(AgeRangeOutcome::NotShared(
            "notAvailable",
        )))));
        assert_eq!(cancel.status, "共有されませんでした（notAvailable）");
        assert!(cancel.error.is_empty());
        let un = run(Box::new(UnsupportedAgeRange));
        assert_eq!(
            (un.status.as_str(), un.error.as_str()),
            ("", UNSUPPORTED_STATUS)
        );
        let ng = run(Box::new(Fake(Err(AgeRangeError::Internal("network")))));
        assert!(ng.status.is_empty());
        assert_eq!(ng.error, "確かめられませんでした: network");
    }

    #[test]
    #[cfg(not(target_os = "ios"))]
    fn other_os_is_unsupported() {
        assert_eq!(
            platform_age_range().request(),
            Err(AgeRangeError::Unsupported)
        );
    }
}
