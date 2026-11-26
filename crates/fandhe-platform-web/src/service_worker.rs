//! 専用の Service Worker を登録する土台（#1518）。
//!
//! 契約は crate doc の「Service Worker の登録」節。background-task・background-download の Web 実装が呼び、
//! 前提の確認・登録・登録の検索・`active` 待ちを自分で持たない。保存先・sync tag・Background Fetch と
//! 結果の写像は各機能に残す。登録は解除しない（ページを閉じても動かすのが目的）。
//!
//! 例外の分類（[`service_worker_error_from_name`]）はブラウザに触れない純関数で、全ターゲットで試験する。

/// Service Worker まわりの呼び出しが失敗した理由。各機能はこれを自分の失敗の型へ写す。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceWorkerError {
    /// この環境では使えない（`SecurityError`）。
    Unsupported,
    /// 許可されていない（`NotAllowedError`）。
    PermissionDenied,
    /// それ以外（`name` が無い・未知の `name`、`active` 待ちの打ち切り）。
    Other,
}

/// 例外の `name` だけを [`ServiceWorkerError`] へ分ける。`message` は受け取らない（ログへ出さない）。
/// `register()` のほか、`sync.register()`・`backgroundFetch.fetch()` の reject にも使う。
pub fn service_worker_error_from_name(name: Option<&str>) -> ServiceWorkerError {
    match name {
        Some("SecurityError") => ServiceWorkerError::Unsupported,
        Some("NotAllowedError") => ServiceWorkerError::PermissionDenied,
        _ => ServiceWorkerError::Other,
    }
}

#[cfg(target_arch = "wasm32")]
pub use web::{
    find_service_worker, register_service_worker, service_worker_available,
    wait_service_worker_active,
};

#[cfg(target_arch = "wasm32")]
mod web {
    use js_sys::{Function, Promise, Reflect};
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{RegistrationOptions, ServiceWorkerRegistration, Window};

    use super::{ServiceWorkerError, service_worker_error_from_name};

    /// `active` を確かめる間隔と回数（最大 5 秒。`Instant` は wasm32 で panic するので回数で打ち切る）。
    const ACTIVATION_POLL_INTERVAL_MS: i32 = 50;
    const ACTIVATION_MAX_ATTEMPTS: u32 = 100;

    /// 例外オブジェクトの `name` を読む（`message` は読まない）。
    fn js_error_name(e: &JsValue) -> Option<String> {
        Reflect::get(e, &JsValue::from_str("name"))
            .ok()
            .and_then(|v| v.as_string())
    }

    fn classify(e: &JsValue) -> ServiceWorkerError {
        service_worker_error_from_name(js_error_name(e).as_deref())
    }

    /// secure context で `navigator.serviceWorker` があるか。機能ごとの API（`SyncManager` など）の有無は
    /// 呼び出し側が足して確かめる。
    pub fn service_worker_available(window: &Window) -> bool {
        let navigator: JsValue = window.navigator().into();
        window.is_secure_context()
            && Reflect::has(&navigator, &JsValue::from_str("serviceWorker")).unwrap_or(false)
    }

    /// `register(url, { scope })` が返す登録をそのまま返す（`container.ready()` はページを制御する別の登録を
    /// 返しうるので使わない）。scope は既存の Service Worker と重ならない専用のサブパスを呼び出し側が渡す。
    pub async fn register_service_worker(
        window: &Window,
        url: &str,
        scope: &str,
    ) -> Result<ServiceWorkerRegistration, ServiceWorkerError> {
        let options = RegistrationOptions::new();
        options.set_scope(scope);
        let promise = window
            .navigator()
            .service_worker()
            .register_with_options(url, &options);
        JsFuture::from(promise)
            .await
            .map(JsCast::unchecked_into)
            .map_err(|e| classify(&e))
    }

    /// `getRegistration(scope)` で登録済みの登録を探す（無ければ `None`。登録を作らない）。
    pub async fn find_service_worker(
        window: &Window,
        scope: &str,
    ) -> Result<Option<ServiceWorkerRegistration>, ServiceWorkerError> {
        let promise = window
            .navigator()
            .service_worker()
            .get_registration_with_document_url(scope);
        let r = JsFuture::from(promise).await.map_err(|e| classify(&e))?;
        Ok((!r.is_undefined()).then(|| r.unchecked_into()))
    }

    /// 登録の `active` が埋まるまで待つ。`register()` の Promise は activation を待たずに解決し、`active` が
    /// `null` の間の `sync.register()` は reject されるため。埋まらなければ `Err(Other)`。
    pub async fn wait_service_worker_active(
        window: &Window,
        registration: &ServiceWorkerRegistration,
    ) -> Result<(), ServiceWorkerError> {
        if registration.active().is_some() {
            return Ok(());
        }
        for _ in 0..ACTIVATION_MAX_ATTEMPTS {
            sleep(window, ACTIVATION_POLL_INTERVAL_MS).await;
            if registration.active().is_some() {
                return Ok(());
            }
        }
        Err(ServiceWorkerError::Other)
    }

    /// `setTimeout` 1 回分の待ち。`Closure` は 1 回限りで、発火すると解放される。
    async fn sleep(window: &Window, ms: i32) {
        let promise = Promise::new(&mut |resolve, _reject| {
            let closure: Function = Closure::once_into_js(move || {
                let _ = resolve.call0(&JsValue::NULL);
            })
            .unchecked_into();
            let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(&closure, ms);
        });
        let _ = JsFuture::from(promise).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_names_map() {
        assert_eq!(
            service_worker_error_from_name(Some("SecurityError")),
            ServiceWorkerError::Unsupported
        );
        assert_eq!(
            service_worker_error_from_name(Some("NotAllowedError")),
            ServiceWorkerError::PermissionDenied
        );
        assert_eq!(
            service_worker_error_from_name(Some("InvalidStateError")),
            ServiceWorkerError::Other
        );
        assert_eq!(
            service_worker_error_from_name(None),
            ServiceWorkerError::Other
        );
    }
}
