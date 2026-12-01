//! アプリショートカット（長押し・ジャンプリスト・Dock メニュー）の登録（Phase 11 の拡充ループ、
//! 親 #101、Issue #424）。
//!
//! 扱う範囲は「OS にショートカット 1 件を出す側」だけ。選ばれたときの受信は新しく作らず、
//! 各 OS が URL（ネイティブは `fandhe://shortcut/open-demo`、Web は `web+fandhe://…`）として
//! 起動・転送し、既存の `url_scheme::UrlInbox` に入る。呼び出し元は
//! `crates/fandhe-cap-app-shortcuts/src/driver.rs`（画面向け effect ドライバ）と各 OS 実装。
//!
//! # 契約（各 OS 実装・呼び出し元が守る不変条件）
//!
//! - **結果は 4 種**: 宣言済み（[`Registration::Declared`]）・登録済み（[`Registration::Installed`]）・
//!   非対応（`Err(Unsupported)`）・失敗（その他の `Err`）。失敗・権限拒否・入力不正・非対応を
//!   成功へ畳まない（`device-bridge-contracts.md`「6. 嘘の成功」）。スタブは [`UnsupportedAppShortcuts`]
//! - **キャンセルはない**: 登録は利用者操作を伴わない。失敗は 1 回限りで、プロセス内では再試行しない
//!   （同「10. 三値」。[`InstallCell`] が結果を保持する）
//! - **登録は 1 プロセスで 1 回だけ起動する**: 判定と更新は [`InstallCell`] の lock の内側で行う
//! - **エラーの中身をログにも画面にも出さない**
//!
//! # Web（wasm32）
//!
//! Web の実装は本 crate の `web.rs`（#1519 で `fandhe-web-dom` の `url_scheme.rs` から移した）。[`AppShortcuts::install`] は同期に
//! 結果を返せるので、Web も `platform_app_shortcuts()` の wasm32 分岐（検査の wrapper の内側）で実装を返す。
//!
//! - 項目は Web App Manifest の `shortcuts` の静的宣言で、iOS と同じく `spec` はブラウザへ渡さず、宣言との一致も照合しない
//!   （検査 [`ShortcutSpec::validate`] は入口が先に通す）。選ばれると `url` が url-scheme の受け口（クエリ `url`）に入る
//! - 結果: secure context 外 → `Err(Unsupported)`（PWA を入れられない）。`link[rel=manifest]` が無い → `Err(Internal)`（構成の不備で、
//!   画面では失敗）。それ以外 → `Ok(Declared)`（項目が出たかは確かめられない）。移す前の画面の 3 区分と同じ
//! - ブラウザの API を呼ばず副作用が無いため、別スレッド・[`InstallCell`] の 1 回限りの起動は要らない（呼ぶたびに同じ判定をする）
//! - DOM 出力の画面は、同名の wasm32 版 `driver::drive_app_shortcuts`（`fandhe_platform_web::Applier` を受け取る）が移す前と同じく
//!   マウントごとに 1 回だけ注入する。url-scheme の wasm32 版 effect との合成は呼ぶ側（`fandhe-web-dom` の demo）が持つ
//! - `shortcuts` の宣言は本 crate の `web.manifest`（`Cargo.toml`、#1627）で、本 crate を選んだアプリの manifest にだけ
//!   `cargo fandhe gen --os web` が足す。値は iOS と同じく固定で、着地 URL は url-scheme の受け口（クエリ `url`）だけを持つ。
//!   どの画面を出すかはアプリがクエリから決める。アプリの基礎 manifest に `shortcuts` を書くと `gen` がエラーにする
//! - `shutdown`・マウントごとの資源を持たないので、`register_teardown()`・`on_mount_release` は要らない
//!
//! # 守る範囲と守らない範囲（`AGENTS.md`「端末機能の並行性は守備範囲で判定する」）
//!
//! 守る: 1 プロセス内で登録を 1 回だけ起動すること、古い完了・重複した完了を捨てること、
//! 嘘の成功を出さないこと。
//! 守らない（表示が食い違うだけで、データ消失・資源漏れ・嘘の成功ではないもの）:
//! 他アプリや他ページが同じ URL を送った場合にショートカットからの起動と区別すること
//! （url-scheme と同じ信頼境界）、Dock メニューが起動中だけ出ること、Android と Windows で
//! 画面を一度開くまでショートカットが出ないこと、Windows のタスクが終了後も残ること、
//! ポーリング間隔ぶんの表示遅れ。

use std::sync::{Mutex, MutexGuard};

use crate::error::AppShortcutsError;

/// 登録に成功したときの種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Registration {
    /// 宣言ファイルで OS に任せた。表示されたかは確かめられない（iOS・Web）。
    Declared,
    /// OS の登録 API が成功を返した（macOS・Android・Windows）。
    Installed,
}

/// 登録するショートカット 1 件の仕様。呼び出し側（driver・外部アプリ）が自分の値を渡し、契約と OS 実装は
/// 画面の定数を持たない。iOS は Info.plist の静的宣言なので、値は宣言側と一致させる（照合は呼び出し側）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShortcutSpec<'a> {
    /// ランチャー・Dock・ジャンプリストに出すラベル。
    pub title: &'a str,
    /// 選ばれたときに起動する URL（url-scheme の受信箱へ入る）。
    pub url: &'a str,
}

/// ラベルの最大バイト数。
pub const MAX_TITLE_BYTES: usize = 256;
/// URL の最大バイト数。
pub const MAX_URL_BYTES: usize = 2048;

impl ShortcutSpec<'_> {
    /// 入力検査（入口 `platform_app_shortcuts` の wrapper が OS 実装へ委譲する前に通す。各 OS 実装は検査しない）。外部アプリの値が起動引数（Windows のタスク）・
    /// JNI・C ABI へ渡るため、空・長すぎる値・制御文字、URL の `"`・`\`（`CommandLineToArgvW` の規則で閉じ引用符を壊す）・空白・scheme の欠落を `InvalidInput` で拒否する。
    pub fn validate(&self) -> Result<(), AppShortcutsError> {
        let bad = AppShortcutsError::InvalidInput("app_shortcuts spec");
        if self.title.is_empty()
            || self.title.len() > MAX_TITLE_BYTES
            || self.title.chars().any(char::is_control)
        {
            return Err(bad);
        }
        let scheme_ok = self.url.split_once("://").is_some_and(|(s, rest)| {
            s.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
                && !rest.is_empty()
        });
        if !scheme_ok
            || self.url.len() > MAX_URL_BYTES
            || self
                .url
                .chars()
                .any(|c| c.is_control() || c.is_whitespace() || c == '"' || c == '\\')
        {
            return Err(bad);
        }
        Ok(())
    }
}

/// ショートカットを OS に登録する抽象。各 OS 実装は本 crate が持つ。
pub trait AppShortcuts: Send + Sync {
    /// ショートカット 1 件を登録する。契約はモジュール doc 参照。`spec` は [`ShortcutSpec::validate`] を通らなければ
    /// `InvalidInput`（OS は呼ばない）。検査は入口 [`platform_app_shortcuts`](crate::platform_app_shortcuts) が返す実装が先に行い、
    /// 非対応 OS でも検査が `Unsupported` より先（不正な値は `InvalidInput`）。各 OS 実装は検査しない。
    ///
    /// iOS は実際に出る項目が Info.plist の静的宣言（`Cargo.toml` の `info-plist`）の値で、`spec` は OS へ渡さず
    /// 使わず、宣言との一致も照合しない（`Registration::Declared` を返す）。
    fn install(&self, spec: &ShortcutSpec<'_>) -> Result<Registration, AppShortcutsError>;
}

/// 非対応 OS 用。常に `Err(Unsupported)` を返し、成功を装わない。
pub struct UnsupportedAppShortcuts;

impl AppShortcuts for UnsupportedAppShortcuts {
    fn install(&self, _spec: &ShortcutSpec<'_>) -> Result<Registration, AppShortcutsError> {
        Err(AppShortcutsError::Unsupported("app_shortcuts"))
    }
}

/// [`InstallCell`] が保持する確定結果（`AppShortcutsError` は `Clone` でないため写像済みの値で持つ）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallOutcome {
    /// [`Registration::Declared`]。
    Declared,
    /// [`Registration::Installed`]。
    Installed,
    /// `Err(Unsupported)`。
    Unsupported,
    /// その他の `Err`。
    Failed,
}

impl From<&Result<Registration, AppShortcutsError>> for InstallOutcome {
    fn from(r: &Result<Registration, AppShortcutsError>) -> Self {
        match r {
            Ok(Registration::Declared) => Self::Declared,
            Ok(Registration::Installed) => Self::Installed,
            Err(AppShortcutsError::Unsupported(_)) => Self::Unsupported,
            Err(_) => Self::Failed,
        }
    }
}

#[derive(Clone, Copy)]
enum InstallState {
    NotStarted,
    Running,
    Done(InstallOutcome),
}

/// 登録を 1 プロセスで 1 回だけ起動し、結果を保持する。static に置ける（[`InstallCell::new`] は `const fn`）。
pub struct InstallCell(Mutex<InstallState>);

impl InstallCell {
    /// 未開始の状態で作る。
    pub const fn new() -> Self {
        Self(Mutex::new(InstallState::NotStarted))
    }

    /// poison していても中身を使う（`url_scheme::UrlInbox` と同じ）。
    fn guard(&self) -> MutexGuard<'_, InstallState> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 未開始のときだけ実行中へ進めて `true`。判定と更新は同じ lock の内側で行う。
    pub fn begin(&self) -> bool {
        let mut s = self.guard();
        if matches!(*s, InstallState::NotStarted) {
            *s = InstallState::Running;
            true
        } else {
            false
        }
    }

    /// 実行中のときだけ結果を確定する。それ以外（古い完了・重複した完了）は無視する。
    pub fn finish(&self, result: &Result<Registration, AppShortcutsError>) {
        let mut s = self.guard();
        if matches!(*s, InstallState::Running) {
            *s = InstallState::Done(result.into());
        }
    }

    /// 確定済みの結果。実行前・実行中は `None`。
    pub fn get(&self) -> Option<InstallOutcome> {
        match *self.guard() {
            InstallState::Done(o) => Some(o),
            _ => None,
        }
    }
}

impl Default for InstallCell {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn begin_succeeds_once() {
        let c = InstallCell::new();
        assert!(c.begin());
        assert!(!c.begin());
        c.finish(&Ok(Registration::Installed));
        assert!(!c.begin());
    }

    #[test]
    fn finish_before_begin_is_ignored() {
        let c = InstallCell::new();
        c.finish(&Ok(Registration::Installed));
        assert_eq!(c.get(), None);
    }

    #[test]
    fn finish_does_not_overwrite_done() {
        let c = InstallCell::new();
        assert!(c.begin());
        c.finish(&Err(AppShortcutsError::PermissionDenied("app_shortcuts")));
        c.finish(&Ok(Registration::Installed));
        assert_eq!(c.get(), Some(InstallOutcome::Failed));
    }

    #[test]
    fn outcome_mapping_never_turns_errors_into_success() {
        for (r, want) in [
            (Ok(Registration::Declared), InstallOutcome::Declared),
            (Ok(Registration::Installed), InstallOutcome::Installed),
            (
                Err(AppShortcutsError::Unsupported("x")),
                InstallOutcome::Unsupported,
            ),
            (
                Err(AppShortcutsError::InvalidInput("x")),
                InstallOutcome::Failed,
            ),
            (
                Err(AppShortcutsError::PermissionDenied("x")),
                InstallOutcome::Failed,
            ),
            (
                Err(AppShortcutsError::Internal("x")),
                InstallOutcome::Failed,
            ),
        ] {
            assert_eq!(InstallOutcome::from(&r), want);
        }
    }

    #[test]
    fn spec_validation_rejects_injection_and_malformed_values() {
        fn ok(t: &str, u: &str) -> bool {
            ShortcutSpec { title: t, url: u }.validate().is_ok()
        }
        assert!(ok("デモを開く", "fandhe://shortcut/open-demo"));
        for (t, u) in [
            ("", "x://y"),
            ("t\n", "x://y"),
            ("t", ""),
            ("t", "x://"),
            ("t", "nourl"),
            ("t", "1x://y"),
            ("t", "x://y\" --evil"),
            ("t", "x://y z"),
            ("t", "x://y\\"),
            ("t", "x://y\u{7}"),
        ] {
            assert!(!ok(t, u), "{t:?} {u:?}");
        }
        assert!(!ok(&"a".repeat(MAX_TITLE_BYTES + 1), "x://y"));
        assert!(!ok("t", &format!("x://{}", "a".repeat(MAX_URL_BYTES))));
    }

    #[test]
    fn unsupported_is_never_ok() {
        assert!(matches!(
            UnsupportedAppShortcuts.install(&ShortcutSpec {
                title: "t",
                url: "x://y"
            }),
            Err(AppShortcutsError::Unsupported(_))
        ));
    }
}
