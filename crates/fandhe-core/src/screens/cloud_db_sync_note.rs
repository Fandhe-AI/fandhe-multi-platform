//! 型サンプル「iCloud データベース同期」。入力欄 + 「iCloud に保存」→ プライベートデータベースの
//! 1 レコードへ書き、「iCloud から読む」→ サーバーから読み直して表示する 1 画面。
//! `FANDHE_PROXY_APP=cloud_db_sync_note` で選ばれ、`fandhe-cap-cloud-db-sync` の `driver` が
//! [`take_request`] で要求を観測し [`finish`] で結果を注入する（端末依存はゼロ）。
//!
//! 読んだ値は表示のためだけに持ち、次の「読む」で必ずサーバーから取り直す。起動時には読まない。
//!
//! ```text
//! Idle --保存/読む--> Requested(op), generation += 1
//!   --effect が take_request で観測 → mark_running--> Running
//!   --finish（世代が一致する完了のみ反映）--> Idle + 結果表示
//! ```

use crate::{Screen, WidgetId};

const SAVE_BUTTON_ID: WidgetId = WidgetId::from_raw(1);
const FETCH_BUTTON_ID: WidgetId = WidgetId::from_raw(2);

/// 画面タイトル。
pub const TITLE: &str = "iCloud データベース同期";
/// 画面の説明。
pub const NOTE: &str =
    "iCloud のプライベートデータベースの 1 件に文字列を保存し、サーバーから読み直します";
/// 入力が空のまま保存しようとしたときの案内。
pub const EMPTY_INPUT_STATUS: &str = "保存する文字列を入力してください";
/// 処理中の案内。
pub const RUNNING_STATUS: &str = "iCloud と通信中…";
/// 保存に成功したときの案内。
pub const SAVED_STATUS: &str = "保存しました。「iCloud から読む」でサーバーの値を確かめられます";
/// レコードがまだ無いときの案内（失敗ではない）。
pub const NO_RECORD_STATUS: &str = "まだ保存されていません";
/// 読んだ値の接頭辞。
pub const FETCHED_PREFIX: &str = "iCloud の値: ";
/// 非対応のときの案内。
pub const UNSUPPORTED_STATUS: &str = "この端末では使えません";
/// iCloud にサインインしていないときの案内。
pub const NO_ACCOUNT_STATUS: &str =
    "iCloud にサインインしていません。設定アプリでサインインしてください";
/// 制限されているときの案内。
pub const RESTRICTED_STATUS: &str = "iCloud の利用が制限されています（スクリーンタイム・管理設定）";
/// アカウントの状態を確かめられなかったときの案内。
pub const UNDETERMINED_STATUS: &str = "iCloud アカウントの状態を確かめられませんでした";
/// 一時的に使えないときの案内。
pub const TEMPORARILY_UNAVAILABLE_STATUS: &str =
    "iCloud が一時的に使えません。設定アプリで iCloud の状態を確かめてください";
/// 入力が上限を超えたときの案内。
pub const INVALID_INPUT_STATUS: &str = "1000 バイト以内の文字列を入力してください";
/// 競合したときの案内。
pub const CONFLICT_STATUS: &str =
    "別の端末で先に変わっていました。「iCloud から読む」で今の値を確かめてください";
/// 期限切れのときの案内。
pub const TIMEOUT_STATUS: &str = "応答がありませんでした";
/// それ以外の失敗の案内。
pub const FAILED_STATUS: &str = "iCloud に保存・取得できませんでした";

/// effect ドライバへ渡す操作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// 入力欄の文字列（前後の空白を除いたもの）を保存する。
    Save(String),
    /// サーバーから読む。
    Fetch,
}

/// 操作の進行状態。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Phase {
    /// 未操作・前回の操作が完了済み。
    #[default]
    Idle,
    /// ボタンが押され、effect ドライバへまだ渡していない。
    Requested(Op),
    /// effect ドライバが OS を呼んでいる最中（[`mark_running`] 済み）。
    Running,
}

/// 失敗の種別（機能 crate の `CloudDbError` から写す責務は effect 側）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// 非対応。
    Unsupported,
    /// iCloud にサインインしていない。
    NoAccount,
    /// 制限されている。
    Restricted,
    /// アカウントの状態を確かめられない。
    CouldNotDetermine,
    /// 一時的に使えない。
    TemporarilyUnavailable,
    /// 入力が上限を超えた。
    InvalidInput,
    /// 保存の間にサーバーの版が変わった。
    Conflict,
    /// 期限切れ。
    Timeout,
    /// それ以外。
    Failed,
}

/// 操作の成功結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// 保存した。
    Saved,
    /// 読んだ（レコードが無ければ `None`）。
    Fetched(Option<String>),
}

/// iCloud データベース同期の画面の状態。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CloudDbNoteState {
    /// 入力欄の現在値。
    pub input: String,
    /// 操作の進行状態。
    pub phase: Phase,
    /// 直近に立てた要求の世代番号。完了通知が「今の要求」を指しているかの照合に使う。
    pub generation: u64,
    /// 案内文言（通常色）。
    pub status: String,
    /// 失敗理由（`TextRole::Error` で表示）。成功時は空。
    pub error: String,
}

/// 入力欄の表示値（`Screen::text_field` の getter）。
pub fn get_input(state: &CloudDbNoteState) -> String {
    state.input.clone()
}

/// 入力欄の入力を反映する（`Screen::text_field` の setter）。
pub fn set_input(state: &mut CloudDbNoteState, value: String) {
    state.input = value;
}

fn request(state: &mut CloudDbNoteState, op: Op) {
    state.phase = Phase::Requested(op);
    state.generation = state.generation.wrapping_add(1);
    state.status = String::new();
    state.error = String::new();
}

/// 「iCloud に保存」のハンドラ。処理中・空白だけの入力では要求を立てない。
pub fn save(state: &mut CloudDbNoteState) {
    if state.phase != Phase::Idle {
        return;
    }
    let text = state.input.trim();
    if text.is_empty() {
        state.status = EMPTY_INPUT_STATUS.to_string();
        state.error = String::new();
        return;
    }
    let text = text.to_string();
    request(state, Op::Save(text));
}

/// 「iCloud から読む」のハンドラ。処理中は何もしない。
pub fn fetch(state: &mut CloudDbNoteState) {
    if state.phase == Phase::Idle {
        request(state, Op::Fetch);
    }
}

/// effect ドライバが未発送の要求を観測する（状態は変えない）。戻り値は（世代, 操作）。
pub fn take_request(state: &CloudDbNoteState) -> Option<(u64, Op)> {
    match &state.phase {
        Phase::Requested(op) => Some((state.generation, op.clone())),
        _ => None,
    }
}

/// 処理中（`Running`）へ進める。`Requested` 以外では何もしない。
pub fn mark_running(state: &mut CloudDbNoteState) {
    if matches!(state.phase, Phase::Requested(_)) {
        state.phase = Phase::Running;
        state.status = RUNNING_STATUS.to_string();
    }
}

/// 失敗の表示文言。
pub fn failure_text(f: Failure) -> &'static str {
    match f {
        Failure::Unsupported => UNSUPPORTED_STATUS,
        Failure::NoAccount => NO_ACCOUNT_STATUS,
        Failure::Restricted => RESTRICTED_STATUS,
        Failure::CouldNotDetermine => UNDETERMINED_STATUS,
        Failure::TemporarilyUnavailable => TEMPORARILY_UNAVAILABLE_STATUS,
        Failure::InvalidInput => INVALID_INPUT_STATUS,
        Failure::Conflict => CONFLICT_STATUS,
        Failure::Timeout => TIMEOUT_STATUS,
        Failure::Failed => FAILED_STATUS,
    }
}

/// 結果を反映する。現在の世代と一致しない、または `Idle` で届いた完了は無視する。
pub fn finish(state: &mut CloudDbNoteState, generation: u64, result: Result<Outcome, Failure>) {
    if state.phase == Phase::Idle || state.generation != generation {
        return;
    }
    state.phase = Phase::Idle;
    state.status = String::new();
    state.error = String::new();
    match result {
        Ok(Outcome::Saved) => state.status = SAVED_STATUS.to_string(),
        Ok(Outcome::Fetched(Some(t))) => state.status = format!("{FETCHED_PREFIX}{t}"),
        Ok(Outcome::Fetched(None)) => state.status = NO_RECORD_STATUS.to_string(),
        Err(f) => state.error = failure_text(f).to_string(),
    }
}

/// 案内文言（`DynamicText` の `get`）。
pub fn status_text(state: &CloudDbNoteState) -> String {
    state.status.clone()
}

/// 失敗時の案内文言（`TextRole::Error` として描画される）。
pub fn error_text(state: &CloudDbNoteState) -> String {
    state.error.clone()
}

/// 画面を組み立てる。処理中の押下は [`save`]・[`fetch`] が無視する。
pub fn current_screen(_state: &CloudDbNoteState) -> Screen<CloudDbNoteState> {
    Screen::new(TITLE)
        .text(NOTE)
        .text_field("保存する文字列", get_input, set_input)
        .dynamic_text(status_text)
        .error_text(error_text)
        .button(SAVE_BUTTON_ID, "iCloud に保存", save)
        .button(FETCH_BUTTON_ID, "iCloud から読む", fetch)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::click_button;

    fn running(op: fn(&mut CloudDbNoteState)) -> CloudDbNoteState {
        let mut s = CloudDbNoteState {
            input: "メモ".into(),
            ..Default::default()
        };
        op(&mut s);
        mark_running(&mut s);
        s
    }

    #[test]
    fn startup_does_not_request() {
        assert_eq!(take_request(&CloudDbNoteState::default()), None);
    }

    #[test]
    fn save_trims_and_rejects_blank() {
        let mut s = CloudDbNoteState {
            input: "  メモ ".into(),
            ..Default::default()
        };
        save(&mut s);
        assert_eq!(take_request(&s), Some((1, Op::Save("メモ".into()))));
        // 前の失敗の文言は残さない。
        let mut s = CloudDbNoteState {
            input: " ".into(),
            error: "前の失敗".into(),
            ..Default::default()
        };
        save(&mut s);
        assert_eq!(take_request(&s), None);
        assert_eq!(s.status, EMPTY_INPUT_STATUS);
        assert_eq!(s.error, "");
    }

    #[test]
    fn buttons_are_noop_while_in_flight() {
        let mut s = running(fetch);
        assert_eq!(take_request(&s), None);
        save(&mut s);
        fetch(&mut s);
        assert_eq!(s.phase, Phase::Running);
        assert_eq!(s.generation, 1);
        assert_eq!(s.status, RUNNING_STATUS);
    }

    #[test]
    fn stale_generation_and_idle_completions_are_ignored() {
        let mut s = running(fetch);
        finish(&mut s, 99, Ok(Outcome::Saved));
        assert_eq!(s.phase, Phase::Running);
        let mut idle = CloudDbNoteState::default();
        finish(&mut idle, 0, Ok(Outcome::Saved));
        assert_eq!(idle.status, "");
    }

    #[test]
    fn outcomes_are_distinct() {
        let mut s = running(save);
        finish(&mut s, 1, Ok(Outcome::Saved));
        assert_eq!((s.status.as_str(), s.error.as_str()), (SAVED_STATUS, ""));
        let mut s = running(fetch);
        finish(&mut s, 1, Ok(Outcome::Fetched(Some("x".into()))));
        assert_eq!(s.status, format!("{FETCHED_PREFIX}x"));
        let mut s = running(fetch);
        finish(&mut s, 1, Ok(Outcome::Fetched(None)));
        assert_eq!(
            (s.status.as_str(), s.error.as_str()),
            (NO_RECORD_STATUS, "")
        );
    }

    #[test]
    fn every_failure_is_an_error_with_its_own_text() {
        let all = [
            Failure::Unsupported,
            Failure::NoAccount,
            Failure::Restricted,
            Failure::CouldNotDetermine,
            Failure::TemporarilyUnavailable,
            Failure::InvalidInput,
            Failure::Conflict,
            Failure::Timeout,
            Failure::Failed,
        ];
        let mut seen = std::collections::HashSet::new();
        for f in all {
            let mut s = running(fetch);
            finish(&mut s, 1, Err(f));
            assert_eq!(s.phase, Phase::Idle);
            assert_eq!(s.status, "");
            assert_eq!(s.error, failure_text(f));
            assert!(seen.insert(failure_text(f)), "{f:?}");
        }
    }

    #[test]
    fn buttons_request_ops() {
        let mut s = CloudDbNoteState {
            input: "a".into(),
            ..Default::default()
        };
        assert!(click_button(&current_screen(&s), "iCloud に保存", &mut s));
        assert_eq!(take_request(&s), Some((1, Op::Save("a".into()))));
        let mut s = CloudDbNoteState::default();
        assert!(click_button(&current_screen(&s), "iCloud から読む", &mut s));
        assert_eq!(take_request(&s), Some((1, Op::Fetch)));
    }
}
