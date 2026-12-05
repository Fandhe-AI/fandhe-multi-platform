//! デスクトップのカメラ撮影の共通部分（Issue #1674）。同時 1 件・取り消し・解放を持つ。
//!
//! 契約は `docs/architecture/desktop-camera-capture.md`。OS の呼び出しは `windows.rs`・`macos.rs`
//! （`Handle`・`close`・`Session::capture`）に置く。

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, MutexGuard};

use crate::CameraError;

pub(crate) const INTERNAL: CameraError = CameraError::Internal("camera");

/// 撮影中のスレッドへ届く合図。
pub(crate) enum Event {
    /// 保留中の操作が終わった（取り消しを含む）。
    Done(Result<(), CameraError>),
    /// 撮影をやめて、この失敗を返す。
    Stop(CameraError),
}

/// 進行中の撮影（同時 1 件）と、画面の世代、閉じられなかったカメラ。
pub(crate) struct Slot<C> {
    /// 画面の破棄ごとに進む。破棄より前に作った画面の撮影を、後から始めない。
    screen: u64,
    /// 持ち主（画面なら世代、公開入口なら `None`）と合図の送り口。
    running: Option<(Option<u64>, Sender<Event>)>,
    /// 閉じ直せるまで、次の撮影を始めない。
    unclosed: Option<C>,
    /// 撮影中に画面が破棄された。その撮影が、登録を外す前に閉じ直す。
    reclose: bool,
}

impl<C> Slot<C> {
    const fn new() -> Self {
        Self {
            screen: 0,
            running: None,
            unclosed: None,
            reclose: false,
        }
    }

    fn begin(&mut self, owner: Option<u64>, tx: Sender<Event>) -> Result<(), CameraError> {
        if owner.is_some_and(|screen| screen != self.screen) {
            return Err(CameraError::Cancelled("camera"));
        }
        if self.running.is_some() {
            return Err(CameraError::Internal("camera busy"));
        }
        self.running = Some((owner, tx));
        Ok(())
    }

    /// 世代を進め、画面の撮影を取り消す。呼び出し側が閉じ直しを始めるべきなら真。
    fn drop_screen(&mut self) -> bool {
        self.screen += 1;
        if matches!(self.running, Some((Some(_), _))) {
            self.stop();
        }
        if self.running.is_some() {
            self.reclose = true;
            return false;
        }
        self.unclosed.is_some()
    }

    fn stop(&self) {
        if let Some((_, tx)) = &self.running {
            let _ = tx.send(Event::Stop(CameraError::Cancelled("camera")));
        }
    }
}

fn lock<C>(slot: &Mutex<Slot<C>>) -> MutexGuard<'_, Slot<C>> {
    slot.lock().unwrap_or_else(|e| e.into_inner())
}

/// 1 回の撮影の合図の受け口。
pub(crate) struct Session {
    pub(crate) tx: Sender<Event>,
    rx: Receiver<Event>,
}

impl Session {
    /// `Stop` が届いていれば、その失敗を返す。
    pub(crate) fn check_stop(&self) -> Result<(), CameraError> {
        match self.rx.try_recv() {
            Ok(Event::Stop(e)) => Err(e),
            _ => Ok(()),
        }
    }

    /// 1 段を進めて、操作の終わりを待つ。`Stop` が先に届いていれば始めず、途中なら `cancel` して終わりを待つ。
    pub(crate) fn stage<Op>(
        &self,
        start: impl FnOnce() -> Result<Op, CameraError>,
        cancel: impl Fn(&Op),
    ) -> Result<(), CameraError> {
        self.check_stop()?;
        let op = start()?;
        let mut stopped = None;
        loop {
            match self.rx.recv() {
                Ok(Event::Done(result)) => return stopped.map_or(result, Err),
                Ok(Event::Stop(e)) => {
                    cancel(&op);
                    stopped.get_or_insert(e);
                }
                Err(_) => return Err(INTERNAL),
            }
        }
    }
}

/// 1 件の撮影を受け付けて終わらせる。前に閉じられなかったカメラを先に閉じ直し、閉じられなければ `shoot` を呼ばない。
///
/// 撮影中に画面が破棄されていたら、残ったカメラを登録を外す前に閉じ直す（破棄の側は閉じ直しを始めないため）。
fn run<C, T>(
    slot: &Mutex<Slot<C>>,
    owner: Option<u64>,
    close: impl Fn(&C) -> bool,
    shoot: impl FnOnce(&Session) -> Result<T, CameraError>,
) -> Result<T, CameraError> {
    let (tx, rx) = channel();
    let session = Session { tx, rx };
    lock(slot).begin(owner, session.tx.clone())?;
    let unclosed = lock(slot).unclosed.take();
    let result = unclosed
        .map_or(Ok(()), |camera| release(slot, camera, &close, Ok(())))
        .and_then(|()| shoot(&session));
    loop {
        let mut s = lock(slot);
        let reclose = std::mem::take(&mut s.reclose);
        let Some(camera) = s.unclosed.take_if(|_| reclose) else {
            s.running = None;
            break;
        };
        drop(s);
        let _ = release(slot, camera, &close, Ok(()));
    }
    // ここから先に `Stop` は届かない。届いていれば、撮れていても成功にしない。
    result.and_then(|value| session.check_stop().map(|()| value))
}

/// カメラを閉じて、撮影の結果を返す。閉じられなければカメラを残し、撮れていても取り消しでも失敗にする。
pub(crate) fn release<C>(
    slot: &Mutex<Slot<C>>,
    camera: C,
    close: impl Fn(&C) -> bool,
    shot: Result<(), CameraError>,
) -> Result<(), CameraError> {
    if close(&camera) {
        return shot;
    }
    lock(slot).unclosed = Some(camera);
    match shot {
        Ok(()) | Err(CameraError::Cancelled(_)) => Err(INTERNAL),
        failed => failed,
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) use os::{DesktopCamera, SLOT};

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod os {
    use std::sync::Mutex;

    use fandhe_runtime::teardown::{Teardown, register};

    use super::{Session, Slot, lock, run};
    #[cfg(target_os = "macos")]
    use crate::macos::{Handle, close};
    #[cfg(target_os = "windows")]
    use crate::windows::{Handle, close};
    use crate::{Camera, CameraError, Image};

    pub(crate) static SLOT: Mutex<Slot<Handle>> = Mutex::new(Slot::new());

    /// 既定のカメラ。`capture` は撮り終わるまで戻らないため、UI スレッドから呼ばない。
    pub(crate) struct DesktopCamera {
        screen: Option<u64>,
    }

    impl DesktopCamera {
        /// 公開入口の撮影。画面の破棄では止まらない。
        pub(crate) fn public() -> Self {
            register_teardown();
            Self { screen: None }
        }

        /// 画面の撮影。UI スレッドで作る（作った後に画面が破棄されたら撮らない）。
        pub(crate) fn screen() -> Self {
            register_teardown();
            Self {
                screen: Some(lock(&SLOT).screen),
            }
        }
    }

    fn register_teardown() {
        register(
            Teardown::new("camera-capture")
                .on_exit(|| lock(&SLOT).stop())
                .on_screen_drop(drop_screen),
        );
    }

    fn drop_screen() {
        if lock(&SLOT).drop_screen() {
            // 閉じ直すだけ。UI スレッドを止めない。スレッドを作れなければ、次の撮影が閉じ直す。
            let _ = std::thread::Builder::new().spawn(|| run(&SLOT, None, close, |_| Ok(())));
        }
    }

    impl Camera for DesktopCamera {
        fn capture(&self) -> Result<Image, CameraError> {
            run(&SLOT, self.screen, close, Session::capture)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    const STOP: Event = Event::Stop(CameraError::Cancelled("camera"));

    fn session() -> Session {
        let (tx, rx) = channel();
        Session { tx, rx }
    }

    /// 取り消しは操作を止め、操作が終わってから返す（撮れていても成功にしない）。
    #[test]
    fn stop_cancels_and_waits_for_the_operation() {
        let s = session();
        let cancelled = Cell::new(false);
        let result = s.stage(
            || s.tx.send(STOP).map_err(|_| INTERNAL),
            |()| {
                cancelled.set(true);
                s.tx.send(Event::Done(Ok(()))).unwrap();
            },
        );
        assert!(cancelled.get());
        assert!(matches!(result, Err(CameraError::Cancelled("camera"))));
        assert!(s.rx.try_recv().is_err(), "操作の終わりを受け取ってから返す");
    }

    /// 初期化の完了の直後に画面が破棄されたら、撮影を始めない。
    #[test]
    fn stop_after_a_stage_prevents_the_next_one() {
        let s = session();
        let done = || s.tx.send(Event::Done(Ok(()))).map_err(|_| INTERNAL);
        let init = s.stage(
            || done().and_then(|()| s.tx.send(STOP).map_err(|_| INTERNAL)),
            |()| {},
        );
        assert!(init.is_ok());
        let started = Cell::new(false);
        let photo = s.stage(
            || {
                started.set(true);
                done()
            },
            |()| {},
        );
        assert!(!started.get());
        assert!(matches!(photo, Err(CameraError::Cancelled("camera"))));
    }

    /// 最後の段の後に届いた取り消しも、成功にしない。
    #[test]
    fn stop_before_the_end_is_not_a_success() {
        let slot = Mutex::new(Slot::<()>::new());
        let result = run(
            &slot,
            Some(0),
            |()| true,
            |_| {
                lock(&slot).drop_screen();
                Ok(())
            },
        );
        assert!(matches!(result, Err(CameraError::Cancelled("camera"))));
    }

    /// 閉じられなかったカメラを閉じ直せるまで、次の撮影を始めない。
    #[test]
    fn unclosed_camera_blocks_the_next_capture() {
        let slot = Mutex::new(Slot::new());
        let shots = Cell::new(0);
        let capture = |closes: bool, shot| {
            run(
                &slot,
                None,
                |_| closes,
                |_| {
                    shots.set(shots.get() + 1);
                    release(&slot, "camera", |_| closes, shot)
                },
            )
        };
        assert!(matches!(
            capture(false, Ok(())),
            Err(CameraError::Internal("camera"))
        ));
        assert!(matches!(
            capture(false, Ok(())),
            Err(CameraError::Internal("camera"))
        ));
        assert_eq!(shots.get(), 1, "閉じ直せない間は撮らない");
        assert!(capture(true, Ok(())).is_ok());
        assert_eq!(shots.get(), 2);

        // 取り消しは失敗に変え、ほかの失敗はそのまま返す。
        let cancelled = Err(CameraError::Cancelled("camera"));
        assert!(matches!(
            capture(false, cancelled),
            Err(CameraError::Internal("camera"))
        ));
        assert!(capture(true, Ok(())).is_ok());
        let denied = Err(CameraError::PermissionDenied("camera"));
        assert!(matches!(
            capture(false, denied),
            Err(CameraError::PermissionDenied("camera"))
        ));
    }

    /// macOS の撮影中の取り消しでカメラを止められず、写真の完了も届かなくても、撮影は終わる。カメラは次の撮影で閉じ直す。
    #[test]
    fn failed_close_on_stop_ends_the_capture() {
        static SLOT: Mutex<Slot<()>> = Mutex::new(Slot::new());
        let (tx, rx) = channel();
        // 待ち続ける不具合を、試験の停止でなく失敗にする。
        std::thread::spawn(move || {
            let stuck = |_: &()| false;
            let _ = tx.send(run(&SLOT, None, stuck, |s| {
                let start = || s.tx.send(STOP).map_err(|_| INTERNAL);
                let shot = crate::macos::take_photo(s, start);
                release(&SLOT, (), stuck, shot)
            }));
        });
        let result = rx.recv_timeout(std::time::Duration::from_secs(10));
        assert!(matches!(result, Ok(Err(CameraError::Internal("camera")))));
        assert!(lock(&SLOT).unclosed.is_some());
        assert!(run(&SLOT, None, |()| true, |_| Ok(())).is_ok());
        assert!(lock(&SLOT).unclosed.is_none());
    }

    /// 閉じられなかったカメラを残してから登録を外すまでに画面が破棄されても、登録を外す前に閉じ直す。
    #[test]
    fn screen_drop_before_the_end_recloses_the_camera() {
        let slot = Mutex::new(Slot::new());
        let closes = Cell::new(0);
        let close = |_: &&str| {
            closes.set(closes.get() + 1);
            closes.get() > 1
        };
        let result = run(&slot, None, close, |_| {
            let shot = release(&slot, "camera", close, Ok(()));
            // 撮影中なので、破棄の側は閉じ直しを始めない。
            assert!(!lock(&slot).drop_screen());
            shot
        });
        assert!(matches!(result, Err(CameraError::Internal("camera"))));
        assert_eq!(closes.get(), 2);
        let slot = lock(&slot);
        assert!(slot.unclosed.is_none() && slot.running.is_none());
    }

    /// 撮影中でなければ、破棄の側が閉じ直しを始める。
    #[test]
    fn screen_drop_while_idle_starts_the_reclose() {
        let mut slot = Slot::new();
        assert!(!slot.drop_screen());
        slot.unclosed = Some(());
        assert!(slot.drop_screen());
    }

    #[test]
    fn screen_drop_stops_only_the_screen_capture() {
        let mut slot = Slot::<()>::new();
        let (tx, rx) = channel();
        slot.begin(Some(0), tx.clone()).unwrap();
        assert!(matches!(
            slot.begin(None, tx.clone()),
            Err(CameraError::Internal("camera busy"))
        ));
        slot.drop_screen();
        assert!(matches!(rx.try_recv(), Ok(Event::Stop(_))));

        // 破棄より前に作った画面の撮影は、後から始まらない。
        slot.running = None;
        assert!(matches!(
            slot.begin(Some(0), tx.clone()),
            Err(CameraError::Cancelled("camera"))
        ));

        // 公開入口の撮影は、画面の破棄では止まらず、終了処理で止まる。
        slot.begin(None, tx).unwrap();
        slot.drop_screen();
        assert!(rx.try_recv().is_err());
        slot.stop();
        assert!(matches!(rx.try_recv(), Ok(Event::Stop(_))));
    }
}
