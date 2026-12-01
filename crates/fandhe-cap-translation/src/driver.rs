//! Phase 11（親 #115）型サンプル「端末内翻訳」（Issue #535）の effect ドライバ。
//! `fandhe_core::screens::translation`（端末依存ゼロ）の要求を観測し、ワーカースレッドで
//! `crate::contract::TextTranslator` を呼んで `CompletionSender` 経由で結果を返す
//! （`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から `fn(&S, &CompletionSender<S>)` として
//! 呼ばれる契約、`app::EffectFn` 参照）。契約（結果の種類・期限・守る範囲）の SSOT は
//! `crate::contract`（`TextTranslator` の doc）。
//!
//! # Web（wasm32）
//!
//! 本 crate の `web.rs`（#1513 で `fandhe-web-dom` から移した）を、公開入口の [`begin_translation`] / [`poll_translation`] /
//! [`discard_translation`] と、DOM 出力の画面用の同名の wasm32 版 `translation_effect`（`fandhe_platform_web::Applier` を受け取る）が使う。
//! 両者は slot と翻訳器を共有しない（要求ごとに作って捨てるため）。ネイティブ版の effect は `Instant::now()`（wasm32 で panic する）を
//! 使うため wasm32 では外す（`contract` の「Web（wasm32）」）。
//!
//! # OS 別の分担（dispatch は #535 で最終形。後続の子は自分の OS のモジュールだけを埋める）
//!
//! - macOS: `crate::apple::AppleTextTranslator`（#535）
//! - iOS: `crate::ios`（#536。macOS と共用の `AppleTextTranslator` を返す）
//! - Android: `crate::android`（#537。`android.view.translation`）
//! - Web: 本 crate の `web.rs`（#539。Translator API。上の「Web（wasm32）」）
//! - Windows・Linux: `UnsupportedTextTranslator` 固定（ダミーの成功実装へは倒さない）
//!
//! # 期限（契約表 3）
//!
//! 期限は本ドライバだけが持つ。起点は要求を観測した時の `Instant`（単調時計）。毎フレーム、
//! 処理中で結果が未着のとき `elapsed >= deadline` なら `Timeout` を確定してスロットを空にし、
//! まだなら `poll_and_finish` の再描画予約（`POLL_INTERVAL`）で次の判定に回る。要求の追跡は
//! `request_slot::RequestSlot`（pull 型）。確定後に
//! ワーカーが返す結果は画面側の世代・状態照合（`finish_translate`）で捨てられる。ワーカー自身も
//! 期限超過を `Timeout` にし、期限後に届いた成功を成功として扱わない。

use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Mutex;
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

use crate::contract::{
    EMPTY, INTERRUPTED, LANGUAGE_UNSUPPORTED, NOT_INSTALLED, TIMEOUT, TextTranslator,
};
#[cfg(not(target_arch = "wasm32"))]
use crate::contract::{TRANSLATE_DEADLINE, check_result, validate_request};
use crate::error::TranslationError;
use fandhe_core::screens::translation::TranslateFailure;
#[cfg(not(target_arch = "wasm32"))]
use fandhe_core::screens::translation::{
    SOURCE_LANG, SOURCE_TEXT, TranslatePhase, TranslationState, finish_translate, mark_running,
    take_request,
};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;
#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::request_slot::{POLL_INTERVAL, RequestSlot, poll_and_finish};

const FAILED_MESSAGE: &str = "翻訳できませんでした";

/// 現在のプラットフォームに応じた `TextTranslator` 実装を返す（dispatch の最終形）。
fn platform() -> Arc<dyn TextTranslator> {
    #[cfg(target_os = "macos")]
    {
        Arc::new(crate::apple::AppleTextTranslator)
    }
    #[cfg(target_os = "ios")]
    {
        crate::ios::implementation()
    }
    #[cfg(target_os = "android")]
    {
        crate::android::implementation()
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "android")))]
    {
        Arc::new(crate::contract::UnsupportedTextTranslator)
    }
}

/// ドライバの可変状態。要求の追跡（二重発送防止・完了照合・再生成時の破棄）は
/// [`RequestSlot`] に任せ、ここは翻訳固有の期限の起点だけを持つ。テストが並列で干渉しない
/// よう static から切り出して引数で渡す（`poll_and_finish` が `'static` を要るためスロットは leak）。
#[cfg(not(target_arch = "wasm32"))]
struct Session {
    slot: &'static RequestSlot<Result<String, TranslateFailure>>,
    /// 進行中の要求を観測した時刻（単調時計）。
    started: Mutex<Option<Instant>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Default for Session {
    fn default() -> Self {
        Self {
            slot: Box::leak(Box::new(RequestSlot::new())),
            started: Mutex::new(None),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
static SESSION: std::sync::OnceLock<Session> = std::sync::OnceLock::new();

/// Activity 再生成時（`android_main` の再実行）と画面（`ProxyApp`）の破棄（`on_screen_drop`、#1741）に、保留中の要求を破棄する。
/// 画面状態は `default()`（世代 0）に戻るため、保留が残ると次の「英語に訳す」が発送されず
/// 飲み込まれる。古いワーカーの結果は照合で捨てられる。走っている OS 呼び出しは止めず走り切らせる。
pub fn reset_pending_tracking() {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(s) = SESSION.get() {
        s.slot.reset();
        *s.started.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// `TranslationError` を画面の失敗種別へ写す。内部識別子・OS コード・OS の文言は画面にもログにも出さず、
/// 上記以外は固定文言にする（security.md A09）。
pub(crate) fn to_failure(e: TranslationError) -> TranslateFailure {
    match e {
        TranslationError::Unsupported => TranslateFailure::Unsupported,
        TranslationError::PermissionDenied => TranslateFailure::PermissionDenied,
        TranslationError::Internal(LANGUAGE_UNSUPPORTED) => TranslateFailure::LanguageUnsupported,
        TranslationError::Internal(NOT_INSTALLED) => TranslateFailure::NotInstalled,
        TranslationError::Internal(TIMEOUT) => TranslateFailure::Timeout,
        TranslationError::Internal(EMPTY) => TranslateFailure::Empty,
        TranslationError::Internal(INTERRUPTED) => TranslateFailure::Interrupted,
        _ => TranslateFailure::Failed(FAILED_MESSAGE.to_string()),
    }
}

/// ワーカーの本体: 入力検査 → 翻訳 → 期限・空訳文の照合。
#[cfg(not(target_arch = "wasm32"))]
fn run_worker(
    imp: &dyn TextTranslator,
    target: &str,
    started: Instant,
    deadline: Duration,
) -> Result<String, TranslateFailure> {
    validate_request(SOURCE_TEXT, SOURCE_LANG, target).map_err(to_failure)?;
    let result = imp.translate(
        SOURCE_TEXT,
        SOURCE_LANG,
        target,
        deadline.saturating_sub(started.elapsed()),
    );
    // 期限後に届いた結果は成功にしない。
    if started.elapsed() > deadline {
        return Err(TranslateFailure::Timeout);
    }
    check_result(result.map_err(to_failure)?).map_err(to_failure)
}

/// 1 フレームぶんの処理。要求の発送・期限判定・完了の画面反映を行う。
#[cfg(not(target_arch = "wasm32"))]
fn drive(
    state: &TranslationState,
    sender: &CompletionSender<TranslationState>,
    imp: &Arc<dyn TextTranslator>,
    session: &Session,
    deadline: Duration,
) {
    let slot = session.slot;
    if let Some((_, target)) = take_request(state) {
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
            .name("translation".into())
            .spawn(move || {
                let result = run_worker(&*worker_imp, target, started, deadline);
                slot.deliver(request_id, result);
            });
        if spawned.is_err() {
            slot.deliver(
                request_id,
                Err(TranslateFailure::Failed(FAILED_MESSAGE.to_string())),
            );
        }
        return;
    }
    if state.phase != TranslatePhase::Running {
        return;
    }
    let generation = state.generation;
    // 期限判定: 単調時計。確定後に届く結果は照合で捨てられる。
    let started = *session.started.lock().unwrap_or_else(|e| e.into_inner());
    if let (Some(started), Some((request_id, None))) = (started, slot.snapshot()) {
        // 判定と除去を原子的に行う。false は deliver が先に着地済み（成功を消さず後続に任せる）。
        if started.elapsed() >= deadline && slot.clear_if_pending(request_id) {
            let _ = sender.send(Box::new(move |s: &mut TranslationState| {
                finish_translate(s, generation, Err(TranslateFailure::Timeout));
            }));
            return;
        }
    }
    poll_and_finish(
        slot,
        sender,
        |_| {},
        move |s: &mut TranslationState, result| {
            finish_translate(s, generation, result);
            true
        },
    );
}

/// 入口。現在の OS に応じた [`TextTranslator`] を返す（画面の状態型に依存しないため、フレームワークの外のアプリも使える）。
/// 契約を通らず pull 型で結果を返す経路はなく、Windows・Linux は `Unsupported` 固定の実装を返す。
/// Web（wasm32）は移した後も `Unsupported` で、begin / poll を使う（`contract` の「Web（wasm32）」）。
pub fn platform_translation() -> Arc<dyn TextTranslator> {
    register_teardown();
    platform()
}

/// `registry.rs` の `effect` 区画から `translation` 画面用に配線される effect ドライバ。
/// wasm32 では同名の関数（`Applier` 版）を下に別に定義する。
#[cfg(not(target_arch = "wasm32"))]
pub fn translation_effect(state: &TranslationState, sender: &CompletionSender<TranslationState>) {
    register_teardown();
    static IMPL: std::sync::OnceLock<Arc<dyn TextTranslator>> = std::sync::OnceLock::new();
    let imp = IMPL.get_or_init(platform);
    drive(
        state,
        sender,
        imp,
        SESSION.get_or_init(Session::default),
        TRANSLATE_DEADLINE,
    );
}

/// 公開入口の要求の記録（pull 型、`RequestSlot` の facade。Web だけに置く）。
///
/// 画面と共有しない公開入口だけの slot（`consumer-app-structure.md` §8.2 の例外）。ホストのテストでも slot の扱いを
/// 確かめるため、`test` でもコンパイルする。
#[cfg(any(target_arch = "wasm32", test))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) mod bridge {
    use crate::contract::BUSY;
    use crate::error::TranslationError;
    use fandhe_runtime::request_slot::{PublicEntry, RequestSlot, SlotOwner};

    /// 公開入口の結果。`poll_translation` がそのまま返す。
    pub(crate) type Outcome = Result<String, TranslationError>;

    pub(crate) static SLOT: RequestSlot<Outcome> = RequestSlot::new();
    /// 画面は slot を使わないため、`PublicEntry::begin` へ渡す画面の印は常に空。
    static NO_SCREEN: SlotOwner = SlotOwner::new();
    /// 公開入口が追う自分の分の要求（poll・discard の直列化を含む）。
    pub(crate) static PUBLIC: PublicEntry = PublicEntry::new();

    /// 開始。途中の要求と未取得の結果があれば `Err(Internal(BUSY))`。登録できたら `start` でブラウザへ依頼し、
    /// 依頼自体の失敗は slot と印を空けて返す（結果は届かない）。ホストのテストが差し替えるため、呼び出しを引数で受ける。
    pub(crate) fn begin_public(
        start: impl FnOnce(u64) -> Result<(), TranslationError>,
    ) -> Result<u64, TranslationError> {
        let request_id = PUBLIC
            .begin(&SLOT, &NO_SCREEN)
            .ok_or(TranslationError::Internal(BUSY))?;
        if let Err(e) = start(request_id) {
            PUBLIC.abort(&SLOT, request_id);
            return Err(e);
        }
        Ok(request_id)
    }

    /// 要求が確定したときに呼ぶ。まだ公開側が追っている要求なら結果を置き、discard 済みなら置かずに slot を空ける
    /// （訳文を結果の外に残さない）。
    pub(crate) fn settle_public(request_id: u64, outcome: Outcome) {
        if PUBLIC.owner().current() == request_id {
            SLOT.deliver(request_id, outcome);
        } else {
            SLOT.clear(request_id);
        }
    }
}

/// Web の公開入口。`text` を `source` から `target` へ 1 回訳す要求を出し、要求 id を返す（`contract` の「Web（wasm32）」）。
/// 最初に [`crate::validate_request`] を通す（不正は `Err(InvalidInput)`）。secure context の外・`Translator` が無い →
/// `Err(Unsupported)`、公開入口の要求が途中 → `Err(Internal(BUSY))`、`availability()` の同期例外 → `Err(Internal("translation"))`
/// （どれも結果は届かない）。結果は [`poll_translation`] で 1 度だけ受け取る。
/// wasm32 以外は `Err(Unsupported)`（同期の [`platform_translation`] を使う）。
pub fn begin_translation(text: &str, source: &str, target: &str) -> Result<u64, TranslationError> {
    register_teardown();
    #[cfg(target_arch = "wasm32")]
    {
        use crate::contract::BUSY;
        use crate::web::{self, Key};
        crate::contract::validate_request(text, source, target)?;
        // 取り消した要求も、Promise が確定して `Translator` を壊すまでは busy。
        if web::is_running(Key::Public, None) {
            return Err(TranslationError::Internal(BUSY));
        }
        bridge::begin_public(|id| {
            web::start(Key::Public, id, text, source, target, move |r| {
                bridge::settle_public(id, r);
                fandhe_runtime::request_repaint();
            })
        })
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = (text, source, target);
        Err(TranslationError::Unsupported)
    }
}

/// [`begin_translation`] の結果を 1 度だけ受け取る。未確定・未知の id・取得済み・discard 済みは `None`。
/// 結果の写像は `contract` の写像表の Web の列（期限切れは `Internal(TIMEOUT)`、`pagehide` は `Internal(INTERRUPTED)`）。
/// wasm32 以外は常に `None`。
pub fn poll_translation(request_id: u64) -> Option<Result<String, TranslationError>> {
    register_teardown();
    #[cfg(target_arch = "wasm32")]
    {
        bridge::PUBLIC.poll(&bridge::SLOT, request_id, || {
            Err(TranslationError::Internal("translation"))
        })
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = request_id;
        None
    }
}

/// [`begin_translation`] の要求を捨て、途中なら `abort()` で取り消して `Translator` を壊す。捨てたら `true`。
/// Promise が確定するまで次の begin は busy で、確定した結果は id で照合して捨てる。wasm32 以外は常に `false`。
pub fn discard_translation(request_id: u64) -> bool {
    register_teardown();
    #[cfg(target_arch = "wasm32")]
    {
        let hit = bridge::PUBLIC.discard(&bridge::SLOT, request_id);
        if hit {
            crate::web::cancel(crate::web::Key::Public, request_id);
        }
        hit
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = request_id;
        false
    }
}

/// DOM 出力の画面（`fandhe-web-dom` の `demo.rs`）用の effect ドライバ（Web 版、`contract` の「Web（wasm32）」）。
/// 挙動は移す前の `fandhe-web-dom` と同じ: 要求 1 件ごとに 1 回だけ固定の原文を訳先へ訳し、結果を画面へ書き戻す。
/// マウント破棄でそのマウントの要求を止める（`on_mount_release`）。
#[cfg(target_arch = "wasm32")]
pub fn translation_effect(
    state: &fandhe_core::screens::translation::TranslationState,
    applier: &fandhe_platform_web::Applier<fandhe_core::screens::translation::TranslationState>,
) {
    register_teardown();
    use crate::web::{self, Key};
    use fandhe_core::screens::translation::{
        SOURCE_LANG, SOURCE_TEXT, finish_translate, mark_running, take_request,
    };

    fandhe_platform_web::on_mount_release("translation", web::release_mount);
    let mount = applier.mount_id();
    let Some((g, tag)) = take_request(state) else {
        return;
    };
    // DOM の effect はマイクロタスクへ遅らせて走るため、同じ世代を観測し直す。発送済みなら始めない。
    if web::is_running(Key::Mount(mount), Some(g)) {
        return;
    }
    // 前の世代の要求は止める（移す前と同じ）。
    web::release_mount(mount);
    applier.apply(mark_running);
    let post = move |a: fandhe_platform_web::Applier<_>, r: Result<String, TranslationError>| {
        let r = r.map_err(to_failure);
        wasm_bindgen_futures::spawn_local(
            async move { a.apply(move |s| finish_translate(s, g, r)) },
        );
    };
    let a = applier.clone();
    if let Err(e) = web::start(
        Key::Mount(mount),
        g,
        SOURCE_TEXT,
        SOURCE_LANG,
        tag,
        move |r| post(a, r),
    ) {
        post(applier.clone(), Err(e));
    }
}

/// 画面の破棄と Android の再生成時の破棄を登録表（`fandhe_runtime::teardown`）へ登録する（Issue #1453・#1741）。
/// 公開の入口・effect・公開型のメソッドの先頭で呼ぶ。初めて使われたときに登録され、2 回目以降は何もしない。
pub(crate) fn register_teardown() {
    let t = fandhe_runtime::teardown::Teardown::new("translation")
        .on_screen_drop(crate::reset_pending_tracking);
    #[cfg(target_os = "android")]
    let t = t.on_android_recreate(crate::reset_pending_tracking);
    fandhe_runtime::teardown::register(t);
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use fandhe_core::screens::translation::{TargetLang, request_translate};
    use fandhe_runtime::RepaintWaker;

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: Duration) {}
    }
    use crate::contract::UnsupportedTextTranslator;
    use std::sync::mpsc;

    type Rx = mpsc::Receiver<fandhe_runtime::Completion<TranslationState>>;

    fn channel() -> (CompletionSender<TranslationState>, Rx) {
        let (tx, rx) = mpsc::channel();
        (CompletionSender::new(tx, Arc::new(NoopWaker)), rx)
    }

    /// 指定の結果を返し、`sleep` だけ待つフェイク。受け取った訳先を記録する。
    struct Fake {
        result: fn() -> Result<String, TranslationError>,
        sleep: Duration,
        seen: Mutex<Vec<String>>,
    }
    impl TextTranslator for Fake {
        fn translate(
            &self,
            _: &str,
            _: &str,
            target: &str,
            _: Duration,
        ) -> Result<String, TranslationError> {
            self.seen.lock().unwrap().push(target.to_string());
            std::thread::sleep(self.sleep);
            (self.result)()
        }
    }

    fn fake_with(result: fn() -> Result<String, TranslationError>, sleep: Duration) -> Arc<Fake> {
        Arc::new(Fake {
            result,
            sleep,
            seen: Mutex::new(Vec::new()),
        })
    }

    fn fake(result: fn() -> Result<String, TranslationError>) -> Arc<dyn TextTranslator> {
        fake_with(result, Duration::ZERO)
    }

    /// フレームを回して届いた完了を適用する。`Running` を抜けるか 5 秒で打ち切る。
    fn pump(
        state: &mut TranslationState,
        sender: &CompletionSender<TranslationState>,
        rx: &Rx,
        imp: &Arc<dyn TextTranslator>,
        session: &Session,
        deadline: Duration,
    ) {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            drive(state, sender, imp, session, deadline);
            while let Ok(c) = rx.try_recv() {
                c(state);
            }
            if !matches!(
                state.phase,
                TranslatePhase::Requested | TranslatePhase::Running
            ) || Instant::now() > end
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// 要求を立ててフレームを回し、完了まで適用した状態を返す。
    fn run(imp: Arc<dyn TextTranslator>) -> TranslationState {
        let (sender, rx) = channel();
        let session = Session::default();
        let mut state = TranslationState::default();
        request_translate(&mut state, TargetLang::English);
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

    fn failed(s: &TranslationState) -> &TranslateFailure {
        match &s.phase {
            TranslatePhase::Failed(f) => f,
            p => panic!("失敗のはず: {p:?}"),
        }
    }

    #[test]
    fn no_request_does_nothing() {
        let (sender, rx) = channel();
        let imp = fake(|| Ok("Hi".into()));
        drive(
            &TranslationState::default(),
            &sender,
            &imp,
            &Session::default(),
            Duration::from_secs(1),
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn success_shows_translation() {
        let s = run(fake(|| Ok("Nice weather today.".into())));
        assert_eq!(
            s.phase,
            TranslatePhase::Done {
                text: "Nice weather today.".into()
            }
        );
    }

    #[test]
    fn chosen_target_reaches_implementation() {
        let f = fake_with(|| Ok("x".into()), Duration::ZERO);
        let imp: Arc<dyn TextTranslator> = f.clone();
        let (sender, rx) = channel();
        let mut state = TranslationState::default();
        request_translate(&mut state, TargetLang::Unsupported);
        pump(
            &mut state,
            &sender,
            &rx,
            &imp,
            &Session::default(),
            Duration::from_secs(30),
        );
        assert_eq!(*f.seen.lock().unwrap(), vec!["zz".to_string()]);
    }

    #[test]
    fn errors_map_to_failures() {
        type R = fn() -> Result<String, TranslationError>;
        let cases: [(R, TranslateFailure); 8] = [
            (
                || Err(TranslationError::Unsupported),
                TranslateFailure::Unsupported,
            ),
            (
                || Err(TranslationError::Internal(LANGUAGE_UNSUPPORTED)),
                TranslateFailure::LanguageUnsupported,
            ),
            (
                || Err(TranslationError::Internal(NOT_INSTALLED)),
                TranslateFailure::NotInstalled,
            ),
            (
                || Err(TranslationError::Internal(TIMEOUT)),
                TranslateFailure::Timeout,
            ),
            (
                || Err(TranslationError::Internal(EMPTY)),
                TranslateFailure::Empty,
            ),
            (
                || Err(TranslationError::PermissionDenied),
                TranslateFailure::PermissionDenied,
            ),
            (
                || Err(TranslationError::InvalidInput("translation lang")),
                TranslateFailure::Failed(FAILED_MESSAGE.into()),
            ),
            (
                || Err(TranslationError::Internal("translation")),
                TranslateFailure::Failed(FAILED_MESSAGE.into()),
            ),
        ];
        for (f, expect) in cases {
            let s = run(fake(f));
            assert_eq!(failed(&s), &expect);
        }
    }

    #[test]
    fn blank_translation_is_empty_not_success() {
        for f in [
            (|| Ok(String::new())) as fn() -> Result<String, TranslationError>,
            || Ok("  \n".into()),
        ] {
            let s = run(fake(f));
            assert_eq!(failed(&s), &TranslateFailure::Empty);
        }
    }

    #[test]
    fn internal_ids_never_reach_screen_text() {
        let s = run(fake(|| Err(TranslationError::Internal("secret os detail"))));
        let text = fandhe_core::screens::translation::error_text(&s);
        assert!(
            !text.contains("secret") && !text.contains("translation "),
            "{text}"
        );
    }

    #[test]
    fn worker_past_deadline_is_timeout() {
        let imp: Arc<dyn TextTranslator> = fake_with(|| Ok("Hi".into()), Duration::from_millis(60));
        let (sender, rx) = channel();
        let mut state = TranslationState::default();
        request_translate(&mut state, TargetLang::English);
        pump(
            &mut state,
            &sender,
            &rx,
            &imp,
            &Session::default(),
            Duration::from_millis(20),
        );
        assert_eq!(failed(&state), &TranslateFailure::Timeout);
    }

    #[test]
    fn frame_deadline_times_out_and_late_worker_result_is_ignored() {
        let imp: Arc<dyn TextTranslator> =
            fake_with(|| Ok("Hi".into()), Duration::from_millis(300));
        let (sender, rx) = channel();
        let session = Session::default();
        let mut state = TranslationState::default();
        request_translate(&mut state, TargetLang::English);
        let deadline = Duration::from_millis(30);
        pump(&mut state, &sender, &rx, &imp, &session, deadline);
        assert_eq!(failed(&state), &TranslateFailure::Timeout);
        // 遅れて届いたワーカーの結果は無視される（スロットは空・追加の完了なし）
        std::thread::sleep(Duration::from_millis(350));
        drive(&state, &sender, &imp, &session, deadline);
        assert!(rx.try_recv().is_err());
        assert_eq!(failed(&state), &TranslateFailure::Timeout);
    }

    #[test]
    fn stale_generation_completion_is_ignored() {
        let mut state = TranslationState::default();
        request_translate(&mut state, TargetLang::English);
        mark_running(&mut state);
        finish_translate(&mut state, 99, Ok("Hi".into()));
        assert_eq!(state.phase, TranslatePhase::Running);
    }

    #[test]
    fn double_drive_before_mark_applied_runs_once() {
        let (sender, rx) = channel();
        let imp = fake(|| Ok("Hi".into()));
        let session = Session::default();
        let mut state = TranslationState::default();
        request_translate(&mut state, TargetLang::English);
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

    #[test]
    fn reset_lets_a_fresh_screen_dispatch_again() {
        let (sender, rx) = channel();
        let imp = fake(|| Ok("Hi".into()));
        let session = Session::default();
        session.slot.begin();
        let mut state = TranslationState::default();
        request_translate(&mut state, TargetLang::English);
        drive(&state, &sender, &imp, &session, Duration::from_secs(30));
        assert!(rx.try_recv().is_err(), "記録が残ると飲み込まれる");
        session.slot.reset();
        drive(&state, &sender, &imp, &session, Duration::from_secs(30));
        assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok());
    }

    #[test]
    fn unsupported_impl_is_unsupported() {
        let s = run(Arc::new(UnsupportedTextTranslator));
        assert_eq!(failed(&s), &TranslateFailure::Unsupported);
    }

    #[test]
    fn interrupted_maps_to_interrupted() {
        assert_eq!(
            to_failure(TranslationError::Internal(INTERRUPTED)),
            TranslateFailure::Interrupted
        );
    }

    /// 公開入口の slot: 途中は busy、依頼の失敗は記録を残さない、discard 後の確定は捨てる。
    #[test]
    fn public_slot_round_trip() {
        use crate::contract::BUSY;
        type E = TranslationError;
        let lost = || Err(E::Internal("translation"));
        bridge::SLOT.reset();
        let failed = bridge::begin_public(|_| Err(E::Unsupported));
        assert!(matches!(failed, Err(E::Unsupported)));

        let id = bridge::begin_public(|_| Ok(())).expect("空なら始まる");
        assert!(matches!(
            bridge::begin_public(|_| Ok(())),
            Err(E::Internal(BUSY))
        ));
        assert_eq!(bridge::PUBLIC.poll(&bridge::SLOT, id, lost), None);
        bridge::settle_public(id, Err(E::Internal(TIMEOUT)));
        assert_eq!(
            bridge::PUBLIC.poll(&bridge::SLOT, id, lost),
            Some(Err(E::Internal(TIMEOUT)))
        );
        assert_eq!(bridge::PUBLIC.poll(&bridge::SLOT, id, lost), None);

        let id = bridge::begin_public(|_| Ok(())).expect("取得済みなら始まる");
        assert!(bridge::PUBLIC.discard(&bridge::SLOT, id));
        assert!(matches!(
            bridge::begin_public(|_| Ok(())),
            Err(E::Internal(BUSY))
        ));
        bridge::settle_public(id, Ok("Hi".into()));
        let next = bridge::begin_public(|_| Ok(())).expect("確定後は始まる");
        assert_eq!(bridge::PUBLIC.poll(&bridge::SLOT, id, lost), None);
        bridge::settle_public(next, Ok("Hello".into()));
        assert_eq!(
            bridge::PUBLIC.poll(&bridge::SLOT, next, lost),
            Some(Ok("Hello".to_string()))
        );
    }

    #[test]
    fn public_entry_is_unsupported_off_the_web() {
        assert!(matches!(
            begin_translation("x", "ja", "en"),
            Err(TranslationError::Unsupported)
        ));
        assert_eq!(poll_translation(1), None);
        assert!(!discard_translation(1));
    }

    #[test]
    fn fallback_platform_is_unsupported_on_linux() {
        #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "android")))]
        assert!(matches!(
            platform().translate("x", "ja", "en", Duration::ZERO),
            Err(TranslationError::Unsupported)
        ));
    }
}
