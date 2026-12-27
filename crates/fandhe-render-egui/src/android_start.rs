//! Android の起動を早める包み。`launch::run_android` だけが使う。契約は `docs/architecture/android-first-frame.md`。
//!
//! eframe は GPU（instance・adapter・device）を最初の `resumed`（窓が来たとき）の中で作り始めるため、
//! 窓を待つ間が空く。窓に依らない GPU の用意を別スレッドで先に始め、窓が来たら出来たものを eframe へ渡す。
//!
//! 保守の決まり: eframe か winit を上げるときは、契約の「保守の決まり」の点を見る。

use std::future::Future;
use std::task::{Context, Poll, Waker};

/// `future` を 1 回だけ進め、出来ていれば値を返す。
///
/// wgpu の native の `request_adapter`・`request_device` は最初の `poll` で終わるため、実行器を持たない。
/// 終わらなければ `None`（呼び出し元は eframe に作らせる）。
fn ready<T>(future: impl Future<Output = T>) -> Option<T> {
    match std::pin::pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(value) => Some(value),
        Poll::Pending => None,
    }
}

#[cfg(target_os = "android")]
pub(crate) use android::run;

#[cfg(target_os = "android")]
mod android {
    use std::cell::Cell;
    use std::rc::Rc;

    use eframe::egui_wgpu::{WgpuSetup, WgpuSetupCreateNew, WgpuSetupExisting};
    use eframe::{wgpu, UserEvent};
    use winit::application::ApplicationHandler;
    use winit::event::{DeviceEvent, DeviceId, StartCause, WindowEvent};
    use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
    use winit::platform::android::activity::AndroidApp;
    use winit::platform::android::EventLoopBuilderExtAndroid as _;
    use winit::platform::pump_events::{EventLoopExtPumpEvents as _, PumpStatus};
    use winit::window::WindowId;

    use super::ready;
    use crate::launch::{EguiApp, LaunchContext, LaunchError};

    /// eframe が `CreateNew` で作るものと同じ instance・adapter・device を、窓なしで作る。
    ///
    /// 窓との相性を見ずに adapter を選んでよいのは、Vulkan の仕様が Android のすべての物理デバイスと
    /// キューファミリーに、任意の窓へ表示できることを求めているため（`VK_KHR_android_surface`）。
    fn create_gpu(setup: &WgpuSetupCreateNew) -> Option<WgpuSetupExisting> {
        let instance = wgpu::Instance::new(&setup.instance_descriptor);
        let adapter = ready(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: setup.power_preference,
            ..Default::default()
        }))?
        .ok()?;
        let (device, queue) =
            ready(adapter.request_device(&(setup.device_descriptor)(&adapter)))?.ok()?;
        Some(WgpuSetupExisting {
            instance,
            adapter,
            device,
            queue,
        })
    }

    /// 最初の窓（`resumed`）が来たことだけを見る。
    #[derive(Default)]
    struct FirstWindow(bool);

    impl ApplicationHandler<UserEvent> for FirstWindow {
        fn resumed(&mut self, _: &ActiveEventLoop) {
            self.0 = true;
        }

        fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
    }

    /// [`FirstWindow`] が受けた `resumed` を、次の周回の頭で 1 回だけ eframe へ渡し直す。ほかは素通し。
    struct Replay<'a> {
        inner: eframe::EframeWinitApplication<'a>,
        resumed: bool,
    }

    impl ApplicationHandler<UserEvent> for Replay<'_> {
        /// winit は各周回で、OS のイベントより前にこれを呼ぶ。ここで渡せば、窓の直後に来る
        /// フォーカスのイベントを eframe が取りこぼさない（落とすと egui がフォーカスの無い状態のままになる）。
        fn new_events(&mut self, el: &ActiveEventLoop, cause: StartCause) {
            if !std::mem::replace(&mut self.resumed, true) {
                self.inner.resumed(el);
            }
            self.inner.new_events(el, cause);
        }

        fn resumed(&mut self, el: &ActiveEventLoop) {
            self.inner.resumed(el);
        }

        fn user_event(&mut self, el: &ActiveEventLoop, event: UserEvent) {
            self.inner.user_event(el, event);
        }

        fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
            self.inner.window_event(el, id, event);
        }

        fn device_event(&mut self, el: &ActiveEventLoop, id: DeviceId, event: DeviceEvent) {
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

    /// GPU の用意を先に始め、窓が来たら eframe を走らせる。`setup` は `options` の `wgpu_setup` に入れるもので、
    /// 先に用意できなければそのまま eframe に作らせる。
    pub(crate) fn run<F>(
        app: AndroidApp,
        title: &str,
        setup: WgpuSetupCreateNew,
        mut options: eframe::NativeOptions,
        build: F,
    ) -> Result<(), LaunchError>
    where
        F: FnOnce(&LaunchContext<'_>) -> Box<dyn EguiApp> + 'static,
    {
        // 窓を待つこのスレッドは塞げない（Activity の onStart・onResume が、ここの応答を UI スレッドで待つ）。
        let gpu = {
            let setup = setup.clone();
            std::thread::Builder::new()
                .name("fandhe-gpu-init".into())
                .spawn(move || create_gpu(&setup))
        };
        let mut event_loop = EventLoop::<UserEvent>::with_user_event()
            .with_android_app(app)
            .build()
            .map_err(LaunchError::from_debug)?;
        let mut first = FirstWindow::default();
        while !first.0 {
            if let PumpStatus::Exit(_) = event_loop.pump_app_events(None, &mut first) {
                return Ok(());
            }
        }

        let gpu = gpu.ok().and_then(|gpu| gpu.join().ok().flatten());
        options.wgpu_options.wgpu_setup = gpu.map_or(WgpuSetup::CreateNew(setup), Into::into);

        let started = Rc::new(Cell::new(false));
        let creator = crate::launch::creator({
            let started = Rc::clone(&started);
            move |lc| {
                started.set(true);
                build(lc)
            }
        });
        let inner = eframe::create_native(title, options, creator, &event_loop);
        // 次の周回を待たずに回す。2 周目からは eframe が決める。
        event_loop.set_control_flow(ControlFlow::Poll);
        event_loop
            .run_app(&mut Replay {
                inner,
                resumed: false,
            })
            .map_err(LaunchError::from_debug)?;
        if started.get() {
            Ok(())
        } else {
            Err(LaunchError::from_debug("窓か GPU の初期化に失敗した"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ready;

    #[test]
    fn ready_は_1_回で終わる_future_だけ値を返す() {
        assert_eq!(ready(async { 7 }), Some(7));
        assert_eq!(ready(std::future::pending::<i32>()), None);
    }
}
