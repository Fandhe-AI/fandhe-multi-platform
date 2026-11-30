//! 写真ピッカー（iOS の PHPicker・Android の `PickVisualMedia`）の要求ごとの受け取り（`deliver`）の登録表。OS の受け口（iOS は `ios.rs` の
//! `fandhe_rust_photo_picker_outcome`、Android は `android.rs` の `nativeOnPhotoPickerResult`）が id で 1 件を取り出して呼ぶ。
//! 登録・取り出し・呼び出しは OS に触れない純粋なロジックのため、cfg を付けずホストでテストする（iOS・Android 以外では未使用）。
//!
//! 写真選択・文字認識（`fandhe-cap-image-recognition`）・バーコード読み取り（`fandhe-cap-barcode-scan`）が同じピッカーの受け口を
//! 共有する。以前は要求 id の最上位ビットのタグで 3 機能へ振り分けていたが、要求ごとに `deliver` を登録する形にしたため、
//! 受け口は機能を知らない（タグの衝突・振り分けの順序への依存が無い）。OS へ渡す要求 id はこの表だけが発行する（写真選択自身の
//! 要求も `deliver` を登録して通る）ため、写真選択の slot（`driver::bridge`）の id と OS の id が混ざらない。
//!
//! # 守る範囲
//!
//! 1 プロセス内で、1 つの id の受け取りが 1 回だけ呼ばれること（取り出しと登録の消去を同じロックの内側で行う）。呼ぶのは
//! ロックを外してから（`deliver` の中で別の要求が登録されてもデッドロックしない）。知らない id・既に取り出した id は捨てる
//! （成功にしない）。守らない範囲: 提示したまま結果が来ない要求の回収。iOS はシーンの切断なら `.m` が失敗（code 2）を届けて登録を消す（切断でピッカーが completion を呼ばずに消える挙動は公式文書で未確認・実機でも未確認）。
//! 残るのは UIKit が提示を捨てて completion も来ない場合と、提示先のシーンが特定できず切断で確定しない場合だけで、登録が残る（1 件 1 要求の小さな閉包で、次の要求を妨げない）。
//! Android は Java の `PhotoPickerHelper` が終了による破棄で失敗（code 2）を届け、ホストの破棄ではプロセスごと終わる
//! （`docs/architecture/android-process-lifecycle.md`）。

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use fandhe_device::file_picker::PickedFile;

use crate::error::PhotoPickerError;

/// 要求 1 件の受け取り。OS コールバックのスレッドで呼ばれる（iOS は `NSItemProvider` のキュー、Android は Java の
/// `fandhe-photo-pick` スレッド・UI スレッド、または提示依頼の JNI 呼び出しの中）。UI スレッドで呼ばれうるため重い処理を待たない。
pub type PickDeliver = Box<dyn FnOnce(Result<Option<PickedFile>, PhotoPickerError>) + Send>;

/// id と受け取りの対応表。同時に保留される要求は高々数件（1 画面 1 要求）のため、線形の探索で足りる。
// ponytail: 要求が数十件を超える使い方が出たら HashMap にする（`const` 構築のため今は Vec）。
pub(crate) struct PendingDelivers {
    next: AtomicU64,
    list: Mutex<Vec<(u64, PickDeliver)>>,
}

impl PendingDelivers {
    pub(crate) const fn new() -> Self {
        Self {
            next: AtomicU64::new(1),
            list: Mutex::new(Vec::new()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<(u64, PickDeliver)>> {
        // 毒されても表自体は壊れない（挿入・削除だけ）ため、そのまま使う。
        self.list.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `id` の登録を取り出して表から消す（同じロックの内側）。
    fn take(&self, id: u64) -> Option<PickDeliver> {
        let mut list = self.lock();
        let at = list.iter().position(|(k, _)| *k == id)?;
        Some(list.swap_remove(at).1)
    }

    /// 受け取りを登録し、OS へ渡す id を返す（0 は使わない）。
    fn register(&self, deliver: PickDeliver) -> u64 {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.lock().push((id, deliver));
        id
    }

    /// `deliver` を登録して OS へ提示を依頼する（iOS・Android の提示関数の本体）。`present` は OS へ渡す id を受け取り、依頼できたかを返す。
    /// `false`（提示依頼自体の同期的な失敗）のときは登録を消して返す（受け取りは呼ばれない。呼び出し側が失敗として確定する）。
    /// 登録は `present` より先に済ませる（Android は helper が無いとき、依頼の中から同期に結果を届ける）。
    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn present(&self, deliver: PickDeliver, present: impl FnOnce(u64) -> bool) -> bool {
        let id = self.register(deliver);
        let presented = present(id);
        if !presented {
            self.cancel(id);
        }
        presented
    }

    /// 提示の同期的な失敗時に登録を消す。まだ登録されていれば `true`。
    fn cancel(&self, id: u64) -> bool {
        self.take(id).is_some()
    }

    /// `id` の受け取りを取り出して `result` を渡す。知らない id・既に呼んだ id は捨てて `false`。
    pub(crate) fn dispatch(
        &self,
        id: u64,
        result: Result<Option<PickedFile>, PhotoPickerError>,
    ) -> bool {
        // 取り出しと消去を同じロックで行い、ロックを外してから呼ぶ。
        let deliver = self.take(id);
        match deliver {
            Some(deliver) => {
                deliver(result);
                true
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex as StdMutex};

    type Seen = Arc<StdMutex<Vec<(u8, bool)>>>;

    fn recorder(tag: u8, seen: &Seen) -> PickDeliver {
        let seen = seen.clone();
        Box::new(move |r| seen.lock().unwrap().push((tag, matches!(r, Ok(None)))))
    }

    #[test]
    fn delivers_to_the_registered_request_once() {
        let table = PendingDelivers::new();
        let seen: Seen = Arc::default();
        let a = table.register(recorder(1, &seen));
        let b = table.register(recorder(2, &seen));
        assert_ne!(a, b);
        assert!(table.dispatch(b, Ok(None)));
        assert!(table.dispatch(a, Err(PhotoPickerError::Cancelled("x"))));
        assert_eq!(*seen.lock().unwrap(), vec![(2, true), (1, false)]);
        // 同じ id の 2 回目は捨てる（重複通知）。
        assert!(!table.dispatch(a, Ok(None)));
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[test]
    fn unknown_id_is_dropped_not_success() {
        let table = PendingDelivers::new();
        let seen: Seen = Arc::default();
        let id = table.register(recorder(1, &seen));
        assert!(!table.dispatch(id + 100, Ok(None)));
        assert!(seen.lock().unwrap().is_empty());
        // 登録した要求は残っていて、正しい id で届く。
        assert!(table.dispatch(id, Ok(None)));
    }

    #[test]
    fn cancel_removes_the_registration() {
        let table = PendingDelivers::new();
        let seen: Seen = Arc::default();
        let id = table.register(recorder(1, &seen));
        assert!(table.cancel(id));
        assert!(!table.cancel(id));
        assert!(!table.dispatch(id, Ok(None)));
        assert!(seen.lock().unwrap().is_empty());
    }

    /// 提示依頼が同期的に失敗したら登録を消し、受け取りは呼ばない。後から同じ id が届いても捨てる。
    #[test]
    fn present_failure_removes_the_registration() {
        let table = PendingDelivers::new();
        let seen: Seen = Arc::default();
        let mut sent = 0;
        assert!(!table.present(recorder(1, &seen), |id| {
            sent = id;
            false
        }));
        assert_ne!(sent, 0);
        assert!(!table.dispatch(sent, Ok(None)));
        assert!(seen.lock().unwrap().is_empty());
    }

    /// 依頼の中から同期に届いた結果（Android の helper が無いときの code 2）も、登録した受け取りへ 1 回だけ届く。
    #[test]
    fn present_accepts_result_delivered_during_the_request() {
        let table = PendingDelivers::new();
        let seen: Seen = Arc::default();
        let mut sent = 0;
        assert!(table.present(recorder(1, &seen), |id| {
            sent = id;
            table.dispatch(id, Err(PhotoPickerError::Internal("photo_picker pick")))
        }));
        assert_eq!(*seen.lock().unwrap(), vec![(1, false)]);
        assert!(!table.dispatch(sent, Ok(None)));
    }

    #[test]
    fn deliver_may_register_another_request_without_deadlock() {
        let table: &'static PendingDelivers = Box::leak(Box::new(PendingDelivers::new()));
        let seen: Seen = Arc::default();
        let seen2 = seen.clone();
        let id = table.register(Box::new(move |_| {
            table.register(recorder(9, &seen2));
        }));
        assert!(table.dispatch(id, Ok(None)));
    }
}
