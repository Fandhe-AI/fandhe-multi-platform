//! iOS の起動を早める包み。`launch::run_ios` だけが使う。契約は `docs/architecture/ios-first-frame.md`。
//!
//! winit 0.30 の iOS は最初の `resumed` を didBecomeActive まで出さず、最初の描画が約 150 ms 待たされる。
//! eframe を `create_native` で自前の event loop に載せ、scene の最初の willEnterForeground
//! （`fandhe_platform_apple::ios_scene_on_first_foreground`）で `UserEvent` を送り、その `user_event` の中で
//! `resumed` を先に 1 回だけ呼ぶ。`about_to_wait` から呼ぶと winit の iOS が redraw の assert で落ちる。
//!
//! 保守の決まり:
//! - eframe を上げるときは、`create_native` があるか・`ApplicationHandler` の全メソッドを渡しているか・
//!   iOS の `resumed` が 2 回呼ばれても安全か（今は 2 回目が再描画の要求だけ）の 3 点を見る。
//! - eframe が winit 0.31 以降へ上がったら（上流は didFinishLaunching の直後に出す）、本モジュールと
//!   callback を消して `run_native` へ戻す。上流は背景起動でも窓を作るため、戻す前に背景起動を確かめる。

/// 起動の状態。`resumed` を 1 回だけ早めることと、終える時を決める（OS に依らない部分）。
#[derive(Debug, Default)]
pub(crate) struct StartGate {
    resumed: bool,
}

/// アプリの寿命。creator が呼ばれたら `Running`、`on_exit` が呼ばれたら `Closed`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Life {
    #[default]
    Pending,
    Running,
    Closed,
}

impl StartGate {
    /// 合図を受けたとき、まだ `resumed` を呼んでいなければ true（呼ぶのは起動の 1 回だけ）。
    pub(crate) fn take_early(&mut self) -> bool {
        !std::mem::replace(&mut self.resumed, true)
    }

    /// OS からの `resumed` を受けた。
    pub(crate) fn on_resumed(&mut self) {
        self.resumed = true;
    }

    /// 各コールバックの後に見る。終えるべきなら理由を返す。
    ///
    /// `create_native` では eframe の終了要求（`event_loop.exit()`）を winit の iOS が無視するため、
    /// `run_native` と同じくプロセスを終える判断をここで持つ。creator は `resumed` の中で同期に呼ばれるので、
    /// `resumed` の後に `Pending` のままなら窓か GPU の初期化に失敗している。
    pub(crate) fn exit_reason(&self, life: Life) -> Option<&'static str> {
        match life {
            Life::Closed => Some("アプリが閉じられた"),
            Life::Pending if self.resumed => Some("窓か GPU の初期化に失敗した"),
            _ => None,
        }
    }
}

#[cfg(target_os = "ios")]
pub(crate) use ios::run;

#[cfg(target_os = "ios")]
mod ios {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::Mutex;

    use eframe::UserEvent;
    use winit::application::ApplicationHandler;
    use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};

    use super::{Life, StartGate};
    use crate::launch::{EguiApp, LaunchContext, LaunchError};

    /// willEnterForeground の callback が使う送り口。C の callback は文脈を持てないため static に置く。
    static EARLY: Mutex<Option<EventLoopProxy<UserEvent>>> = Mutex::new(None);

    extern "C" fn on_first_foreground() {
        let proxy = EARLY.lock().ok().and_then(|mut p| p.take());
        if let Some(proxy) = proxy {
            // 中身は eframe が解釈する再描画の要求。届いた `user_event` で `resumed` を先に呼ぶ。
            let _ = proxy.send_event(UserEvent::RequestRepaint {
                viewport_id: egui::ViewportId::ROOT,
                when: std::time::Instant::now(),
                cumulative_pass_nr: 0,
            });
        }
    }

    /// `creator` が呼ばれたか・`on_exit` が来たかを `Life` に記す包み。
    struct Tracked(Box<dyn EguiApp>, Rc<Cell<Life>>);

    impl EguiApp for Tracked {
        fn update(&mut self, ctx: &egui::Context) {
            self.0.update(ctx);
        }

        fn on_exit(&mut self) {
            self.0.on_exit();
            self.1.set(Life::Closed);
        }

        fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
            self.0.clear_color(visuals)
        }
    }

    struct EarlyStart<'a> {
        inner: eframe::EframeWinitApplication<'a>,
        gate: StartGate,
        life: Rc<Cell<Life>>,
    }

    impl EarlyStart<'_> {
        /// 終えるべきなら `run_native` と同じく保存してからプロセスを終える。
        fn exit_if_done(&mut self, el: &ActiveEventLoop) {
            if let Some(reason) = self.gate.exit_reason(self.life.get()) {
                eprintln!("fandhe: 終了する（{reason}）");
                self.inner.exiting(el);
                std::process::exit(0);
            }
        }
    }

    impl ApplicationHandler<UserEvent> for EarlyStart<'_> {
        fn resumed(&mut self, el: &ActiveEventLoop) {
            self.gate.on_resumed();
            self.inner.resumed(el);
            self.exit_if_done(el);
        }

        fn user_event(&mut self, el: &ActiveEventLoop, event: UserEvent) {
            // 最初の `resumed` より前に届く `UserEvent` は合図だけ（eframe は再描画の送り口を
            // `resumed` の中で作る）。eframe を上げたらこの前提も見る。
            if self.gate.take_early() {
                self.inner.resumed(el);
                self.exit_if_done(el);
            }
            self.inner.user_event(el, event);
            self.exit_if_done(el);
        }

        fn new_events(&mut self, el: &ActiveEventLoop, cause: winit::event::StartCause) {
            self.inner.new_events(el, cause);
        }

        fn window_event(
            &mut self,
            el: &ActiveEventLoop,
            id: winit::window::WindowId,
            event: winit::event::WindowEvent,
        ) {
            self.inner.window_event(el, id, event);
            self.exit_if_done(el);
        }

        fn device_event(
            &mut self,
            el: &ActiveEventLoop,
            id: winit::event::DeviceId,
            event: winit::event::DeviceEvent,
        ) {
            self.inner.device_event(el, id, event);
        }

        fn about_to_wait(&mut self, el: &ActiveEventLoop) {
            self.inner.about_to_wait(el);
        }

        fn suspended(&mut self, el: &ActiveEventLoop) {
            self.inner.suspended(el);
        }

        fn exiting(&mut self, el: &ActiveEventLoop) {
            self.inner.exiting(el);
        }

        fn memory_warning(&mut self, el: &ActiveEventLoop) {
            self.inner.memory_warning(el);
        }
    }

    /// `options` と `build` で eframe を自前の event loop に載せて走らせる。戻るのは起動前の失敗だけ。
    pub(crate) fn run<F>(
        title: &str,
        options: eframe::NativeOptions,
        build: F,
    ) -> Result<(), LaunchError>
    where
        F: FnOnce(&LaunchContext<'_>) -> Box<dyn EguiApp> + 'static,
    {
        let event_loop = EventLoop::<UserEvent>::with_user_event()
            .build()
            .map_err(LaunchError::from_debug)?;
        let life = Rc::new(Cell::new(Life::Pending));
        let tracked = Rc::clone(&life);
        let creator = crate::launch::creator(move |lc| {
            tracked.set(Life::Running);
            Box::new(Tracked(build(lc), tracked)) as Box<dyn EguiApp>
        });
        let inner = eframe::create_native(title, options, creator, &event_loop);
        if let Ok(mut slot) = EARLY.lock() {
            *slot = Some(event_loop.create_proxy());
        }
        fandhe_platform_apple::ios_scene_on_first_foreground(on_first_foreground);
        let mut app = EarlyStart {
            inner,
            gate: StartGate::default(),
            life,
        };
        event_loop
            .run_app(&mut app)
            .map_err(LaunchError::from_debug)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn early_resume_happens_once_at_launch() {
        let mut gate = StartGate::default();
        assert!(gate.take_early());
        assert!(!gate.take_early());
    }

    #[test]
    fn no_early_resume_after_os_resumed() {
        let mut gate = StartGate::default();
        gate.on_resumed();
        assert!(!gate.take_early());
    }

    #[test]
    fn exits_when_creator_was_not_called_after_resumed() {
        let mut gate = StartGate::default();
        assert_eq!(gate.exit_reason(Life::Pending), None);
        gate.on_resumed();
        assert!(gate.exit_reason(Life::Pending).is_some());
        assert_eq!(gate.exit_reason(Life::Running), None);
    }

    #[test]
    fn exits_when_app_was_closed() {
        let mut gate = StartGate::default();
        gate.on_resumed();
        assert!(gate.exit_reason(Life::Closed).is_some());
    }
}
