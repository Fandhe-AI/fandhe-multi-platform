//! テスト配布で確かめる小さなタップゲーム（REQ-21 / TASK-21.6）。30 秒の間、動く的をタップして点を取る。
//!
//! 規則は `rules`（純粋な関数）、ここは画面・時計・端末機能をつなぐ。使う機能は Cargo.toml の feature の 3 つだけ。
//! - haptics: 当たったら短く震わせる
//! - local-storage-kv: 最高点を保存する
//! - app-lifecycle: 背面へ移る・操作の対象でなくなったらプレイを止める（止めている間は時間を進めない）
// Android は生成される `android_main` が `no_mangle` を伴うため deny へ緩める。
#![cfg_attr(not(target_os = "android"), forbid(unsafe_code))]
#![cfg_attr(target_os = "android", deny(unsafe_code))]

pub mod rules;

use std::sync::Arc;
use std::time::Duration;

// wasm32-unknown-unknown では std の `Instant::now`・`SystemTime::now` がパニックするため、
// Web の時計（`performance.now`・`Date.now`）を使う web-time に寄せる。ほかの OS では std と同じ。
use web_time::{Instant, SystemTime, UNIX_EPOCH};

use fandhe::app::{CompletionSender, ProxyApp, ProxyAppDyn};
use fandhe::app_lifecycle::{
    platform_app_lifecycle, AppLifecycleError, LifecycleEvent, Signal, SubscriptionGuard,
};
use fandhe::haptics::{platform_haptics, HapticsError};
use fandhe::local_storage_kv::platform_local_storage_kv;
use fandhe::{egui, Axis, Node, Screen, WidgetId};

use rules::{decode_best, encode_best, Round, CELLS, COLUMNS};

/// 最高点の保存キー。
const BEST_KEY: &str = "tap-game.best";
/// 残り時間の表示を進める間隔。
const TICK: Duration = Duration::from_millis(100);
/// 購読に失敗しているとき、これより空いたフレームの間は背面にいたとみなして時間に足さない。
const MAX_GAP: Duration = Duration::from_secs(1);
/// 的のマスの印。空きのマスは同じ幅の空白にして、マスの大きさをそろえる。
const MARK: &str = "■";
const EMPTY: &str = "\u{3000}";

/// 画面の段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Title,
    Playing,
    Paused,
    Result,
}

enum Lifecycle {
    NotStarted,
    /// 購読中。drop で OS の購読を解く。
    Listening(#[allow(dead_code)] Box<dyn SubscriptionGuard>),
    /// この OS に通知が無い。
    Unsupported,
    /// 購読の開始・継続に失敗した。背面へ移っても止められないため、[`MAX_GAP`] を超える間を足さない。
    Failed,
}

/// 保存した最高点の読み取りの状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BestRead {
    Unread,
    Loaded,
    /// 読めなかった。保存すると記録を消しうるため、読めるまで書かない。回の始まり・終わりで読み直す。
    Failed,
}

/// アプリの状態。端末機能への要求は印（`*_pending`）で立て、effect が処理して下ろす。
pub struct Game {
    phase: Phase,
    round: Round,
    best: u32,
    best_read: BestRead,
    save_pending: bool,
    save_failed: bool,
    buzz_pending: bool,
    /// 時間を最後に進めた時刻。止めている間は `None`（再開したフレームから測り直す）。
    last_tick: Option<Instant>,
    seed: u64,
    lifecycle: Lifecycle,
}

impl Game {
    /// タイトルの状態で作る。`seed` は的の動きの種。
    pub fn new(seed: u64) -> Self {
        Self {
            phase: Phase::Title,
            round: Round::new(seed),
            best: 0,
            best_read: BestRead::Unread,
            save_pending: false,
            save_failed: false,
            buzz_pending: false,
            last_tick: None,
            seed,
            lifecycle: Lifecycle::NotStarted,
        }
    }

    /// いまの段。
    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// いまの回（点・残り時間・的）。
    pub fn round(&self) -> &Round {
        &self.round
    }
}

/// 新しい回を始める。種を進めて、回ごとに的の動きを変える。
pub fn start(s: &mut Game) {
    s.seed = s
        .seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    s.round = Round::new(s.seed);
    s.phase = Phase::Playing;
    s.last_tick = None;
    retry_storage(s);
}

/// 読めなかった最高点を読み直し、書けなかった最高点を書き直す印を立てる。回の始まり・終わりで呼ぶ。
fn retry_storage(s: &mut Game) {
    if s.best_read == BestRead::Failed {
        s.best_read = BestRead::Unread;
    }
    if s.save_failed {
        s.save_pending = true;
    }
}

/// 書き込みの結果を反映する。失敗は `save_failed` に残し、[`retry_storage`] で書き直す。
fn apply_save(s: &mut Game, saved: bool) {
    s.save_pending = false;
    s.save_failed = !saved;
}

/// 最高点を読んだ結果を反映する。`None` は読み取りの失敗（未保存は `Some(0)`）。
fn apply_best_read(s: &mut Game, stored: Option<u32>) {
    match stored {
        Some(best) => {
            s.best_read = BestRead::Loaded;
            s.best = s.best.max(best);
        }
        None => s.best_read = BestRead::Failed,
    }
}

/// 保存してよいか。読めていない記録を上書きしない。
fn can_save(s: &Game) -> bool {
    s.save_pending && s.best_read == BestRead::Loaded
}

/// プレイ中なら止める。
pub fn pause(s: &mut Game) {
    if s.phase == Phase::Playing {
        s.phase = Phase::Paused;
        s.last_tick = None;
    }
}

/// 止めていたプレイを再開する。
pub fn resume(s: &mut Game) {
    if s.phase == Phase::Paused {
        s.phase = Phase::Playing;
    }
}

/// マス `(row, col)` をタップする。当たれば震わせる印を立てる。
pub fn tap(s: &mut Game, (row, col): (usize, usize)) {
    if s.phase == Phase::Playing && s.round.tap(row * COLUMNS + col) {
        s.buzz_pending = true;
    }
}

/// 時刻 `now` まで時間を進める。終われば結果へ移り、最高点を超えたら保存を頼む。
pub fn tick(s: &mut Game, now: Instant) {
    if s.phase != Phase::Playing {
        return;
    }
    if let Some(last) = s.last_tick {
        let dt = now.saturating_duration_since(last);
        if !(matches!(s.lifecycle, Lifecycle::Failed) && dt > MAX_GAP) {
            s.round.advance(dt);
        }
    }
    s.last_tick = Some(now);
    if s.round.is_over() {
        s.phase = Phase::Result;
        s.last_tick = None;
        retry_storage(s);
        if s.round.score() > s.best {
            s.best = s.round.score();
            s.save_pending = true;
        }
    }
}

fn cells(s: &Game) -> Vec<Node<Game>> {
    (0..CELLS)
        .map(|i| Node::CellButton {
            label: if i == s.round.target() { MARK } else { EMPTY }.to_string(),
            row: i / COLUMNS,
            col: i % COLUMNS,
            on_click: tap,
            id: WidgetId::from_raw(100 + i as u64),
        })
        .collect()
}

fn best_line(s: &Game) -> String {
    format!("最高 {}", s.best)
}

fn storage_error(s: &Game) -> String {
    if s.best_read == BestRead::Failed {
        "最高点を読み込めません"
    } else {
        "最高点を保存できません"
    }
    .to_string()
}

/// 段ごとの画面。
pub fn screen(s: &Game) -> Screen<Game> {
    match s.phase {
        Phase::Title => Screen::new("TAP").dynamic_text(best_line).button(
            WidgetId::from_raw(1),
            "はじめる",
            start,
        ),
        Phase::Playing => Screen::new(format!("{:02}", s.round.seconds_left()))
            .dynamic_text(|s: &Game| format!("{} 点", s.round.score()))
            .list_with_axis(cells, Axis::Grid { columns: COLUMNS }),
        Phase::Paused => Screen::new("一時停止")
            .dynamic_text(|s: &Game| format!("{} 点", s.round.score()))
            .button(WidgetId::from_raw(2), "つづける", resume),
        Phase::Result => {
            let screen = Screen::new(format!("{} 点", s.round.score())).dynamic_text(best_line);
            // 空の行で余白がずれないよう、失敗したときだけ置く。
            let screen = if s.save_failed || s.best_read == BestRead::Failed {
                screen.error_text(storage_error)
            } else {
                screen
            };
            screen.button(WidgetId::from_raw(3), "もう一度", start)
        }
    }
}

fn effect(s: &Game, tx: &CompletionSender<Game>) {
    if matches!(s.lifecycle, Lifecycle::NotStarted) {
        let lifecycle = listen(tx);
        let _ = tx.send(Box::new(move |s: &mut Game| {
            // 先に届いた Signal::Failed を上書きしない。
            if matches!(s.lifecycle, Lifecycle::NotStarted) {
                s.lifecycle = lifecycle;
            }
        }));
    }
    if s.best_read == BestRead::Unread {
        let stored = platform_local_storage_kv()
            .ok()
            .and_then(|kv| kv.read(BEST_KEY).ok())
            .map(|bytes| decode_best(bytes.as_deref()));
        let _ = tx.send(Box::new(move |s: &mut Game| apply_best_read(s, stored)));
    }
    if can_save(s) {
        let saved = platform_local_storage_kv()
            .is_ok_and(|kv| kv.write(BEST_KEY, &encode_best(s.best)).is_ok());
        let _ = tx.send(Box::new(move |s: &mut Game| apply_save(s, saved)));
    }
    if s.buzz_pending {
        // 振動しない端末（シミュレーター等）の Unsupported は遊びを止めない。
        if let Err(e) = platform_haptics().tap() {
            if !matches!(e, HapticsError::Unsupported) {
                eprintln!("haptics: {e}");
            }
        }
        let _ = tx.send(Box::new(|s: &mut Game| s.buzz_pending = false));
    }
    if s.phase == Phase::Playing {
        let now = Instant::now();
        match s.last_tick.map(|last| now.saturating_duration_since(last)) {
            Some(dt) if dt < TICK => tx.request_repaint_after(TICK - dt),
            _ => {
                let _ = tx.send(Box::new(move |s: &mut Game| tick(s, now)));
            }
        }
    }
}

/// 背面へ移る・操作の対象でなくなったら [`pause`] を積む購読を始める。
fn listen(tx: &CompletionSender<Game>) -> Lifecycle {
    let tx = tx.clone();
    let on_signal = Arc::new(move |signal: Signal| match signal {
        Signal::Event(LifecycleEvent::Hidden | LifecycleEvent::Deactivated) => {
            let _ = tx.send(Box::new(pause));
        }
        Signal::Failed => {
            eprintln!("app-lifecycle: 通知元が失われた");
            let _ = tx.send(Box::new(|s: &mut Game| s.lifecycle = Lifecycle::Failed));
        }
        Signal::Event(_) => {}
    });
    match platform_app_lifecycle().start(on_signal) {
        Ok(guard) => Lifecycle::Listening(guard),
        Err(AppLifecycleError::Unsupported(_)) => Lifecycle::Unsupported,
        Err(e) => {
            eprintln!("app-lifecycle: {e}");
            Lifecycle::Failed
        }
    }
}

/// 余白・文字の大きさ・色。角は小さく、地と盤の明暗をはっきり分ける。
fn apply_style(ctx: &egui::Context) {
    use egui::{Color32, CornerRadius, FontId, Stroke, TextStyle};
    let ink = Color32::from_rgb(0x16, 0x16, 0x18);
    let paper = Color32::from_rgb(0xF4, 0xF1, 0xEA);
    let accent = Color32::from_rgb(0xFF, 0x4F, 0x1A);
    ctx.all_styles_mut(|style| {
        style.visuals = egui::Visuals::light();
        style
            .text_styles
            .insert(TextStyle::Heading, FontId::proportional(56.0));
        style
            .text_styles
            .insert(TextStyle::Body, FontId::proportional(22.0));
        style
            .text_styles
            .insert(TextStyle::Button, FontId::proportional(40.0));
        style.spacing.item_spacing = egui::vec2(12.0, 16.0);
        style.spacing.button_padding = egui::vec2(32.0, 28.0);
        let v = &mut style.visuals;
        v.panel_fill = paper;
        v.window_fill = paper;
        v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, ink);
        for w in [
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
        ] {
            w.weak_bg_fill = ink;
            w.bg_fill = ink;
            w.fg_stroke = Stroke::new(2.0_f32, accent);
            w.bg_stroke = Stroke::NONE;
            w.corner_radius = CornerRadius::same(3);
        }
        v.widgets.active.weak_bg_fill = accent;
        v.widgets.active.fg_stroke = Stroke::new(2.0_f32, ink);
    });
}

#[fandhe::main]
fn app(ctx: &egui::Context) -> Box<dyn ProxyAppDyn> {
    apply_style(ctx);
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1);
    Box::new(ProxyApp::with_screen_fn(ctx, screen, Game::new(seed)).with_effect(effect))
}

#[cfg(test)]
mod tests {
    use super::*;
    use fandhe::{click_button, click_button_at, render_headless};

    fn lines(s: &Game) -> Vec<String> {
        render_headless(&screen(s), s)
    }

    #[test]
    fn title_play_result_and_again() {
        let mut s = Game::new(3);
        s.best = 1;
        assert!(lines(&s).contains(&"# TAP".to_string()));
        assert!(click_button(&screen(&s), "はじめる", &mut s));
        assert_eq!(s.phase(), Phase::Playing);

        let t0 = Instant::now();
        tick(&mut s, t0);
        let target = s.round().target();
        // 盤は screen の 2 つ目の部品。展開順がマスの番号。
        let label = lines(&s);
        assert!(label.iter().any(|l| l.contains(MARK)));
        assert!(click_button_at(&screen(&s), &[1, target], MARK, &mut s));
        assert!(click_button_at(
            &screen(&s),
            &[1, s.round().target()],
            MARK,
            &mut s
        ));
        assert_eq!(s.round().score(), 2);
        assert!(s.buzz_pending);

        tick(&mut s, t0 + rules::ROUND);
        assert_eq!(s.phase(), Phase::Result);
        assert!(lines(&s).contains(&"# 2 点".to_string()));
        assert_eq!(s.best, 2);
        assert!(s.save_pending);

        assert!(click_button(&screen(&s), "もう一度", &mut s));
        assert_eq!(s.phase(), Phase::Playing);
        assert_eq!(s.round().score(), 0);
        assert_eq!(s.round().seconds_left(), 30);
    }

    #[test]
    fn paused_time_does_not_count() {
        let mut s = Game::new(3);
        start(&mut s);
        let t0 = Instant::now();
        tick(&mut s, t0);
        tick(&mut s, t0 + Duration::from_secs(5));
        pause(&mut s);
        tick(&mut s, t0 + Duration::from_secs(60));
        assert_eq!(s.phase(), Phase::Paused);
        resume(&mut s);
        // 再開した最初のフレームは測り直すだけで、止めていた時間を足さない。
        tick(&mut s, t0 + Duration::from_secs(100));
        tick(&mut s, t0 + Duration::from_secs(101));
        assert_eq!(s.round().seconds_left(), 24);
    }

    #[test]
    fn miss_and_lower_score_change_nothing() {
        let mut s = Game::new(3);
        s.best = 5;
        start(&mut s);
        let miss = (s.round().target() + 1) % CELLS;
        tap(&mut s, (miss / COLUMNS, miss % COLUMNS));
        assert!(!s.buzz_pending);
        let t0 = Instant::now();
        tick(&mut s, t0);
        tick(&mut s, t0 + rules::ROUND);
        assert_eq!(s.phase(), Phase::Result);
        assert_eq!(s.best, 5);
        assert!(!s.save_pending);
    }

    #[test]
    fn unreadable_best_is_not_overwritten_until_read() {
        let mut s = Game::new(3);
        apply_best_read(&mut s, None);
        start(&mut s);
        let hit = s.round().target();
        tap(&mut s, (hit / COLUMNS, hit % COLUMNS));
        let t0 = Instant::now();
        tick(&mut s, t0);
        tick(&mut s, t0 + rules::ROUND);
        assert_eq!(s.phase(), Phase::Result);
        assert!(s.save_pending);
        // 読めていないので書かず、終わりで読み直しを立てる。
        assert!(!can_save(&s));
        assert_eq!(s.best_read, BestRead::Unread);
        apply_best_read(&mut s, Some(10));
        assert_eq!(s.best, 10);
        assert!(can_save(&s));
    }

    #[test]
    fn failed_save_is_retried_next_round() {
        let mut s = Game::new(3);
        apply_best_read(&mut s, Some(0));
        s.best = 7;
        s.save_pending = true;
        apply_save(&mut s, false);
        assert!(!can_save(&s));
        // 書き込みは毎フレーム繰り返さず、次の回の始まりで書き直す。
        start(&mut s);
        assert!(can_save(&s));
        apply_save(&mut s, false);
        let t0 = Instant::now();
        tick(&mut s, t0);
        tick(&mut s, t0 + rules::ROUND);
        assert_eq!(s.phase(), Phase::Result);
        assert!(can_save(&s));
        apply_save(&mut s, true);
        start(&mut s);
        assert!(!s.save_pending);
        assert!(!s.save_failed);
    }

    #[test]
    fn failed_read_shows_error() {
        let mut s = Game::new(3);
        s.phase = Phase::Result;
        apply_best_read(&mut s, None);
        assert!(lines(&s)
            .iter()
            .any(|l| l.contains("最高点を読み込めません")));
    }

    #[test]
    fn long_gap_is_dropped_only_when_lifecycle_failed() {
        for (lifecycle, left) in [(Lifecycle::Failed, 29), (Lifecycle::Unsupported, 0)] {
            let mut s = Game::new(3);
            s.lifecycle = lifecycle;
            start(&mut s);
            let t0 = Instant::now();
            tick(&mut s, t0);
            tick(&mut s, t0 + Duration::from_millis(500));
            // 背面にいた間に相当する。
            tick(&mut s, t0 + Duration::from_secs(60));
            tick(&mut s, t0 + Duration::from_millis(60_500));
            assert_eq!(s.round().seconds_left(), left);
        }
    }
}
