//! 画面スリープの抑止（Phase 11 の拡充ループ、親 #1129、Issue #1278、対応表
//! `docs/device/capabilities/screen-wake-lock.json`）。
//!
//! 扱う範囲は「アプリが前面にいる間、画面の自動消灯・スリープを止める / 戻す」ことだけ。
//! 対象は iOS / Android / macOS / Windows / Web。取得・解除はどちらも即時で、結果を待つ
//! 要求を持たない一発呼び出し型。本 crate の `driver.rs` が UI スレッドから
//! [`ScreenWakeLock::set_keep_awake`] を呼び、[`ScreenWakeLock::is_held`] で実際に効いているかを
//! 読み戻して画面（`fandhe_core::screens::wake_lock_toggle`）へ返す。
//!
//! # 契約
//!
//! - **「要求した」と「効いている」を分ける**: 画面は [`ScreenWakeLock::is_held`] が真のときだけ
//!   「抑止しています」と出す（`device-bridge-contracts.md`「1. ライフサイクル境界」
//!   「6. 嘘の成功」）
//! - **冪等**: 取得済みでの再取得は新しい資源を作らず `Ok`。未取得での解除は `Ok`。
//!   二重取得でアサーション等を漏らさない（同「9. 失敗時のリソース解放」）
//! - **失敗時の `is_held`**: 取得に失敗したら `false` のまま。解除に失敗したら `true` のまま
//!   （効いているものを効いていないと見せない）
//! - **エラー種別**: 非対応 → `Err(Unsupported)`、OS 呼び出しの失敗 → `Err(Internal)`。
//!   権限は不要で、利用者がキャンセルする経路も無いので `PermissionDenied` / `Cancelled` は
//!   返さない。三値（同「10. キャンセル・正常終了・失敗」）のうちキャンセルは該当なしで、
//!   成功 / 失敗の二値になる
//! - **`is_held` の意味は OS ごとに違う**: macOS はアサーション ID の保持、Windows は自前の
//!   記録（`SetThreadExecutionState` に読み戻し API が無い）、iOS は `isIdleTimerDisabled` の
//!   読み戻し、Android は UI スレッドで読んだ Window フラグ、Web は `WakeLockSentinel.released`
//! - **スレッド**: UI スレッドから呼ぶ。Windows の `SetThreadExecutionState` は呼んだ
//!   スレッドに紐づくため、ワーカースレッドで取得 / 解除しない
//!
//! # 守る範囲と守らない範囲
//!
//! 守るのは、1 プロセス内で解除が漏れないこと、「効いている」と表示している間は実際に抑止して
//! いること（Web は `release` イベントで即反映）、失敗・非対応を成功と見せないこと。
//! 守らない範囲（`AGENTS.md`「端末機能の並行性は守備範囲で判定する」）は、読み戻し API が無い OS で
//! 他アプリ / OS が外から抑止を外したときの追従、利用者による明示スリープ・蓋閉じ、
//! プロセス終了時の後片付け（macOS はアサーションがプロセス終了で解放され、Windows は
//! スレッド終了でフラグが消える。OS が代わりに片付けるため同期させない）。いずれも表示が
//! 一時的に食い違うだけで、データ消失・資源漏れ・嘘の成功には至らない。
//!
//! # Web（wasm32）
//!
//! Web の実装を `fandhe-web-dom` から本 crate の `web.rs` へ移した後（#1512）の契約。移すまで wasm32 は `Unsupported`。
//! `navigator.wakeLock.request("screen")` と `WakeLockSentinel.release()` は Promise を返し、取得の失敗は reject でしか分からない。
//! `set_keep_awake` の `Ok` を「効いている」の意味で返せないため、同期の `platform_screen_wake_lock()` は wasm32 でも
//! [`UnsupportedScreenWakeLock`]。
//!
//! - 入口: 新しい `begin_screen_wake_lock(keep)` が要求 id を返し、`poll_screen_wake_lock(id)` が
//!   `Option<Result<(), ScreenWakeLockError>>` を 1 度だけ返す。使わない要求は `discard_screen_wake_lock(id)` で捨てる。
//!   いま効いているかは新しい `screen_wake_lock_held()`（同期）が、公開入口の sentinel の `released` で答える（[`ScreenWakeLock::is_held`] の Web 版）。
//!   wasm32 以外の 4 関数は `Unsupported` / `None` / `false` / `false`（同期の [`ScreenWakeLock`] を使う）
//! - begin は API を同期で呼んでから戻る。secure context でない・`navigator.wakeLock` か `request` が無い → `Err(Unsupported)`、
//!   同期例外 → `Err(Internal)`。結果は届かない
//! - 取得（`keep = true`）: 生きている sentinel を持っていれば API を呼ばず `Ok`（冪等）。resolve した sentinel の `released` が
//!   偽なら保持して `Ok`、真なら保持せず `Err(Internal)`。reject（`NotAllowedError` を含む）→ `Err(Internal)`。権限ダイアログも
//!   利用者が取り消す経路も無いため、`PermissionDenied`・`Cancelled` は作らない（上の「エラー種別」と同じ二値）
//! - 解除（`keep = false`）: 持っていなければ `Ok`（冪等）。`release()` の resolve → `Ok`。reject・同期例外で sentinel がまだ
//!   効いていれば保持し直して `Err(Internal)`（効いているものを効いていないと見せない）
//! - 抑止の希望は begin の `keep` で決まり、取得の失敗・途中の取得の discard で外れる。タブが隠れるとブラウザが sentinel を解放し、`release` イベントで
//!   `screen_wake_lock_held()` が偽になる。希望が残っていれば可視に戻ったとき取り直す（ネイティブの「前面にいる間は抑止」に
//!   そろえる）。取り直しは poll に届けず、失敗しても `screen_wake_lock_held()` が偽のまま次の可視復帰で再試行する。
//!   `visibilitychange` は初回の begin で購読し、ページの寿命まで持つ
//! - 公開入口は自分の sentinel と要求の記録（公開入口だけの `RequestSlot`）を持ち、画面（DOM 出力の `wake_lock_toggle`）と
//!   slot を共有しない。sentinel は取得ごとに独立した資源で、ブラウザはどれか 1 つが効いていれば抑止するため、片方の解除は
//!   他方の抑止を外さない（画面のマウント同士と同じ扱い）。公開入口の要求が途中の間の begin は `Err(Internal)`
//! - discard は記録を捨て、途中の取得を取り消す（Promise は取り消せないので、resolve した sentinel を保持せずすぐ解放する）。
//!   途中の解除はそのまま進む。確定まで次の begin は busy で、確定した結果は id で照合して捨てる。取得が済んだ後の discard は
//!   抑止を外さない（解除は `begin(false)`）
//! - 画面のマウント破棄は公開入口の sentinel に触れない。ページ終了時の後片付けはブラウザに任せる（上の「守らない範囲」と同じ）
//! - 例外の `message` は保持・出力しない

use crate::error::ScreenWakeLockError;

/// 画面スリープ抑止の契約（モジュール doc の「契約」節）。
pub trait ScreenWakeLock: Send + Sync {
    /// `true` で抑止を取り、`false` で外す。冪等。
    fn set_keep_awake(&self, keep: bool) -> Result<(), ScreenWakeLockError>;

    /// 抑止が実際に効いているか（モジュール doc の「`is_held` の意味」）。
    fn is_held(&self) -> bool;
}

/// 対象外 OS（Linux 等）・初期化失敗時のフォールバック。ダミーの成功実装へは倒さない。
pub struct UnsupportedScreenWakeLock;

impl ScreenWakeLock for UnsupportedScreenWakeLock {
    fn set_keep_awake(&self, _keep: bool) -> Result<(), ScreenWakeLockError> {
        Err(ScreenWakeLockError::Unsupported)
    }

    fn is_held(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_is_not_a_fake_success() {
        for keep in [true, false] {
            let err = UnsupportedScreenWakeLock.set_keep_awake(keep).unwrap_err();
            assert!(matches!(err, ScreenWakeLockError::Unsupported));
        }
        assert!(!UnsupportedScreenWakeLock.is_held());
    }
}
