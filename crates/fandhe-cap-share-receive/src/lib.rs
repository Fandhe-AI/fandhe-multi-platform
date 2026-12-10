//! 共有の受け取り機能 crate（TASK-21.3）。
//!
//! 扱う範囲は「他アプリから共有されたテキスト 1 件を OS から push で受け、検査して最新 1 件を
//! 保持し、画面が読めるようにする」ところまで。画像・ファイル・複数件・件名は扱わない
//! （対応表 `docs/device/capabilities/share-receive.json` 参照）。契約（本ファイル）、
//! 画面向け effect ドライバ（`driver`: [`share_receive_show_effect`]。画面の状態型を参照してよいのは `driver` だけ）、Android（`android` mod と
//! `android/java/` の Java）、macOS（`macos` mod と `macos/*.m`）、iOS（`ios` mod と `ios/` の ObjC・Share Extension）、
//! Web（`web` mod）、宣言（`Cargo.toml` の
//! `[package.metadata.fandhe]`）を 1 crate に集める。利用者のアプリはこの crate を依存に
//! 足すだけで受け取れる（`docs/architecture/consumer-app-structure.md` §2・§5）。
//!
//! # 依存方向
//!
//! 本 crate → `fandhe-core`（画面の状態関数）・`fandhe-runtime`（`CompletionSender`）の一方向。
//! egui には依存しない。呼び出し元は `fandhe-gallery`（effect の登録と macOS の provider 登録）と
//! `fandhe-web-dom` の demo（Web の DOM 出力の画面に wasm32 版の effect を渡す。下の「Web（wasm32）」）。
//! `RequestSlot` 型（要求 1 件に結果 1 件）ではなく、OS が任意の
//! タイミングで書き込む継続配信型として扱う（`url_scheme` と同型）。
//!
//! # 対象 OS
//!
//! Android・macOS・iOS・Web。Windows ほかは [`UnsupportedShareReceive`] 固定で、画面には「未対応」と出る。
//! iOS も Share Extension を同梱していない成果物では `Unsupported`（`ios` mod）。
//!
//! # 契約（各 OS 実装・呼び出し元が守る不変条件）
//!
//! - **結果は 3 種**: 受理（[`ShareSnapshot::last`] が更新される）、拒否（[`ShareSnapshot::rejected`]
//!   と [`ShareSnapshot::seq`] だけが増え、`last` は変わらない）、未受信（`last == None`。通常の
//!   起動であり失敗ではない）。非対応 OS は `Err(Unsupported)`、受け口を読めないときは `Err(Unavailable)`
//! - **キャンセル・正常終了・失敗の三値**（`device-bridge-contracts.md` 10）: 受信は OS からの
//!   push で、利用者のキャンセル操作も権限ダイアログも無い。検査で弾いたものは失敗ではなく
//!   件数として報告し、弾いた中身は保持も表示もしない
//! - **弾く条件**: 空・[`MAX_TEXT_BYTES`] 超過（途中で切らず拒否）・`\t` `\n` `\r` 以外の制御文字
//!   （NUL を含む）・不正な UTF-8・文字列が取れない。前後の空白は削らない（入力どおりに保持）
//! - **保持は最新 1 件**: 後着を最新とする。際限なく溜めない
//! - **コールドスタート**: 受け口はプロセス全体の static に置き、UI の有無に関係なく書き込む。
//!   画面は構築時と以後のポーリングでスナップショットを読む
//! - **非対応 OS は `Err(Unsupported)`**: 空のスナップショットを成功として返さない
//!   （[`UnsupportedShareReceive`]。同 6 嘘の成功）
//! - **本文をログ・エラー文に出さない・リンクとして開かない**: 受け取った文字列は表示するだけ
//!
//! # 各 OS の届き方
//!
//! - macOS: Info.plist の `NSServices` によるサービスメニューと
//!   `NSApp.servicesProvider`。`.app` 化して LaunchServices に登録した場合だけ届く
//! - Android: `ACTION_SEND` + `EXTRA_TEXT`
//! - iOS: Share Extension が App Group の共有コンテナに置き、本体がポーリングで読む（宣言は `ios.app-groups` と
//!   `ios.extensions`。拡張は本体を開けないため、利用者が本体へ戻ったときに届く）。配送の契約は次のとおり
//!   - 保存: 拡張は共有コンテナの決まった 1 ファイルへ原子的に上書きする（最新 1 件だけが残る。本体へ戻る前に
//!     重ねて共有した分は最後の 1 件だけ届き、`seq` にも数えない）
//!   - 直列化: 本体の取り出し・読み取り・削除・受理はプロセス内で 1 つずつ（`ios` mod の `take`）
//!   - 保存の失敗: 拡張はコンテナの取得・作成・書き込みに失敗したら共有を完了させず、エラーで閉じる（共有元に失敗が見える）
//!   - 読み取りの失敗: 本体は `Err(Unavailable)` を返し、取り出した分を残して次回に読み直す。
//!     画面は「読めない」と出し（未受信の表示とは分ける）、次に読めたら通常の表示へ戻る（`driver`）
//! - Web: manifest の `share_target`（GET）。宣言は本 crate の `web.manifest`。下の「Web（wasm32）」
//!
//! # Web（wasm32）
//!
//! 本 crate の `web.rs` が実装する。
//! [`ShareReceive`] は読み戻し（`snapshot`）だけの同期の trait なので、Web も [`platform_share_receive`] の wasm32 分岐で実装を返す。
//!
//! - 結果: secure context 外 → `Err(Unsupported)`（PWA を入れられず共有先になれない）。それ以外は `Ok`。`share_target` には
//!   機能検出 API が無いため、共有先になれるかは判定せず「使える」とも言わない
//! - 届き方: インストール済みの PWA が共有先に選ばれると、ブラウザが自ページを開き直し、本文はクエリ `share_text`・`share_url`
//!   （本 crate の `web.manifest` の `params` と同じ名前）に載る。secure context での最初の `snapshot` で 1 回だけ読み、
//!   2 つを 1 件にまとめ（text が url を含めば text だけ、含まなければ改行でつなぐ）、置換なしで復号して
//!   [`ShareInbox::receive_bytes`] に通す（公開入口に届く入力を Web でも同じ検査に通す）。どちらのキーも無い読み込みは受信として数えない
//! - 読んだ後は `history.replaceState` で共有のクエリを消す（再読み込みで二重に数えない）。公開入口は `share_text`・`share_url` の
//!   2 つだけを外して残りのクエリを保つ。DOM 出力の画面は `?screen=share_receive_show` へ置き換える
//! - 受け口（static の [`ShareInbox`]）と 1 回限りの読み込みは、公開入口と DOM 出力の画面で共有する（起動時の URL はページに 1 つ）。
//!   消した後の URL は先に読んだ側が決める
//! - 受信時刻は表示用で `Date.now()` の壁時計を使い、`Instant`・`SystemTime` は使わない。本文・例外は `console` へ出さない
//! - DOM 出力の画面は、同名の wasm32 版 `driver::share_receive_show_effect`（`fandhe_platform_web::Applier` を受け取る）が
//!   動かす（案内は `ShareGuide::WebPwa`）。本 crate のネイティブ版の effect は wasm32 では外す
//! - `shutdown`・マウントごとの資源を持たないので、`register_teardown()`・`on_mount_release` は要らない
//!
//! # pull 型のポーリング
//!
//! テキストは OS から任意のタイミングで push されるが、画面へは [`share_receive_show_effect`] が
//! 100 ms ごとに受け口を読んで届ける。`seq` が前回と同じなら送信を省くが、その
//! 分岐でも次回のポーリングは必ず予約する（`device-bridge-contracts.md`「4. ポーリング・
//! 再描画」）。非対応 OS は結果が変わらないため 1 回だけ送り、再描画は予約しない。
//!
//! # 守る範囲と守らない範囲（`AGENTS.md`「端末機能の並行性は守備範囲で判定する」）
//!
//! 守る: 1 プロセス内の受信順、不正な入力を表示しない、判定と更新を同じ lock の内側で行うこと、
//! 嘘の成功の禁止。
//! 守らない: ポーリング間隔内に連続して届いた場合に最後の 1 件だけ表示されること（受信回数は
//! [`ShareSnapshot::seq`] 上で失われない）、iOS で本体が読む前に重ねて共有された分（最後の 1 件だけが残り、
//! `seq` にも数えない）、複数プロセス間、OS 側の登録反映の遅れ、
//! 表示の一時的な遅れ。

// unsafe は Android の JNI 実体と macOS・iOS の FFI だけに閉じる（`FORBID_EXEMPT_CRATES`、
// `docs/architecture/unsafe-audit.md`）。それ以外の OS では禁止を保つ。
#![cfg_attr(
    not(any(target_os = "android", target_os = "macos", target_os = "ios")),
    forbid(unsafe_code)
)]
#![cfg_attr(
    any(target_os = "android", target_os = "macos", target_os = "ios"),
    deny(unsafe_code)
)]

#[cfg(any(target_os = "android", test))]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
mod android;
#[cfg(any(target_os = "ios", all(test, unix)))]
mod ios;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_arch = "wasm32", test))]
mod web;

#[cfg(target_os = "macos")]
pub use macos::register;

use std::sync::{Mutex, MutexGuard};

pub mod driver;
// `driver` の項目を crate 直下の名前でも参照できるようにする。
#[allow(unused_imports)]
pub(crate) use driver::*;

/// 共有の受け取りの失敗種別。本文を含めない固定の種別だけを持つ（`security.md` A09）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ShareReceiveError {
    /// 受信した文字列が検査に違反した（空・上限超過・制御文字・不正な UTF-8・取得失敗）。
    #[error("共有された文字列が不正です")]
    InvalidInput,
    /// 現在のプラットフォームでは共有の受け取りを提供できない。
    #[error("このプラットフォームでは共有の受け取りは未対応です")]
    Unsupported,
    /// 受け口を読めない（iOS の共有コンテナの列挙・読み取り・削除の失敗）。未受信とは区別する。
    #[error("共有の受け口を読めません")]
    Unavailable,
}

/// 受信時刻（UNIX ms）。エポック前なら 0。表示用の壁時計で、経過時間の計測には使わない。
/// Android・macOS・iOS の受信口が使う。
#[cfg(any(target_os = "android", target_os = "macos", target_os = "ios"))]
pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 受け付けるテキストの最大バイト数。超過は切り詰めずに拒否する。
// ponytail: 共有されるメモ・引用の実用上限の目安。要件が出たら上げる。
pub const MAX_TEXT_BYTES: usize = 16 * 1024;

/// 受信したテキストを検査する。違反はすべて `InvalidInput`（本文を含めない）。
///
/// 前後の空白は削らない。`\t` `\n` `\r` 以外の制御文字（C0・DEL・C1、NUL を含む）は拒否する。
pub fn validate_text(raw: &str) -> Result<(), ShareReceiveError> {
    let invalid = || ShareReceiveError::InvalidInput;
    if raw.is_empty() || raw.len() > MAX_TEXT_BYTES {
        return Err(invalid());
    }
    if raw
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
    {
        return Err(invalid());
    }
    Ok(())
}

/// 受理したテキストと受信時刻。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedText {
    /// 検査を通ったテキスト（入力どおり、trim しない）。
    pub text: String,
    /// 受信時刻（UNIX エポックからのミリ秒）。時刻は呼び出し側が渡す
    /// （wasm32 でも本クレートがコンパイルされるため `SystemTime::now()` を呼ばない）。
    pub received_at_unix_ms: u64,
}

/// [`ShareInbox`] の整合した読み出し結果（lock 1 回分）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShareSnapshot {
    /// 最後に受理したテキスト。未受信なら `None`。
    pub last: Option<SharedText>,
    /// 検査で弾いた件数。
    pub rejected: u64,
    /// 受信（受理 + 拒否）の通算回数。画面側が変化を検出するための世代番号。
    pub seq: u64,
}

/// 受信したテキストを保持する共有状態。static に置ける（[`ShareInbox::new`] は `const fn`）。
pub struct ShareInbox(Mutex<ShareSnapshot>);

impl ShareInbox {
    /// 空の受け口を作る。
    pub const fn new() -> Self {
        Self(Mutex::new(ShareSnapshot {
            last: None,
            rejected: 0,
            seq: 0,
        }))
    }

    /// poison していても中身を使う（panic を契約にしない）。
    fn guard(&self) -> MutexGuard<'_, ShareSnapshot> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// OS から届いた生バイトを検査して記録する。`None`（文字列が取れなかった）・不正な UTF-8・
    /// 検査違反は拒否として数え、`Err(InvalidInput)` を返す（件数に反映済みのため呼び出し側は
    /// 握って捨ててよい）。検査は lock の外、`seq` と `last` / `rejected` の更新は同じ lock の
    /// 内側で行う。
    pub fn receive_bytes(
        &self,
        bytes: Option<&[u8]>,
        now_ms: u64,
    ) -> Result<(), ShareReceiveError> {
        let checked = bytes
            .ok_or(ShareReceiveError::InvalidInput)
            .and_then(|b| std::str::from_utf8(b).map_err(|_| ShareReceiveError::InvalidInput))
            .and_then(|s| validate_text(s).map(|()| s));
        let mut inner = self.guard();
        inner.seq += 1;
        match checked {
            Ok(text) => {
                inner.last = Some(SharedText {
                    text: text.to_string(),
                    received_at_unix_ms: now_ms,
                });
                Ok(())
            }
            Err(e) => {
                inner.rejected += 1;
                Err(e)
            }
        }
    }

    /// 現在の状態を lock 1 回で整合した組として返す。
    pub fn snapshot(&self) -> ShareSnapshot {
        self.guard().clone()
    }
}

impl Default for ShareInbox {
    fn default() -> Self {
        Self::new()
    }
}

/// 共有の受け取りの契約（モジュール doc 参照）。
pub trait ShareReceive: Send + Sync {
    /// 受信状態を返す。未対応の OS は `Err(Unsupported)`。
    fn snapshot(&self) -> Result<ShareSnapshot, ShareReceiveError>;
}

/// 非対応 OS 用。常に `Unsupported("share_receive")` を返す。
pub struct UnsupportedShareReceive;

impl ShareReceive for UnsupportedShareReceive {
    fn snapshot(&self) -> Result<ShareSnapshot, ShareReceiveError> {
        Err(ShareReceiveError::Unsupported)
    }
}

/// 現在の OS の実装（macOS はサービスメニュー、Android は JNI 受け口、iOS は Share Extension の共有コンテナ、
/// Web は `share_target` のクエリ、他は `Unsupported` 固定）。
/// 状態型に依存しない入口（consumer-app-structure.md §8.2）。フレームワークの外のアプリも、自分の状態型の effect から使える。
pub fn platform_share_receive() -> &'static dyn ShareReceive {
    #[cfg(target_os = "macos")]
    {
        &macos::MacosShareReceive
    }
    #[cfg(target_os = "android")]
    {
        android::implementation()
    }
    #[cfg(target_os = "ios")]
    {
        &ios::IosShareReceive
    }
    #[cfg(target_arch = "wasm32")]
    {
        &web::WebShareReceive
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "android",
        target_os = "ios",
        target_arch = "wasm32"
    )))]
    {
        &UnsupportedShareReceive
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_boundaries() {
        assert!(validate_text("a").is_ok());
        assert!(validate_text(&"a".repeat(MAX_TEXT_BYTES)).is_ok());
        assert!(validate_text(&"a".repeat(MAX_TEXT_BYTES + 1)).is_err());
        // 多バイト文字で上限をまたぐ場合もバイト数で検査する。
        let multi = "あ".repeat(MAX_TEXT_BYTES / 3 + 1);
        assert!(multi.len() > MAX_TEXT_BYTES);
        assert!(validate_text(&multi).is_err());
    }

    #[test]
    fn validate_rejects_bad_input() {
        for bad in ["", "a\0b", "a\u{7f}", "a\u{85}", "a\u{1b}[0m"] {
            assert!(
                matches!(validate_text(bad), Err(ShareReceiveError::InvalidInput)),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn validate_accepts_whitespace_controls_and_keeps_spaces() {
        assert!(validate_text("a\tb\nc\r\n").is_ok());
        let inbox = ShareInbox::new();
        inbox.receive_bytes(Some(b"  hi \n"), 1).unwrap();
        assert_eq!(inbox.snapshot().last.unwrap().text, "  hi \n");
    }

    #[test]
    fn receive_keeps_latest_and_counts_rejects() {
        let inbox = ShareInbox::new();
        assert_eq!(inbox.snapshot(), ShareSnapshot::default());

        inbox.receive_bytes(Some(b"a"), 10).unwrap();
        inbox.receive_bytes(Some(b"b"), 20).unwrap();
        let snap = inbox.snapshot();
        assert_eq!(snap.last.as_ref().unwrap().text, "b");
        assert_eq!(snap.last.as_ref().unwrap().received_at_unix_ms, 20);
        assert_eq!((snap.rejected, snap.seq), (0, 2));

        for bad in [Some(&[0xff, 0xfe][..]), None, Some(&b""[..])] {
            assert!(inbox.receive_bytes(bad, 30).is_err());
        }
        let snap = inbox.snapshot();
        assert_eq!(snap.last.unwrap().text, "b");
        assert_eq!((snap.rejected, snap.seq), (3, 5));
    }

    #[test]
    fn unsupported_never_returns_ok() {
        assert!(matches!(
            UnsupportedShareReceive.snapshot(),
            Err(ShareReceiveError::Unsupported)
        ));
    }
}
