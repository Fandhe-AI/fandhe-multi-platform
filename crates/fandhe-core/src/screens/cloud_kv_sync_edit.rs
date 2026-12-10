//! 型サンプル「iCloud キー値同期」。固定の 1 キーへ文字列を保存・読み出しし、他の端末からの変更の通知を表示する 1 画面。
//! `FANDHE_PROXY_APP=cloud_kv_sync_edit` で選ばれ、`fandhe-cap-cloud-kv-sync` の `driver.rs` が
//! [`take_request`] で要求を観測し [`finish`]・[`apply_change`] で結果を注入する。
//!
//! 値は読むたびに OS から取り、画面に写しを持たない（表示は直近に読んだ値）。外部変更は通知を写すだけで、
//! 値の読み直しは利用者の操作で行う。

use crate::{Screen, WidgetId};

const SAVE_BUTTON_ID: WidgetId = WidgetId::from_raw(1);
const READ_BUTTON_ID: WidgetId = WidgetId::from_raw(2);

/// 保存・読み出しに使うキー（全端末の同じアプリで共有される）。
pub const SAMPLE_KEY: &str = "fandhe.sample.text";
/// 入力欄のラベル。
pub const INPUT_LABEL: &str = "値";
/// 保存ボタンのラベル。
pub const SAVE_LABEL: &str = "保存";
/// 読み出しボタンのラベル。
pub const READ_LABEL: &str = "読み出し";
/// 保存の完了の案内（他端末への反映は即時ではない）。
pub const SAVED_STATUS: &str = "保存しました（他の端末への反映は数分かかることがあります）";
/// 読み出しの完了の案内。
pub const READ_STATUS: &str = "読み出しました";
/// 未保存のときの値の表示。
pub const NO_VALUE: &str = "（未保存）";
/// 非対応のときの案内。
pub const UNSUPPORTED_STATUS: &str = "この環境では iCloud のキー値同期を使えません";
/// 同期を始められないときの案内（`synchronize()` が false）。
pub const SYNC_FAILED_STATUS: &str =
    "iCloud と同期できません（アプリに iCloud の Key-value storage の設定が無い可能性があります）";
/// 値が文字列でないときの案内。
pub const NOT_TEXT_STATUS: &str = "このキーには文字列以外の値が入っています";
/// 失敗時の案内の接頭辞。
pub const FAILED_PREFIX: &str = "失敗しました: ";

/// 外部変更の理由（OS の `NSUbiquitousKeyValueStoreChangeReasonKey`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    /// 他の端末の変更がサーバーから届いた。
    Server,
    /// 初回の同期。
    InitialSync,
    /// 容量の上限を超え、書き込みが同期されなかった。
    QuotaViolation,
    /// iCloud のアカウントが変わり、値が置き換わった。
    AccountChange,
    /// 理由が読めない。
    Unknown,
}

/// 画面へ渡す外部変更 1 件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeView {
    /// 理由。
    pub kind: ChangeKind,
    /// 変わったキーの数。
    pub key_count: usize,
    /// [`SAMPLE_KEY`] を含むか。
    pub includes_sample: bool,
}

/// 失敗の種別。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// 非対応。
    Unsupported,
    /// 同期を始められない。
    SyncFailed,
    /// 値が文字列でない。
    NotText,
    /// それ以外（表示用の固定文言）。
    Failed(String),
}

/// effect ドライバへ渡す操作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// [`SAMPLE_KEY`] へ文字列を保存する。
    Save(String),
    /// [`SAMPLE_KEY`] の値を読む。
    Read,
}

/// 操作の結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Done {
    /// 保存した。
    Saved,
    /// 読んだ値（未保存は `None`）。
    Read(Option<String>),
}

/// effect ドライバへ渡す要求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// [`finish`] へそのまま渡す世代番号。
    pub generation: u64,
    /// 操作。
    pub op: Op,
}

/// 画面の状態。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CloudKvSyncEditState {
    /// 入力欄の文字列。
    pub input: String,
    /// effect ドライバへまだ渡していない操作。
    pub pending: Option<Op>,
    /// 直近の要求の世代番号。
    pub generation: u64,
    /// 直近に読んだ値（未読は `None`、未保存は `Some(None)`）。
    pub value: Option<Option<String>>,
    /// 案内文言。
    pub status: String,
    /// 失敗理由（`TextRole::Error`）。
    pub error: String,
    /// 直近の外部変更の表示。
    pub change: String,
}

fn request(state: &mut CloudKvSyncEditState, op: Op) {
    if state.pending.is_some() {
        return;
    }
    state.pending = Some(op);
    state.generation = state.generation.wrapping_add(1);
    state.status.clear();
    state.error.clear();
}

/// 保存ボタンのハンドラ。要求中は no-op。
pub fn save(state: &mut CloudKvSyncEditState) {
    let value = state.input.clone();
    request(state, Op::Save(value));
}

/// 読み出しボタンのハンドラ。要求中は no-op。
pub fn read(state: &mut CloudKvSyncEditState) {
    request(state, Op::Read);
}

/// effect ドライバが未発送の要求を観測する getter（状態は変えない）。
pub fn take_request(state: &CloudKvSyncEditState) -> Option<Request> {
    state.pending.clone().map(|op| Request {
        generation: state.generation,
        op,
    })
}

/// 結果を反映する。世代が一致しない、または要求が無いときに届いた完了は捨てる。
pub fn finish(state: &mut CloudKvSyncEditState, generation: u64, result: Result<Done, Failure>) {
    if state.pending.is_none() || state.generation != generation {
        return;
    }
    state.pending = None;
    match result {
        Ok(Done::Saved) => state.status = SAVED_STATUS.to_string(),
        Ok(Done::Read(v)) => {
            state.value = Some(v);
            state.status = READ_STATUS.to_string();
        }
        Err(Failure::Unsupported) => state.error = UNSUPPORTED_STATUS.to_string(),
        Err(Failure::SyncFailed) => state.error = SYNC_FAILED_STATUS.to_string(),
        Err(Failure::NotText) => state.error = NOT_TEXT_STATUS.to_string(),
        Err(Failure::Failed(m)) => state.error = format!("{FAILED_PREFIX}{m}"),
    }
}

/// 外部変更の通知を写す（値は読み直さない）。
pub fn apply_change(state: &mut CloudKvSyncEditState, change: ChangeView) {
    let reason = match change.kind {
        ChangeKind::Server => "他の端末の変更が届きました",
        ChangeKind::InitialSync => "初回の同期が済みました",
        ChangeKind::QuotaViolation => "容量の上限を超えたため同期されませんでした",
        ChangeKind::AccountChange => "iCloud のアカウントが変わり、値が置き換わりました",
        ChangeKind::Unknown => "理由の分からない変更が届きました",
    };
    let sample = if change.includes_sample {
        "。このキーを含みます（読み出しで最新の値を表示）"
    } else {
        ""
    };
    state.change = format!("{reason}（キー {} 件）{sample}", change.key_count);
}

/// 入力欄の getter。
pub fn get_input(state: &CloudKvSyncEditState) -> String {
    state.input.clone()
}

/// 入力欄の setter。
pub fn set_input(state: &mut CloudKvSyncEditState, value: String) {
    state.input = value;
}

/// 値の行。未読のときは空。
pub fn value_text(state: &CloudKvSyncEditState) -> String {
    match &state.value {
        None => String::new(),
        Some(v) => format!("保存されている値: {}", v.as_deref().unwrap_or(NO_VALUE)),
    }
}

fn status_text(state: &CloudKvSyncEditState) -> String {
    state.status.clone()
}

fn error_text(state: &CloudKvSyncEditState) -> String {
    state.error.clone()
}

fn change_text(state: &CloudKvSyncEditState) -> String {
    state.change.clone()
}

/// 画面を組み立てる。要求中はボタンを出さない。
pub fn current_screen(state: &CloudKvSyncEditState) -> Screen<CloudKvSyncEditState> {
    let screen = Screen::new("iCloud キー値同期")
        .text(format!(
            "キー {SAMPLE_KEY} の文字列を、同じ iCloud アカウントの端末と同期します"
        ))
        .text_field(INPUT_LABEL, get_input, set_input);
    let screen = if state.pending.is_none() {
        screen
            .button(SAVE_BUTTON_ID, SAVE_LABEL, save)
            .button(READ_BUTTON_ID, READ_LABEL, read)
    } else {
        screen
    };
    screen
        .dynamic_text(value_text)
        .dynamic_text(status_text)
        .error_text(error_text)
        .dynamic_text(change_text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::click_button;

    fn clicked(label: &str, input: &str) -> CloudKvSyncEditState {
        let mut s = CloudKvSyncEditState {
            input: input.to_string(),
            ..Default::default()
        };
        assert!(click_button(&current_screen(&s), label, &mut s));
        s
    }

    #[test]
    fn save_requests_input_and_hides_buttons() {
        let s = clicked(SAVE_LABEL, "abc");
        let r = take_request(&s).expect("要求");
        assert_eq!(r.op, Op::Save("abc".into()));
        let mut s2 = s.clone();
        assert!(!click_button(&current_screen(&s), READ_LABEL, &mut s2));
    }

    #[test]
    fn read_result_is_shown_and_missing_is_not_empty_string() {
        let mut s = clicked(READ_LABEL, "");
        let g = take_request(&s).expect("要求").generation;
        finish(&mut s, g, Ok(Done::Read(None)));
        assert_eq!(value_text(&s), format!("保存されている値: {NO_VALUE}"));
        assert_eq!(take_request(&s), None);
        let mut s = clicked(READ_LABEL, "");
        let g = s.generation;
        finish(&mut s, g, Ok(Done::Read(Some("x".into()))));
        assert_eq!(value_text(&s), "保存されている値: x");
    }

    #[test]
    fn failures_are_errors_not_success() {
        for (f, want) in [
            (Failure::Unsupported, UNSUPPORTED_STATUS.to_string()),
            (Failure::SyncFailed, SYNC_FAILED_STATUS.to_string()),
            (Failure::NotText, NOT_TEXT_STATUS.to_string()),
            (Failure::Failed("x".into()), format!("{FAILED_PREFIX}x")),
        ] {
            let mut s = clicked(SAVE_LABEL, "v");
            let g = s.generation;
            finish(&mut s, g, Err(f));
            assert_eq!(s.error, want);
            assert_eq!(s.status, "");
            assert_eq!(s.value, None);
        }
    }

    #[test]
    fn stale_completion_is_dropped() {
        let mut s = clicked(SAVE_LABEL, "v");
        let before = s.clone();
        let g = s.generation.wrapping_add(1);
        finish(&mut s, g, Ok(Done::Saved));
        assert_eq!(s, before);
    }

    #[test]
    fn quota_change_is_reported() {
        let mut s = CloudKvSyncEditState::default();
        apply_change(
            &mut s,
            ChangeView {
                kind: ChangeKind::QuotaViolation,
                key_count: 1,
                includes_sample: true,
            },
        );
        assert!(s.change.contains("容量の上限"), "{}", s.change);
        assert!(s.change.contains("このキーを含みます"), "{}", s.change);
    }
}
