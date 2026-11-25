//! screen-orientation の Web 経路（Screen Orientation API と Fullscreen API。#658、#1512 で `fandhe-web-dom` から移した）。
//!
//! 固定と全画面はブラウザの中で document に 1 つしかないので、document で 1 つの調停役（[`Arbiter`]）に公開入口と
//! DOM 出力の画面の依頼をすべて通す。契約（記録と持ち主・順番・止まる点の点検・終わり方の表・交差の例）は
//! `contract.rs` の「Web（wasm32）」→「調停役」節が正で、本ファイルはその実装。
//!
//! - [`Arbiter`] は状態遷移だけを持ち、ブラウザは [`Browser`] 越しに呼ぶ（ホストのテストは模型を差し込み、契約の表と
//!   交差の例をそのまま確かめる）
//! - wasm32 の `browser` が [`Browser`] を JS で実装し、Promise・`setTimeout`・通知の結果を調停役へ戻し、受付番号ごとの
//!   結果を入口へ届けてから読み直しを呼ぶ
//! - 入口は 2 つ。公開入口（`driver::platform_screen_orientation` の wasm32 分岐が `implementation` を返す）と、
//!   `driver` の wasm32 版 `screen_orientation_show_effect`（DOM 出力の画面。マウントごと）。どちらも状態を持たず、
//!   受付番号で結果を待つだけ
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。例外の `message` は保持・出力しない（security.md A09）。

use std::time::Duration;

use crate::contract::{CONFIRM_TIMEOUT, Orientation};

/// `screen.orientation.type` を整数コード（1 = 縦・2 = 横・0 = 不明）へ写す。
pub(crate) fn orientation_code(kind: Option<&str>) -> i32 {
    match kind {
        Some(k) if k.starts_with("portrait-") => 1,
        Some(k) if k.starts_with("landscape-") => 2,
        _ => 0,
    }
}

/// 読み戻しの lock コード（0 = なし・1 = 縦・2 = 横）。全画面でない・読めない間は 0 にする
/// （ブラウザは全画面を抜けると固定を解くため、古い記録を返し続けない）。
pub(crate) fn lock_code(recorded: Option<Orientation>, fullscreen: Option<bool>) -> i32 {
    match (recorded, fullscreen) {
        (Some(Orientation::Portrait), Some(true)) => 1,
        (Some(Orientation::Landscape), Some(true)) => 2,
        _ => 0,
    }
}

/// 固定に要る API がそろっているか。`lock` 関数・`fullscreenEnabled`・`requestFullscreen` がすべて要る。
pub(crate) fn decide_lock_support(
    has_lock_fn: bool,
    fullscreen_enabled: bool,
    has_request_fullscreen: bool,
) -> bool {
    has_lock_fn && fullscreen_enabled && has_request_fullscreen
}

/// `lock()` の例外名を失敗の種類へ写す。`NotSupportedError` だけが `Unsupported`。
pub(crate) fn error_from_lock_name(name: &str) -> Fail {
    if name == "NotSupportedError" {
        Fail::Unsupported
    } else {
        Fail::LockRejected
    }
}

/// 期限切れか。非有限値・負の経過は期限切れ扱い（成功にしない）。
pub(crate) fn expired(started_ms: f64, now_ms: f64, timeout: Duration) -> bool {
    let elapsed = now_ms - started_ms;
    !elapsed.is_finite() || elapsed < 0.0 || elapsed >= timeout.as_secs_f64() * 1000.0
}

/// `lock()` へ渡す文字列（固定値のみ。外部入力は混ぜない）。
pub(crate) fn lock_type_str(o: Orientation) -> &'static str {
    match o {
        Orientation::Portrait => "portrait",
        Orientation::Landscape => "landscape",
    }
}

/// 依頼を出した入口。固定の記録の持ち主にもなる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Key {
    /// 公開入口（`platform_screen_orientation()`）。
    Public,
    /// DOM 出力の画面のマウント（`fandhe_platform_web::Applier::mount_id`）。
    Mount(u64),
}

/// 失敗の種類（受付の同期の失敗と、受付への結果の両方で使う）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fail {
    /// 固定が使えない（`can_lock()` が偽、`lock()` の `NotSupportedError`）。
    Unsupported,
    /// `requestFullscreen()` が投げた・拒否された。
    FullscreenRejected,
    /// `lock()` が投げた・拒否された（`NotSupportedError` 以外）。
    LockRejected,
    /// `unlock()` が投げた。
    UnlockFailed,
}

/// 受付番号ごとの結果。状態の確定の後に 1 回だけ届く。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// 固定（向きが目標に入り、記録が目標で全画面）または解除が済んだ。
    Done,
    /// 失敗した（巻き戻しの後）。
    Failed(Fail),
    /// 期限内に固定できなかった（巻き戻しの後）。
    Expired,
    /// 後の受付に置き換えられた。
    Superseded,
}

/// 調停役が呼ぶブラウザ。wasm32 は JS（`browser`）、テストは模型。
///
/// 非同期の結果は `op`（操作の番号）を添えて [`Arbiter`] の `on_*` へ戻す。同期の呼び出しの中から調停役へ戻ってはいけない。
pub(crate) trait Browser {
    /// 単調時計（`performance.now()`）。読めなければ NaN（期限切れ扱い）。
    fn now_ms(&self) -> f64;
    /// `null` = 通常、object = 全画面、それ以外 = 読めない。
    fn fullscreen(&self) -> Option<bool>;
    /// 実際の向き。読めなければ `None`。
    fn orientation(&self) -> Option<Orientation>;
    /// 固定に要る API がそろっているか（[`decide_lock_support`]）。
    fn lock_api_present(&self) -> bool;
    /// `requestFullscreen()`。同期に投げたら偽。結果は [`Arbiter::on_fullscreen`] へ。
    fn request_fullscreen(&mut self, op: u64) -> bool;
    /// `lock(t)`。同期に投げたら例外名。結果は [`Arbiter::on_lock`] へ。
    fn lock(&mut self, op: u64, target: Orientation) -> Result<(), String>;
    /// `unlock()`（同期）。投げたら偽。
    fn unlock(&mut self) -> bool;
    /// 全画面なら `exitFullscreen()` を呼び、完了を [`Arbiter::on_exit`] へ戻すなら真。
    fn exit_fullscreen(&mut self, op: u64) -> bool;
    /// [`CONFIRM_TIMEOUT`] の後に [`Arbiter::on_deadline`] を呼ぶ予約。
    fn arm_deadline(&mut self, op: u64);
}

/// 固定の記録。`lock()` が期限内に resolve した向きと、その操作を出した入口（持ち主。点検で消すことがある）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Record {
    orientation: Orientation,
    owner: Option<Key>,
}

/// まだ操作を始めていない受付。`ticket` が `None` なら結果の受け手が無い（解放済みのマウント）。
#[derive(Debug, Clone, Copy)]
struct Wish {
    ticket: Option<u64>,
    key: Key,
    target: Option<Orientation>,
}

/// 操作の段。
#[derive(Debug, Clone, Copy)]
enum Step {
    /// `requestFullscreen()` の確定待ち。
    Fullscreen,
    /// `lock(target)` の確定待ち。
    Lock,
    /// 向きが目標に入るのを待つ（`change` か期限）。
    Confirm,
    /// 巻き戻しの `lock(before)` の確定待ち。受付への結果は `fail` で決まっている。
    Restore { to: Record, fail: Outcome },
    /// 止まる点の点検 2 の `exitFullscreen()` の完了待ち。
    Exit,
}

/// 操作中の操作（一度に 1 つ）。
#[derive(Debug, Clone, Copy)]
struct Op {
    /// 操作の番号（非同期の結果の照合に使う）。巻き戻しは番号を振り直す。
    id: u64,
    /// 結果を届ける受付。届け済み・受け手なしは `None`。
    ticket: Option<u64>,
    key: Option<Key>,
    target: Option<Orientation>,
    /// 操作を始めたときの読み戻しの固定と持ち主（巻き戻しの先）。
    before: Option<Record>,
    started_ms: f64,
    /// 後の受付に置き換えられた（今のブラウザ呼び出しの確定か期限で打ち切り、次の段へ進まない）。
    superseded: bool,
    step: Step,
}

/// document で 1 つの調停役（`contract` の「調停役」）。記録と持ち主・全画面の印・目標を書くのはここだけ。
#[derive(Debug, Default)]
pub(crate) struct Arbiter {
    record: Option<Record>,
    /// 今の全画面を調停役の `requestFullscreen()` が入れたか。
    fullscreen_mark: bool,
    /// 最後に受け付けた希望（巻き戻しの後は戻した先）。
    target: Option<Orientation>,
    /// `lock()` が `NotSupportedError` で拒まれた（以後の `can_lock()` を偽にする）。
    not_supported: bool,
    op: Option<Op>,
    /// 待つ受付（最多 1 件）。
    waiting: Option<Wish>,
    /// 解放済みのマウントと、点検 1 の内部の解除を使い切ったか。記録の持ち主でなくなった分は止まる点で捨てる。
    released: Vec<(u64, bool)>,
    /// 打ち切った操作の `lock()` がまだ確定していない（次の固定は開始時に満たしていても `lock()` を呼んで止める）。
    stale_lock: Option<u64>,
    next_id: u64,
    /// 決まった結果（受付番号と結果）。入口へ届けるのは呼び出し側（`browser::dispatch`）。
    out: Vec<(u64, Outcome)>,
}

impl Arbiter {
    fn next(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// 記録の向き（`read()` は全画面のときだけ使う。[`lock_code`]）。
    pub(crate) fn recorded(&self) -> Option<Orientation> {
        self.record.map(|r| r.orientation)
    }

    /// `can_lock()`: API がそろい、`NotSupportedError` で拒まれたことがない。
    pub(crate) fn can_lock(&self, b: &dyn Browser) -> bool {
        b.lock_api_present() && !self.not_supported
    }

    /// 決まった結果を取り出す。
    pub(crate) fn take_out(&mut self) -> Vec<(u64, Outcome)> {
        std::mem::take(&mut self.out)
    }

    fn deliver(&mut self, ticket: Option<u64>, outcome: Outcome) {
        if let Some(t) = ticket {
            self.out.push((t, outcome));
        }
    }

    fn released(&self, mount: u64) -> Option<bool> {
        self.released
            .iter()
            .find(|(m, _)| *m == mount)
            .map(|(_, used)| *used)
    }

    /// 受付。受付番号か同期の失敗を返す。止まっていればその場で始め、操作中なら待たせる（前の受付は置き換えられたで決着）。
    pub(crate) fn submit(
        &mut self,
        b: &mut dyn Browser,
        key: Key,
        target: Option<Orientation>,
    ) -> Result<u64, Fail> {
        if target.is_some() && !self.can_lock(b) {
            return Err(Fail::Unsupported);
        }
        let ticket = self.next();
        let wish = Wish {
            ticket: Some(ticket),
            key,
            target,
        };
        if self.op.is_none() && self.waiting.is_none() {
            self.start(b, wish, true)?;
            return Ok(ticket);
        }
        if let Some(op) = self.op.as_mut() {
            // 巻き戻しの途中なら、決まっていた失敗をこの時点で届ける。
            let outcome = match op.step {
                Step::Restore { fail, .. } => fail,
                _ => Outcome::Superseded,
            };
            let t = op.ticket.take();
            op.superseded = true;
            self.deliver(t, outcome);
        }
        if let Some(w) = self.waiting.take() {
            self.deliver(w.ticket, Outcome::Superseded);
        }
        self.target = target;
        self.waiting = Some(wish);
        // 向きを待つだけの段は呼び出し中のものが無いので、ここで打ち切って新しい受付を始める。
        if matches!(self.op.map(|o| o.step), Some(Step::Confirm)) {
            self.op = None;
            self.after_op(b);
        }
        Ok(ticket)
    }

    /// 入口の解放（マウントの破棄）。待つ受付がそのマウントのものなら内部の解除に置き換え、ほかは止まる点の点検に任せる。
    pub(crate) fn release(&mut self, b: &mut dyn Browser, mount: u64) {
        if self.released(mount).is_none() {
            self.released.push((mount, false));
        }
        let key = Some(Key::Mount(mount));
        if let Some(op) = self.op.as_mut().filter(|o| o.key == key) {
            op.ticket = None;
        }
        if let Some(w) = self.waiting.as_mut().filter(|w| Some(w.key) == key) {
            w.ticket = None;
            w.target = None;
            self.target = None;
        }
        self.point_check(b);
    }

    /// 受付を操作として始める。`sync` は submit の中（最初のブラウザ呼び出しが同期に投げたら、何も変えずに失敗を返す）。
    fn start(&mut self, b: &mut dyn Browser, wish: Wish, sync: bool) -> Result<(), Fail> {
        let Some(target) = wish.target else {
            return self.start_unlock(b, wish, sync);
        };
        let full = b.fullscreen() == Some(true);
        let before = self.record.filter(|_| full);
        if self.stale_lock.is_none()
            && b.orientation() == Some(target)
            && before.map(|r| r.orientation) == Some(target)
        {
            // API は呼ばないが、記録の持ち主は成功した入口にする（契約の表「`t`・その入口」）。
            self.record = Some(Record {
                orientation: target,
                owner: Some(wish.key),
            });
            self.target = Some(target);
            self.deliver(wish.ticket, Outcome::Done);
            self.after_op(b);
            return Ok(());
        }
        let id = self.next();
        let started_ms = b.now_ms();
        let (step, failed) = if full {
            match b.lock(id, target) {
                Ok(()) => {
                    self.stale_lock = None;
                    (Step::Lock, None)
                }
                Err(name) => (Step::Lock, Some(self.lock_failure(&name))),
            }
        } else if b.request_fullscreen(id) {
            (Step::Fullscreen, None)
        } else {
            (Step::Fullscreen, Some(Fail::FullscreenRejected))
        };
        if let (Some(f), true) = (failed, sync) {
            return Err(f);
        }
        self.target = Some(target);
        let op = Op {
            id,
            ticket: wish.ticket,
            key: Some(wish.key),
            target: Some(target),
            before,
            started_ms,
            superseded: false,
            step,
        };
        match failed {
            Some(f) => self.rollback(b, op, Outcome::Failed(f)),
            None => {
                b.arm_deadline(id);
                self.op = Some(op);
            }
        }
        Ok(())
    }

    fn start_unlock(&mut self, b: &mut dyn Browser, wish: Wish, sync: bool) -> Result<(), Fail> {
        if let Key::Mount(m) = wish.key
            && self.released(m).is_some()
        {
            self.internal_unlock(b, m);
            return Ok(());
        }
        if b.unlock() {
            self.unlocked();
            self.deliver(wish.ticket, Outcome::Done);
        } else if sync {
            return Err(Fail::UnlockFailed);
        } else {
            self.deliver(wish.ticket, Outcome::Failed(Fail::UnlockFailed));
        }
        self.after_op(b);
        Ok(())
    }

    /// `unlock()` が済んだ: 記録と持ち主を消し、目標を未固定にする（`unlock()` は確定前の `lock()` も止める）。
    fn unlocked(&mut self) {
        self.record = None;
        self.target = None;
        self.stale_lock = None;
    }

    /// 解放済みのマウントの分の内部の解除（1 マウントにつき最多 1 回）。投げたら持ち主だけ消して止まる。
    fn internal_unlock(&mut self, b: &mut dyn Browser, mount: u64) {
        if let Some(r) = self.released.iter_mut().find(|(m, _)| *m == mount) {
            r.1 = true;
        }
        self.target = None;
        if b.unlock() {
            self.unlocked();
            self.after_op(b);
        } else if let Some(r) = self
            .record
            .as_mut()
            .filter(|r| r.owner == Some(Key::Mount(mount)))
        {
            r.owner = None;
        }
    }

    fn lock_failure(&mut self, name: &str) -> Fail {
        let f = error_from_lock_name(name);
        if f == Fail::Unsupported {
            self.not_supported = true;
        }
        f
    }

    /// 操作が終わった: 待つ受付があれば始め、無ければ止まる点の点検。
    fn after_op(&mut self, b: &mut dyn Browser) {
        match self.waiting.take() {
            Some(w) => {
                // 待たせた受付は同期に失敗しない（失敗は結果として届く）。
                let _ = self.start(b, w, false);
            }
            None => self.point_check(b),
        }
    }

    /// 止まる点の点検（解放と全画面の始末はここだけで決める）。止まっているときだけ、上から 1 つ行う。
    fn point_check(&mut self, b: &mut dyn Browser) {
        if self.op.is_some() || self.waiting.is_some() {
            return;
        }
        if let Some(Record {
            owner: Some(Key::Mount(m)),
            ..
        }) = self.record
        {
            match self.released(m) {
                Some(false) => return self.internal_unlock(b, m),
                Some(true) => {
                    if let Some(r) = self.record.as_mut() {
                        r.owner = None;
                    }
                    return self.prune();
                }
                None => {}
            }
        }
        if self.target.is_none() && self.fullscreen_mark {
            self.fullscreen_mark = false;
            let id = self.next();
            let started_ms = b.now_ms();
            if b.exit_fullscreen(id) {
                b.arm_deadline(id);
                self.op = Some(Op {
                    id,
                    ticket: None,
                    key: None,
                    target: None,
                    before: None,
                    started_ms,
                    superseded: false,
                    step: Step::Exit,
                });
            }
        }
        self.prune();
    }

    /// 止まった時点で記録の持ち主でない解放済みのマウントを捨てる（以後、持ち主に戻る経路が無い）。
    fn prune(&mut self) {
        if self.op.is_some() || self.waiting.is_some() {
            return;
        }
        let owner = self.record.and_then(|r| r.owner);
        self.released.retain(|(m, _)| owner == Some(Key::Mount(*m)));
    }

    /// 失敗の巻き戻し。`before` が固定済みなら `lock(before)` を期限つきで、未固定（か `lock` が投げた）なら `unlock()`。
    fn rollback(&mut self, b: &mut dyn Browser, op: Op, fail: Outcome) {
        let Some(to) = op.before else {
            return self.rollback_unlock(b, op.ticket, fail);
        };
        let id = self.next();
        let started_ms = b.now_ms();
        if b.lock(id, to.orientation).is_err() {
            return self.rollback_unlock(b, op.ticket, fail);
        }
        self.stale_lock = None;
        b.arm_deadline(id);
        self.op = Some(Op {
            id,
            started_ms,
            superseded: false,
            step: Step::Restore { to, fail },
            ..op
        });
    }

    fn rollback_unlock(&mut self, b: &mut dyn Browser, ticket: Option<u64>, fail: Outcome) {
        let _ = b.unlock();
        self.unlocked();
        self.op = None;
        self.deliver(ticket, fail);
        self.after_op(b);
    }

    /// 操作の期限（`setTimeout`、または確定・通知の時点の [`expired`]）。
    fn expire(&mut self, b: &mut dyn Browser, op: Op) {
        self.op = None;
        match op.step {
            Step::Exit => self.after_op(b),
            Step::Restore { .. } | Step::Lock if op.superseded => {
                self.stale_lock = Some(op.id);
                self.after_op(b)
            }
            _ if op.superseded => self.after_op(b),
            Step::Restore { fail, .. } => self.rollback_unlock(b, op.ticket, fail),
            _ => self.rollback(b, op, Outcome::Expired),
        }
    }

    /// 向きの確認: 向きが目標に入り、記録が目標で全画面なら成功。
    fn check_confirm(&mut self, b: &mut dyn Browser) {
        let Some(op) = self.op.filter(|o| matches!(o.step, Step::Confirm)) else {
            return;
        };
        let full = b.fullscreen() == Some(true);
        if op.target.is_some()
            && b.orientation() == op.target
            && full
            && self.recorded() == op.target
        {
            self.op = None;
            self.deliver(op.ticket, Outcome::Done);
            self.after_op(b);
        }
    }

    /// 番号 `id` の操作を取り出す。違えば戻して `None`。
    fn take_op(&mut self, id: u64) -> Option<Op> {
        match self.op {
            Some(op) if op.id == id => self.op.take(),
            _ => None,
        }
    }

    /// `requestFullscreen()` の確定。印はその時点で全画面なら立てる（期限・置き換えの後でも）。
    pub(crate) fn on_fullscreen(&mut self, b: &mut dyn Browser, id: u64, ok: bool) {
        if ok && b.fullscreen() == Some(true) {
            self.fullscreen_mark = true;
        }
        let Some(op) = self
            .take_op(id)
            .filter(|o| matches!(o.step, Step::Fullscreen))
        else {
            return self.point_check(b);
        };
        if expired(op.started_ms, b.now_ms(), CONFIRM_TIMEOUT) {
            return self.expire(b, op);
        }
        if op.superseded {
            return self.after_op(b);
        }
        let Some(target) = op.target.filter(|_| ok) else {
            return self.rollback(b, op, Outcome::Failed(Fail::FullscreenRejected));
        };
        match b.lock(op.id, target) {
            Ok(()) => {
                self.stale_lock = None;
                self.op = Some(Op {
                    step: Step::Lock,
                    ..op
                });
            }
            Err(name) => {
                let f = self.lock_failure(&name);
                self.rollback(b, op, Outcome::Failed(f));
            }
        }
    }

    /// `lock()` の確定。期限内の resolve だけを記録に書く（置き換えられた後でもブラウザの事実なので書く）。
    pub(crate) fn on_lock(&mut self, b: &mut dyn Browser, id: u64, res: Result<(), String>) {
        if self.stale_lock == Some(id) {
            self.stale_lock = None;
        }
        let Some(op) = self
            .take_op(id)
            .filter(|o| matches!(o.step, Step::Lock | Step::Restore { .. }))
        else {
            return;
        };
        if expired(op.started_ms, b.now_ms(), CONFIRM_TIMEOUT) {
            return self.expire(b, op);
        }
        match (op.step, res) {
            (Step::Restore { to, fail }, Ok(())) => {
                self.record = Some(to);
                if !op.superseded {
                    self.target = Some(to.orientation);
                    self.deliver(op.ticket, fail);
                }
                self.after_op(b);
            }
            (Step::Restore { fail, .. }, Err(_)) if !op.superseded => {
                self.rollback_unlock(b, op.ticket, fail)
            }
            (_, Ok(())) => {
                self.record = op.target.map(|orientation| Record {
                    orientation,
                    owner: op.key,
                });
                if op.superseded {
                    return self.after_op(b);
                }
                self.op = Some(Op {
                    step: Step::Confirm,
                    ..op
                });
                self.check_confirm(b);
            }
            (_, Err(_)) if op.superseded => self.after_op(b),
            (_, Err(name)) => {
                let f = self.lock_failure(&name);
                self.rollback(b, op, Outcome::Failed(f));
            }
        }
    }

    /// `exitFullscreen()` の完了。
    pub(crate) fn on_exit(&mut self, b: &mut dyn Browser, id: u64) {
        if self.take_op(id).is_some() {
            self.after_op(b);
        }
    }

    /// 期限の予約が来た。
    pub(crate) fn on_deadline(&mut self, b: &mut dyn Browser, id: u64) {
        if let Some(op) = self.take_op(id) {
            self.expire(b, op);
        }
    }

    /// `change`・`fullscreenchange`・`pageshow`。全画面でなくなったら記録と印を倒し（操作中でも）、操作中なら期限と
    /// 向きを確かめ、止まっていれば点検する。入口の読み直しはこの後に呼び出し側が呼ぶ。
    pub(crate) fn notified(&mut self, b: &mut dyn Browser) {
        if b.fullscreen() == Some(false) {
            self.record = None;
            self.fullscreen_mark = false;
        }
        match self.op {
            None => self.point_check(b),
            Some(op) if expired(op.started_ms, b.now_ms(), CONFIRM_TIMEOUT) => {
                self.op = None;
                self.expire(b, op);
            }
            Some(_) => self.check_confirm(b),
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{add_reader, implementation, lock_api_present, reading, release, submit};

/// [`Browser`] の JS 実装と、調停役を document に 1 つ持つ置き場（受付番号の待ち手・読み直しの登録・購読）。
#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::sync::Arc;

    use js_sys::{Function, Promise, Reflect};
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::JsFuture;

    use super::{
        Arbiter, Browser, Fail, Key, Outcome, decide_lock_support, lock_code, lock_type_str,
        orientation_code,
    };
    use crate::contract::{
        CONFIRM_TIMEOUT, Orientation, OrientationReading, ScreenOrientation, parse_reading,
    };
    use crate::error::ScreenOrientationError;

    /// 受付番号の結果を受け取る入口の待ち手。
    pub(crate) type Waiter = Box<dyn FnOnce(Outcome)>;
    /// 入口の読み直し（DOM 出力の画面のマウントごと）。
    type Reader = Rc<dyn Fn()>;

    thread_local! {
        static ARBITER: RefCell<Arbiter> = RefCell::new(Arbiter::default());
        /// 受付番号・入口・待ち手。マウントの解放で捨てる（結果は届けない）。
        static WAITERS: RefCell<Vec<(u64, Key, Waiter)>> = const { RefCell::new(Vec::new()) };
        /// DOM 出力の画面の読み直し（マウントごと）。
        static READERS: RefCell<Vec<(u64, Reader)>> = const { RefCell::new(Vec::new()) };
        static SUBSCRIBED: Cell<bool> = const { Cell::new(false) };
    }

    fn get(o: &JsValue, key: &str) -> JsValue {
        Reflect::get(o, &JsValue::from_str(key)).unwrap_or(JsValue::UNDEFINED)
    }

    fn document() -> Option<web_sys::Document> {
        web_sys::window()?.document()
    }

    /// `screen.orientation`。無ければ `None`。
    fn orientation_obj() -> Option<JsValue> {
        let win = web_sys::window()?;
        let o = get(&get(&win, "screen"), "orientation");
        o.is_object().then_some(o)
    }

    fn fullscreen_now() -> Option<bool> {
        let d = document()?;
        let v = get(&d, "fullscreenElement");
        if v.is_null() {
            Some(false)
        } else if v.is_object() {
            Some(true)
        } else {
            None
        }
    }

    fn error_name(e: &JsValue) -> String {
        get(e, "name").as_string().unwrap_or_default()
    }

    fn call0(obj: &JsValue, method: &str) -> Result<JsValue, JsValue> {
        let f: Function = get(obj, method).dyn_into()?;
        f.call0(obj)
    }

    /// Promise でない戻り値（古い実装）は、すぐ済んだものとして扱う。
    fn as_promise(v: JsValue) -> Promise {
        v.dyn_into::<Promise>()
            .unwrap_or_else(|_| Promise::resolve(&JsValue::UNDEFINED))
    }

    /// 固定に要る API がそろっているか（DOM 出力の画面の `can_lock`。`NotSupportedError` は画面の状態が覚える）。
    pub(crate) fn lock_api_present() -> bool {
        Js.lock_api_present()
    }

    struct Js;

    impl Browser for Js {
        fn now_ms(&self) -> f64 {
            web_sys::window()
                .and_then(|w| w.performance())
                .map_or(f64::NAN, |p| p.now())
        }

        fn fullscreen(&self) -> Option<bool> {
            fullscreen_now()
        }

        fn orientation(&self) -> Option<Orientation> {
            let kind = get(&orientation_obj()?, "type").as_string();
            match orientation_code(kind.as_deref()) {
                1 => Some(Orientation::Portrait),
                2 => Some(Orientation::Landscape),
                _ => None,
            }
        }

        fn lock_api_present(&self) -> bool {
            let has_lock = orientation_obj().is_some_and(|o| get(&o, "lock").is_function());
            let doc = document();
            let enabled = doc
                .as_ref()
                .is_some_and(|d| get(d, "fullscreenEnabled").as_bool() == Some(true));
            let has_req = doc
                .and_then(|d| d.document_element())
                .is_some_and(|r| get(&r, "requestFullscreen").is_function());
            decide_lock_support(has_lock, enabled, has_req)
        }

        fn request_fullscreen(&mut self, op: u64) -> bool {
            let Some(root) = document().and_then(|d| d.document_element()) else {
                return false;
            };
            let Ok(ret) = call0(&root, "requestFullscreen") else {
                return false;
            };
            let p = as_promise(ret);
            wasm_bindgen_futures::spawn_local(async move {
                let ok = JsFuture::from(p).await.is_ok();
                run(move |a, b| a.on_fullscreen(b, op, ok));
            });
            true
        }

        fn lock(&mut self, op: u64, target: Orientation) -> Result<(), String> {
            let o = orientation_obj().ok_or_else(String::new)?;
            let f: Function = get(&o, "lock").dyn_into().map_err(|_| String::new())?;
            let ret = f
                .call1(&o, &JsValue::from_str(lock_type_str(target)))
                .map_err(|e| error_name(&e))?;
            let p = ret.dyn_into::<Promise>().map_err(|_| String::new())?;
            wasm_bindgen_futures::spawn_local(async move {
                let res = JsFuture::from(p)
                    .await
                    .map(|_| ())
                    .map_err(|e| error_name(&e));
                run(move |a, b| a.on_lock(b, op, res));
            });
            Ok(())
        }

        fn unlock(&mut self) -> bool {
            orientation_obj().is_some_and(|o| call0(&o, "unlock").is_ok())
        }

        fn exit_fullscreen(&mut self, op: u64) -> bool {
            if fullscreen_now() != Some(true) {
                return false;
            }
            let Some(Ok(ret)) = document().map(|d| call0(&d, "exitFullscreen")) else {
                return false;
            };
            let p = as_promise(ret);
            wasm_bindgen_futures::spawn_local(async move {
                let _ = JsFuture::from(p).await;
                run(move |a, b| a.on_exit(b, op));
            });
            true
        }

        fn arm_deadline(&mut self, op: u64) {
            let cb = Closure::once_into_js(move || run(move |a, b| a.on_deadline(b, op)));
            let armed = web_sys::window().is_some_and(|w| {
                w.set_timeout_with_callback_and_timeout_and_arguments_0(
                    cb.unchecked_ref(),
                    CONFIRM_TIMEOUT.as_millis() as i32,
                )
                .is_ok()
            });
            if !armed {
                // 予約できなければ期限切れとして扱う（操作を止めたままにしない）。
                wasm_bindgen_futures::spawn_local(async move {
                    run(move |a, b| a.on_deadline(b, op));
                });
            }
        }
    }

    /// 非同期の結果・通知を調停役へ渡し、決まった結果を入口へ届けてから読み直しを呼ぶ。
    fn run(f: impl FnOnce(&mut Arbiter, &mut dyn Browser) + 'static) {
        let deferred = ARBITER.with(|cell| match cell.try_borrow_mut() {
            Ok(mut a) => {
                f(&mut a, &mut Js);
                None
            }
            Err(_) => Some(f),
        });
        if let Some(f) = deferred {
            // 調停役の処理中に届いた（同期に戻る実装）。処理が終わってから渡す。
            wasm_bindgen_futures::spawn_local(async move { run(f) });
            return;
        }
        dispatch();
        reread();
    }

    /// 決まった結果を、受付番号の待ち手へ 1 回だけ届ける（調停役の借用を落としてから呼ぶ）。
    fn dispatch() {
        let out = ARBITER.with_borrow_mut(Arbiter::take_out);
        for (ticket, outcome) in out {
            let waiter = WAITERS.with_borrow_mut(|w| {
                w.iter()
                    .position(|(t, ..)| *t == ticket)
                    .map(|i| w.swap_remove(i).2)
            });
            if let Some(waiter) = waiter {
                waiter(outcome);
            }
        }
    }

    /// 入口の読み直し。DOM 出力の画面はマウントごとの登録、公開入口は `request_repaint()`。
    fn reread() {
        let readers: Vec<Reader> =
            READERS.with_borrow(|r| r.iter().map(|(_, f)| Rc::clone(f)).collect());
        for r in readers {
            r();
        }
        fandhe_runtime::request_repaint();
    }

    /// `change`・`fullscreenchange`・`pageshow` をページの寿命まで 1 つだけ購読する。
    fn subscribe() {
        if SUBSCRIBED.get() {
            return;
        }
        let Some(win) = web_sys::window() else {
            return;
        };
        SUBSCRIBED.set(true);
        let cb = Closure::<dyn FnMut()>::new(|| run(|a, b| a.notified(b)));
        let f: &Function = cb.as_ref().unchecked_ref();
        if let Some(d) = win.document() {
            let _ = d.add_event_listener_with_callback("fullscreenchange", f);
        }
        let _ = win.add_event_listener_with_callback("pageshow", f);
        if let Some(t) = orientation_obj().and_then(|o| o.dyn_into::<web_sys::EventTarget>().ok()) {
            let _ = t.add_event_listener_with_callback("change", f);
        }
        cb.forget();
    }

    /// 調停役への受付。待ち手は受付番号の結果を 1 回だけ受け取る（同期の失敗では呼ばれない）。
    pub(crate) fn submit(
        key: Key,
        target: Option<Orientation>,
        waiter: Option<Waiter>,
    ) -> Result<(), Fail> {
        subscribe();
        let r = ARBITER.with_borrow_mut(|a| a.submit(&mut Js, key, target));
        if let (Ok(t), Some(w)) = (r, waiter) {
            WAITERS.with_borrow_mut(|ws| ws.push((t, key, w)));
        }
        dispatch();
        reread();
        r.map(|_| ())
    }

    /// DOM 出力の画面の読み直しを登録する（マウントごとに 1 つ）。
    pub(crate) fn add_reader(mount: u64, reader: Reader) {
        subscribe();
        READERS.with_borrow_mut(|r| {
            if !r.iter().any(|(m, _)| *m == mount) {
                r.push((mount, reader));
            }
        });
    }

    /// マウントの解放: 読み直しの登録と結果を待つ受付を捨て（結果は届けない）、調停役へ解放済みと伝える。
    pub(crate) fn release(mount: u64) {
        WAITERS.with_borrow_mut(|w| w.retain(|(_, k, _)| *k != Key::Mount(mount)));
        READERS.with_borrow_mut(|r| r.retain(|(m, _)| *m != mount));
        run(move |a, b| a.release(b, mount));
    }

    /// 現在の読み戻し。`screen.orientation` が無ければ `Unsupported`、未知の値は `Internal`（[`parse_reading`]）。
    /// 読むだけで調停役の状態を変えない。
    pub(crate) fn reading() -> Result<OrientationReading, ScreenOrientationError> {
        let o =
            orientation_obj().ok_or(ScreenOrientationError::Unsupported("screen-orientation"))?;
        let kind = get(&o, "type").as_string();
        let angle = get(&o, "angle")
            .as_f64()
            .filter(|a| a.is_finite() && a.fract() == 0.0 && a.abs() < 1.0e6)
            .map_or(-1, |a| a as i32);
        let recorded = ARBITER.with_borrow(Arbiter::recorded);
        parse_reading(
            orientation_code(kind.as_deref()),
            angle,
            lock_code(recorded, fullscreen_now()),
        )
    }

    /// 公開入口（`contract` の「Web（wasm32）」）。状態を持たず、受付の結果は捨てて読み戻しで確かめる。
    struct WebScreenOrientation;

    impl ScreenOrientation for WebScreenOrientation {
        fn read(&self) -> Result<OrientationReading, ScreenOrientationError> {
            subscribe();
            reading()
        }

        fn can_lock(&self) -> bool {
            subscribe();
            ARBITER.with_borrow(|a| a.can_lock(&Js))
        }

        fn request_lock(&self, target: Option<Orientation>) -> Result<(), ScreenOrientationError> {
            let supported = match target {
                Some(_) => self.can_lock(),
                None => orientation_obj().is_some_and(|o| get(&o, "unlock").is_function()),
            };
            if !supported {
                return Err(ScreenOrientationError::Unsupported("screen-orientation"));
            }
            submit(Key::Public, target, None)
                .map_err(|_| ScreenOrientationError::Internal("screen-orientation request"))
        }
    }

    /// `driver::platform_screen_orientation` の wasm32 分岐が返す実装。
    pub(crate) fn implementation() -> Arc<dyn ScreenOrientation> {
        Arc::new(WebScreenOrientation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Orientation::{Landscape as L, Portrait as P};

    /// ブラウザの模型。呼び出しを記録し、非同期の結果はテストが `on_*` で戻す。
    struct Mock {
        now: f64,
        full: Option<bool>,
        orientation: Option<Orientation>,
        api: bool,
        fullscreen_throws: bool,
        lock_throws: Option<&'static str>,
        unlock_throws: bool,
        calls: Vec<(&'static str, u64)>,
    }

    impl Mock {
        fn new() -> Self {
            Self {
                now: 0.0,
                full: Some(false),
                orientation: Some(P),
                api: true,
                fullscreen_throws: false,
                lock_throws: None,
                unlock_throws: false,
                calls: Vec::new(),
            }
        }

        /// 最後に呼んだ `what` の操作番号。
        fn last(&self, what: &str) -> u64 {
            self.calls
                .iter()
                .rev()
                .find(|(w, _)| *w == what)
                .map(|(_, id)| *id)
                .unwrap_or_else(|| panic!("{what} が呼ばれていない: {:?}", self.calls))
        }

        fn count(&self, what: &str) -> usize {
            self.calls.iter().filter(|(w, _)| *w == what).count()
        }
    }

    impl Browser for Mock {
        fn now_ms(&self) -> f64 {
            self.now
        }
        fn fullscreen(&self) -> Option<bool> {
            self.full
        }
        fn orientation(&self) -> Option<Orientation> {
            self.orientation
        }
        fn lock_api_present(&self) -> bool {
            self.api
        }
        fn request_fullscreen(&mut self, op: u64) -> bool {
            self.calls.push(("fullscreen", op));
            !self.fullscreen_throws
        }
        fn lock(&mut self, op: u64, target: Orientation) -> Result<(), String> {
            self.calls.push((lock_type_str(target), op));
            self.calls.push(("lock", op));
            self.lock_throws.map_or(Ok(()), |n| Err(n.to_string()))
        }
        fn unlock(&mut self) -> bool {
            self.calls.push(("unlock", 0));
            !self.unlock_throws
        }
        fn exit_fullscreen(&mut self, op: u64) -> bool {
            self.calls.push(("exit", op));
            self.full == Some(true)
        }
        fn arm_deadline(&mut self, op: u64) {
            self.calls.push(("deadline", op));
        }
    }

    const DOM: Key = Key::Mount(7);

    /// `requestFullscreen()` が全画面に入って済んだ。
    fn enter_fullscreen(a: &mut Arbiter, m: &mut Mock) {
        m.full = Some(true);
        let id = m.last("fullscreen");
        a.on_fullscreen(m, id, true);
    }

    /// 未固定から `key` で `t` に固定し終えた状態を作る。
    fn locked(a: &mut Arbiter, m: &mut Mock, key: Key, t: Orientation) {
        a.submit(m, key, Some(t)).unwrap();
        enter_fullscreen(a, m);
        let id = m.last("lock");
        a.on_lock(m, id, Ok(()));
        m.orientation = Some(t);
        a.notified(m);
        assert!(matches!(a.take_out().last(), Some((_, Outcome::Done))));
        assert_eq!(a.recorded(), Some(t));
    }

    // ---- 純関数 ----

    #[test]
    fn orientation_codes() {
        assert_eq!(orientation_code(Some("portrait-primary")), 1);
        assert_eq!(orientation_code(Some("portrait-secondary")), 1);
        assert_eq!(orientation_code(Some("landscape-primary")), 2);
        assert_eq!(orientation_code(Some("landscape-secondary")), 2);
        assert_eq!(orientation_code(Some("diagonal")), 0);
        assert_eq!(orientation_code(Some("portrait")), 0);
        assert_eq!(orientation_code(None), 0);
    }

    #[test]
    fn lock_is_none_outside_fullscreen() {
        assert_eq!(lock_code(Some(P), Some(true)), 1);
        assert_eq!(lock_code(Some(L), Some(true)), 2);
        assert_eq!(lock_code(Some(P), Some(false)), 0);
        assert_eq!(lock_code(Some(P), None), 0);
        assert_eq!(lock_code(None, Some(true)), 0);
    }

    #[test]
    fn lock_support_needs_all_three() {
        assert!(decide_lock_support(true, true, true));
        assert!(!decide_lock_support(false, true, true));
        assert!(!decide_lock_support(true, false, true));
        assert!(!decide_lock_support(true, true, false));
    }

    #[test]
    fn only_not_supported_is_unsupported() {
        assert_eq!(error_from_lock_name("NotSupportedError"), Fail::Unsupported);
        for n in ["SecurityError", "AbortError", "TypeError", ""] {
            assert_eq!(error_from_lock_name(n), Fail::LockRejected);
        }
    }

    #[test]
    fn expiry_is_conservative() {
        let t = Duration::from_secs(3);
        assert!(!expired(100.0, 2_999.0 + 100.0, t));
        assert!(expired(100.0, 3_100.0, t));
        assert!(expired(100.0, 50.0, t));
        assert!(expired(f64::NAN, 10.0, t));
        assert!(expired(0.0, f64::INFINITY, t));
    }

    #[test]
    fn lock_type_strings() {
        assert_eq!(lock_type_str(P), "portrait");
        assert_eq!(lock_type_str(L), "landscape");
    }

    // ---- 終わり方の表 ----

    #[test]
    fn latest_lock_succeeds_when_orientation_record_and_fullscreen_agree() {
        let (mut a, mut m) = (Arbiter::default(), Mock::new());
        let t = a.submit(&mut m, DOM, Some(L)).unwrap();
        assert_eq!(m.count("fullscreen"), 1, "submit の中で同期に全画面へ");
        enter_fullscreen(&mut a, &mut m);
        let id = m.last("lock");
        a.on_lock(&mut m, id, Ok(()));
        assert!(a.take_out().is_empty(), "向きが入るまで成功にしない");
        m.orientation = Some(L);
        a.notified(&mut m);
        assert_eq!(a.take_out(), vec![(t, Outcome::Done)]);
        assert_eq!(a.record.unwrap().owner, Some(DOM));
    }

    #[test]
    fn lock_satisfied_at_start_calls_nothing_unless_a_stale_lock_remains() {
        let (mut a, mut m) = (Arbiter::default(), Mock::new());
        locked(&mut a, &mut m, DOM, P);
        let n = m.calls.len();
        let t = a.submit(&mut m, Key::Public, Some(P)).unwrap();
        assert_eq!(a.take_out(), vec![(t, Outcome::Done)]);
        assert_eq!(m.calls.len(), n, "API を呼ばない");
        assert_eq!(
            a.record.unwrap().owner,
            Some(Key::Public),
            "持ち主は成功した入口"
        );
        // 引き継いだ固定は、元の持ち主のマウントを破棄しても解かない。
        a.release(&mut m, 7);
        assert_eq!(m.count("unlock"), 0);
        assert_eq!(a.recorded(), Some(P));
        // 逆に、マウントが引き継げばそのマウントの破棄で解く。
        a.submit(&mut m, Key::Mount(8), Some(P)).unwrap();
        a.release(&mut m, 8);
        assert_eq!(m.count("unlock"), 1);
        assert_eq!(a.record, None);

        // 期限切れで打ち切った lock() が残っていれば、呼んで止める。
        let (mut a, mut m) = (Arbiter::default(), Mock::new());
        locked(&mut a, &mut m, DOM, P);
        a.stale_lock = Some(99);
        a.submit(&mut m, Key::Public, Some(P)).unwrap();
        assert_eq!(m.count("lock"), 2);
    }

    #[test]
    fn latest_unlock_clears_record_and_the_check_exits_marked_fullscreen() {
        let (mut a, mut m) = (Arbiter::default(), Mock::new());
        locked(&mut a, &mut m, DOM, P);
        let t = a.submit(&mut m, DOM, None).unwrap();
        assert_eq!(a.take_out(), vec![(t, Outcome::Done)]);
        assert_eq!(a.record, None);
        assert_eq!(m.count("exit"), 1, "点検 2 が印のある全画面を抜ける");
        assert!(!a.fullscreen_mark);
    }

    #[test]
    fn unlock_throwing_in_submit_changes_nothing() {
        let (mut a, mut m) = (Arbiter::default(), Mock::new());
        locked(&mut a, &mut m, DOM, P);
        m.unlock_throws = true;
        assert_eq!(a.submit(&mut m, DOM, None), Err(Fail::UnlockFailed));
        assert_eq!(a.recorded(), Some(P));
        assert_eq!(a.target, Some(P));
        assert!(a.fullscreen_mark);
        assert_eq!(m.count("exit"), 0);
    }

    #[test]
    fn waiting_unlock_that_throws_fails_and_keeps_the_record() {
        let (mut a, mut m) = (Arbiter::default(), Mock::new());
        locked(&mut a, &mut m, DOM, P);
        a.submit(&mut m, Key::Public, Some(L)).unwrap();
        m.unlock_throws = true;
        let t = a.submit(&mut m, DOM, None).unwrap();
        let id = m.last("lock");
        a.on_lock(&mut m, id, Err("AbortError".into()));
        assert_eq!(
            a.take_out().last(),
            Some(&(t, Outcome::Failed(Fail::UnlockFailed)))
        );
        assert_eq!(a.recorded(), Some(P));
    }

    #[test]
    fn fullscreen_throwing_in_submit_changes_nothing() {
        let (mut a, mut m) = (Arbiter::default(), Mock::new());
        m.fullscreen_throws = true;
        assert_eq!(
            a.submit(&mut m, DOM, Some(L)),
            Err(Fail::FullscreenRejected)
        );
        assert!(a.op.is_none() && a.target.is_none() && !a.fullscreen_mark);
    }

    #[test]
    fn fullscreen_rejection_rolls_back_then_fails() {
        let (mut a, mut m) = (Arbiter::default(), Mock::new());
        let t = a.submit(&mut m, DOM, Some(L)).unwrap();
        let id = m.last("fullscreen");
        a.on_fullscreen(&mut m, id, false);
        assert_eq!(
            a.take_out(),
            vec![(t, Outcome::Failed(Fail::FullscreenRejected))]
        );
        assert_eq!(m.count("unlock"), 1, "未固定へ巻き戻す");
        assert_eq!(a.target, None);
    }

    #[test]
    fn lock_rejection_restores_before_and_not_supported_downgrades() {
        let (mut a, mut m) = (Arbiter::default(), Mock::new());
        locked(&mut a, &mut m, DOM, P);
        let t = a.submit(&mut m, Key::Public, Some(L)).unwrap();
        let id = m.last("lock");
        a.on_lock(&mut m, id, Err("SecurityError".into()));
        assert!(a.take_out().is_empty(), "巻き戻しの後に届ける");
        assert_eq!(m.last("portrait"), m.last("lock"), "lock(before)");
        let id = m.last("lock");
        a.on_lock(&mut m, id, Ok(()));
        assert_eq!(a.take_out(), vec![(t, Outcome::Failed(Fail::LockRejected))]);
        assert_eq!(
            a.record,
            Some(Record {
                orientation: P,
                owner: Some(DOM)
            }),
            "before と一緒に控えた持ち主"
        );
        assert_eq!(a.target, Some(P));

        let t = a.submit(&mut m, Key::Public, Some(L)).unwrap();
        let id = m.last("lock");
        a.on_lock(&mut m, id, Err("NotSupportedError".into()));
        let id = m.last("lock");
        a.on_lock(&mut m, id, Ok(()));
        assert_eq!(a.take_out(), vec![(t, Outcome::Failed(Fail::Unsupported))]);
        assert!(!a.can_lock(&m));
        assert_eq!(a.submit(&mut m, DOM, Some(L)), Err(Fail::Unsupported));
    }

    #[test]
    fn expiry_rolls_back_and_a_late_change_is_not_success() {
        let (mut a, mut m) = (Arbiter::default(), Mock::new());
        let t = a.submit(&mut m, DOM, Some(L)).unwrap();
        enter_fullscreen(&mut a, &mut m);
        let id = m.last("lock");
        a.on_lock(&mut m, id, Ok(()));
        m.now = 3_000.0;
        m.orientation = Some(L);
        a.notified(&mut m);
        assert_eq!(a.take_out(), vec![(t, Outcome::Expired)]);
        assert_eq!(a.record, None, "未固定へ巻き戻した");
        assert_eq!(m.count("exit"), 1);
        // 期限の予約が後から来ても何もしない。
        let n = m.calls.len();
        let id = m.last("lock");
        a.on_deadline(&mut m, id);
        assert_eq!(m.calls.len(), n);
    }

    #[test]
    fn expired_lock_result_is_not_written() {
        let (mut a, mut m) = (Arbiter::default(), Mock::new());
        let t = a.submit(&mut m, DOM, Some(L)).unwrap();
        enter_fullscreen(&mut a, &mut m);
        let id = m.last("lock");
        m.now = 3_500.0;
        a.on_lock(&mut m, id, Ok(()));
        assert_eq!(a.take_out(), vec![(t, Outcome::Expired)]);
        assert_eq!(a.record, None);
    }

    #[test]
    fn new_submit_during_rollback_delivers_the_decided_failure_and_cuts_it() {
        let (mut a, mut m) = (Arbiter::default(), Mock::new());
        locked(&mut a, &mut m, DOM, P);
        let t1 = a.submit(&mut m, Key::Public, Some(L)).unwrap();
        let id = m.last("lock");
        a.on_lock(&mut m, id, Err("SecurityError".into()));
        let restore = m.last("lock");
        let t2 = a.submit(&mut m, DOM, None).unwrap();
        assert_eq!(
            a.take_out(),
            vec![(t1, Outcome::Failed(Fail::LockRejected))]
        );
        // 今の呼び出し（lock(before)）の事実は書き、次の段（unlock への巻き戻し）へは進まない。
        a.on_lock(&mut m, restore, Ok(()));
        assert_eq!(a.take_out(), vec![(t2, Outcome::Done)], "待つ受付が始まる");
        assert_eq!(m.count("unlock"), 1);
    }

    #[test]
    fn superseded_lock_writes_the_fact_but_never_succeeds_or_rolls_back() {
        // 交差の例 2: 置き換えられた画面の lock() が resolve / AbortError 以外で reject。
        for res in [Ok(()), Err("SecurityError".to_string())] {
            let (mut a, mut m) = (Arbiter::default(), Mock::new());
            let t1 = a.submit(&mut m, DOM, Some(L)).unwrap();
            enter_fullscreen(&mut a, &mut m);
            let first = m.last("lock");
            let t2 = a.submit(&mut m, Key::Public, Some(P)).unwrap();
            assert_eq!(a.take_out(), vec![(t1, Outcome::Superseded)]);
            let ok = res.is_ok();
            a.on_lock(&mut m, first, res);
            assert!(a.take_out().is_empty());
            if ok {
                assert_eq!(
                    a.record,
                    Some(Record {
                        orientation: L,
                        owner: Some(DOM)
                    })
                );
            }
            assert_eq!(m.count("unlock"), 0, "巻き戻さない");
            assert_eq!(m.last("portrait"), m.last("lock"), "続く操作が最後の希望へ");
            let id = m.last("lock");
            a.on_lock(&mut m, id, Ok(()));
            a.notified(&mut m);
            assert_eq!(a.take_out(), vec![(t2, Outcome::Done)]);
        }
    }

    #[test]
    fn superseded_fullscreen_only_sets_the_mark() {
        let (mut a, mut m) = (Arbiter::default(), Mock::new());
        a.submit(&mut m, DOM, Some(L)).unwrap();
        let t2 = a.submit(&mut m, Key::Public, None).unwrap();
        enter_fullscreen(&mut a, &mut m);
        assert_eq!(m.count("lock"), 0, "次の段へ進まない");
        assert_eq!(a.take_out().last(), Some(&(t2, Outcome::Done)));
        assert_eq!(m.count("exit"), 1, "印の立った全画面は点検が抜ける");
    }

    #[test]
    fn late_fullscreen_after_expiry_is_exited_by_the_check() {
        let (mut a, mut m) = (Arbiter::default(), Mock::new());
        let t = a.submit(&mut m, DOM, Some(L)).unwrap();
        let fs = m.last("fullscreen");
        let id = m.last("deadline");
        a.on_deadline(&mut m, id);
        assert_eq!(a.take_out(), vec![(t, Outcome::Expired)]);
        m.full = Some(true);
        a.on_fullscreen(&mut m, fs, true);
        assert_eq!(m.count("exit"), 1);
    }

    // ---- 交差の例 ----

    #[test]
    fn public_lock_resolved_before_its_continuation_then_dom_unlocks() {
        let (mut a, mut m) = (Arbiter::default(), Mock::new());
        let pub_t = a.submit(&mut m, Key::Public, Some(L)).unwrap();
        enter_fullscreen(&mut a, &mut m);
        let id = m.last("lock");
        // lock() は resolve 済みだが継続はまだ。DOM の解除は待たされる。
        let dom_t = a.submit(&mut m, DOM, None).unwrap();
        assert_eq!(m.count("unlock"), 0);
        assert_eq!(a.take_out(), vec![(pub_t, Outcome::Superseded)]);
        a.on_lock(&mut m, id, Ok(()));
        assert_eq!(a.take_out(), vec![(dom_t, Outcome::Done)]);
        assert_eq!(m.count("unlock"), 1);
        assert_eq!(a.record, None);
        assert_eq!(m.count("exit"), 1);
        assert_eq!(lock_code(a.recorded(), m.full), 0, "read() は lock: None");
    }

    #[test]
    fn leaving_fullscreen_mid_lock_drops_the_mark_so_others_fullscreen_survives() {
        let (mut a, mut m) = (Arbiter::default(), Mock::new());
        a.submit(&mut m, DOM, Some(L)).unwrap();
        enter_fullscreen(&mut a, &mut m);
        m.full = Some(false);
        a.notified(&mut m);
        assert!(!a.fullscreen_mark);
        let t = a.submit(&mut m, Key::Public, None).unwrap();
        // 他者が全画面に入れた後に、置き換えられた lock() が確定する。
        m.full = Some(true);
        let id = m.last("lock");
        a.on_lock(&mut m, id, Err("AbortError".into()));
        assert_eq!(a.take_out().last(), Some(&(t, Outcome::Done)));
        assert_eq!(m.count("exit"), 0, "他者の全画面は抜けない");
        a.release(&mut m, 7);
        assert_eq!(m.count("exit"), 0);
    }

    #[test]
    fn released_owner_is_unlocked_at_the_stop_point() {
        // 固定していたマウントが解放され、他の入口の固定が失敗して lock(before) で戻る。
        let (mut a, mut m) = (Arbiter::default(), Mock::new());
        locked(&mut a, &mut m, DOM, P);
        a.submit(&mut m, Key::Public, Some(L)).unwrap();
        a.release(&mut m, 7);
        assert_eq!(m.count("unlock"), 0, "操作中は点検しない");
        let id = m.last("lock");
        a.on_lock(&mut m, id, Err("SecurityError".into()));
        let id = m.last("lock");
        a.on_lock(&mut m, id, Ok(()));
        assert_eq!(m.count("unlock"), 1, "止まった時点の点検 1");
        assert_eq!(a.record, None);
        assert_eq!(m.count("exit"), 1, "続く点検 2");
        let id = m.last("exit");
        a.on_exit(&mut m, id);
        assert!(a.released.is_empty(), "止まった時点で捨てる");
    }

    #[test]
    fn release_while_restore_is_in_flight_is_unlocked_at_the_stop_point() {
        let (mut a, mut m) = (Arbiter::default(), Mock::new());
        locked(&mut a, &mut m, DOM, P);
        a.submit(&mut m, Key::Public, Some(L)).unwrap();
        let id = m.last("lock");
        a.on_lock(&mut m, id, Err("SecurityError".into()));
        a.release(&mut m, 7);
        let id = m.last("lock");
        a.on_lock(&mut m, id, Ok(()));
        assert_eq!(m.count("unlock"), 1);
        assert_eq!(a.record, None);
    }

    #[test]
    fn releasing_a_waiting_lock_turns_it_into_an_internal_unlock() {
        let (mut a, mut m) = (Arbiter::default(), Mock::new());
        a.submit(&mut m, Key::Public, Some(L)).unwrap();
        let t = a.submit(&mut m, DOM, Some(P)).unwrap();
        a.release(&mut m, 7);
        assert_eq!(a.target, None);
        enter_fullscreen(&mut a, &mut m);
        let out = a.take_out();
        assert!(out.iter().all(|(x, _)| *x != t), "解放した受付へは届けない");
        assert_eq!(m.count("unlock"), 1);
        assert_eq!(m.count("exit"), 1);
    }

    #[test]
    fn internal_unlock_that_throws_stops_after_one_check() {
        // 交差の例 5・引き継ぎ 6: 同期に投げる unlock() で点検が 1 回で止まり、持ち主 None・記録は残る。
        let (mut a, mut m) = (Arbiter::default(), Mock::new());
        locked(&mut a, &mut m, DOM, P);
        m.unlock_throws = true;
        a.release(&mut m, 7);
        assert_eq!(m.count("unlock"), 1);
        assert_eq!(
            a.record,
            Some(Record {
                orientation: P,
                owner: None
            })
        );
        assert_eq!(lock_code(a.recorded(), m.full), 1, "全画面の間 lock: Some");
        a.notified(&mut m);
        a.release(&mut m, 7);
        assert_eq!(m.count("unlock"), 1, "もう解除を受け付けない");
    }

    #[test]
    fn used_up_mount_back_as_owner_is_cleared_without_calling() {
        let (mut a, mut m) = (Arbiter::default(), Mock::new());
        locked(&mut a, &mut m, DOM, P);
        m.unlock_throws = true;
        a.release(&mut m, 7);
        // 持ち主を消した後でも、解放済みのマウントの持ち主が戻る経路を模す。
        a.record = Some(Record {
            orientation: P,
            owner: Some(DOM),
        });
        a.released = vec![(7, true)];
        a.notified(&mut m);
        assert_eq!(m.count("unlock"), 1);
        assert_eq!(a.record.unwrap().owner, None);
    }
}
