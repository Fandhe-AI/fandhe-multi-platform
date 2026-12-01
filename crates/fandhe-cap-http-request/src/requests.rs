//! 非同期の入口（begin / poll / discard）と、上限つきで複数の要求を持つ表（docs/architecture/http-request.md §7）。
//!
//! HTTP の要求は OS の資源を取り合わないため、1 件の追跡（`RequestSlot`）ではなく上限 [`MAX_IN_FLIGHT`] 件の表を持つ
//! （capability-crate-contract.md §3.2 の例外）。ネイティブは要求ごとにスレッドを起こし、共有の `ureq::Agent` で送る。
//! Web（wasm32）は `spawn_local` で `fetch` し（`web.rs`）、discard・終了処理で `AbortController` を `abort` する。
//!
//! 守る: 結果は要求ごとに 1 回だけ届く（スレッドが panic しても `Internal` で 1 回）。id は使い回さず、discard した id の
//! 結果は捨てる。表の要求・未取得の結果・discard の後もまだ走る送信（スレッド・`fetch`）の合計が上限を超えない。
//! 守らない: discard した要求をサーバーが処理しないこと、同時の要求の到着順（§7.5）。`ureq` が名前解決のために
//! 起こすスレッドは上限に数えない（期限で待ちを打ち切った後も、OS の名前解決が戻るまで残る）。

use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::contract::{Request, Response, validate};
use crate::error::HttpRequestError;

/// 同時の要求の上限（§7.2）。
const MAX_IN_FLIGHT: usize = 4;
/// 結果を置かずに終わった処理の結果（§7.3）。
const LOST: HttpRequestError = HttpRequestError::Internal("http_request lost");

type Outcome = Result<Response, HttpRequestError>;

/// プロセスで 1 つの表。試験は別の表を作る。
static REQUESTS: Requests = Requests::new();

/// 要求の表。1 つのロックで守り、どのスレッドから触ってもよい（§7.3）。
pub(crate) struct Requests(Mutex<Table>);

struct Table {
    /// 次に渡す id。1 から数え、使い回さない。
    next_id: u64,
    /// (id, 結果)。結果が `None` なら進行中。上限が 4 件なので線形に探す。
    entries: Vec<(u64, Option<Outcome>)>,
    /// discard・終了処理で表から消した後も、まだ終わっていない処理の数。
    orphans: usize,
}

impl Requests {
    const fn new() -> Self {
        Self(Mutex::new(Table {
            next_id: 1,
            entries: Vec::new(),
            orphans: 0,
        }))
    }

    fn lock(&self) -> MutexGuard<'_, Table> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 枠を取って進行中の id を返す。上限なら `Busy`。結果は返した [`Delivery`] が 1 回だけ置く。
    fn reserve(&'static self) -> Result<Delivery, HttpRequestError> {
        let mut t = self.lock();
        if t.entries.len() + t.orphans >= MAX_IN_FLIGHT {
            return Err(HttpRequestError::Busy);
        }
        let id = t.next_id;
        t.next_id += 1;
        t.entries.push((id, None));
        Ok(Delivery {
            requests: self,
            id,
            outcome: Err(LOST),
        })
    }

    /// 枠を取り、`work` を別のスレッドで走らせて id を返す。上限なら `Busy`。
    #[cfg(not(target_arch = "wasm32"))]
    fn start(
        &'static self,
        work: impl FnOnce() -> Outcome + Send + 'static,
    ) -> Result<u64, HttpRequestError> {
        let delivery = self.reserve()?;
        let id = delivery.id;
        // 起こせなかったときは closure ごと `delivery` が落ち、`LOST` が 1 回届く（失われた要求として扱う）。
        let _ = std::thread::Builder::new()
            .name("fandhe-http-request".into())
            .spawn(move || {
                let mut delivery = delivery;
                delivery.outcome = work();
            });
        Ok(id)
    }

    /// 処理の結果を置く。表に無い（discard・終了処理で消した）id なら捨てて、まだ走る処理の数を減らす。
    fn complete(&self, id: u64, outcome: Outcome) {
        {
            let mut t = self.lock();
            match t.entries.iter_mut().find(|(i, _)| *i == id) {
                Some((_, slot)) => *slot = Some(outcome),
                None => t.orphans = t.orphans.saturating_sub(1),
            }
        }
        // 結果が届いた・枠が空いたことを、毎フレーム poll する effect に知らせる。ロックを放してから呼ぶ。
        fandhe_runtime::request_repaint();
    }

    fn poll(&self, id: u64) -> Option<Outcome> {
        let mut t = self.lock();
        let at = t
            .entries
            .iter()
            .position(|(i, o)| *i == id && o.is_some())?;
        t.entries.swap_remove(at).1
    }

    fn discard(&self, id: u64) -> bool {
        let mut t = self.lock();
        let Some(at) = t.entries.iter().position(|(i, _)| *i == id) else {
            return false;
        };
        if t.entries.swap_remove(at).1.is_none() {
            t.orphans += 1;
        }
        true
    }

    /// 表を空にする。進行中の処理は終わるまで上限に数える（ネイティブは止められず期限まで、Web は取り消しが届くまで）。
    fn clear(&self) {
        let mut t = self.lock();
        let running = t.entries.iter().filter(|(_, o)| o.is_none()).count();
        t.orphans += running;
        t.entries.clear();
    }
}

/// 処理の結果を 1 回だけ届ける。落ちたときに置く（ネイティブはスレッドの終わり、panic を含む。Web は完了の手の後、§7.3）。
struct Delivery {
    requests: &'static Requests,
    id: u64,
    outcome: Outcome,
}

impl Drop for Delivery {
    fn drop(&mut self) {
        let outcome = std::mem::replace(&mut self.outcome, Err(LOST));
        self.requests.complete(self.id, outcome);
    }
}

/// 終了処理と、カタログの画面を離れたときの片付け（画面が出した要求だけ、§7.4）を登録する。同じ id の登録は 1 件に
/// まとまるため、両方をここで登録する（driver.rs もこれを呼ぶ）。
pub(crate) fn register_teardown() {
    fandhe_runtime::teardown::register(
        fandhe_runtime::teardown::Teardown::new("http-request")
            .on_exit(crate::shutdown)
            .on_screen_drop(crate::driver::release_screen_requests),
    );
}

/// アプリの終了で表を空にする（§7.4）。ネイティブは送信中の処理を止められず、期限（15 秒）までに終わって結果は
/// 捨てられる。Web は送信中の `fetch` をすべて取り消す。2 回呼んでも、使われていなくても安全。
pub fn shutdown() {
    REQUESTS.clear();
    #[cfg(target_arch = "wasm32")]
    crate::web::abort_all();
}

/// `request` を検証（§4）し、送信を始めて id（1 以上）を返す。外れたら通信せずに `InvalidRequest`、
/// 同時の要求（未取得の結果を含む）が 4 件なら `Busy`（`poll` か `discard` で空ける）。
///
/// 結果は [`poll_http_request`] で取り出す。届いたら次のフレームを起こす。Web（wasm32）はメインスレッドから呼ぶ。
pub fn begin_http_request(request: Request) -> Result<u64, HttpRequestError> {
    register_teardown();
    validate(&request)?;
    #[cfg(not(target_arch = "wasm32"))]
    {
        let agent = crate::native::agent();
        REQUESTS.start(move || crate::native::send(agent, &request))
    }
    #[cfg(target_arch = "wasm32")]
    {
        let delivery = REQUESTS.reserve()?;
        let id = delivery.id;
        crate::web::spawn(id, request, move |outcome| {
            let mut delivery = delivery;
            delivery.outcome = outcome;
        });
        Ok(id)
    }
}

/// 試験用。プロセスの表で使っている枠の数（表の要求と、discard の後もまだ走る処理）。
#[cfg(test)]
pub(crate) fn in_use_for_test() -> usize {
    let t = REQUESTS.lock();
    t.entries.len() + t.orphans
}

/// [`begin_http_request`] の結果を 1 回だけ取り出す。進行中・知らない id・取り出し済み・discard 済みは `None`。
pub fn poll_http_request(request_id: u64) -> Option<Result<Response, HttpRequestError>> {
    register_teardown();
    REQUESTS.poll(request_id)
}

/// 要求を表から消す。表にあれば `true`。送信中なら結果は届いても捨てる。
///
/// サーバーが処理しないことは意味しない（既に受け取って処理していることがある）。ネイティブの送信中の処理は期限までに
/// 終わり、それまで上限に数える。Web は送信中の `fetch` を取り消し、取り消しが届くまで（次のフレームまでに）上限に数える。
pub fn discard_http_request(request_id: u64) -> bool {
    register_teardown();
    let found = REQUESTS.discard(request_id);
    #[cfg(target_arch = "wasm32")]
    if found {
        crate::web::abort(request_id);
    }
    found
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::contract::Method;
    use crate::test_server::{held, reply, serve};
    use std::time::{Duration, Instant};

    fn table() -> &'static Requests {
        Box::leak(Box::new(Requests::new()))
    }

    fn in_use(r: &Requests) -> usize {
        let t = r.lock();
        t.entries.len() + t.orphans
    }

    /// `cond` が成り立つまで待つ（起きることを待つだけで、起きないことの確認には使わない）。
    fn wait_until(mut cond: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !cond() {
            assert!(Instant::now() < deadline, "10 秒待っても起きなかった");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn wait_poll(r: &Requests, id: u64) -> Outcome {
        let mut got = None;
        wait_until(|| {
            got = r.poll(id);
            got.is_some()
        });
        got.expect("届いた")
    }

    fn get(r: &'static Requests, url: &str) -> Result<u64, HttpRequestError> {
        let request = Request::new(Method::Get, url);
        r.start(move || crate::native::send(crate::native::agent(), &request))
    }

    #[test]
    fn result_is_delivered_once() {
        let url = serve(|_| reply("201 Created", "Content-Type: text/plain\r\n", b"ok"));
        let r = table();
        let id = get(r, &url).expect("始まる");
        assert!(id >= 1);
        let res = wait_poll(r, id).expect("成功");
        assert_eq!((res.status, res.body.as_slice()), (201, &b"ok"[..]));
        assert_eq!(r.poll(id), None, "2 回目は届かない");
        assert!(!r.discard(id), "取り出し済みは表に無い");
        assert_eq!((r.poll(0), r.discard(0)), (None, false));
    }

    #[test]
    fn busy_at_limit_and_discarded_results_are_dropped() {
        let (url, release) = held();
        let r = table();
        let ids: Vec<u64> = (0..MAX_IN_FLIGHT)
            .map(|_| get(r, &url).expect("上限までは始まる"))
            .collect();
        assert_eq!(get(r, &url), Err(HttpRequestError::Busy));
        // discard しても送信中の処理は上限に数える。
        assert!(r.discard(ids[0]));
        assert!(!r.discard(ids[0]));
        assert_eq!(get(r, &url), Err(HttpRequestError::Busy));
        assert_eq!(r.poll(ids[1]), None, "進行中は None");

        drop(release);
        for &id in &ids[1..] {
            assert_eq!(wait_poll(r, id).map(|res| res.status), Ok(200));
        }
        wait_until(|| in_use(r) == 0);
        assert_eq!(r.poll(ids[0]), None, "discard した id の結果は届かない");
        let next = get(r, &url).expect("空いたら始まる");
        assert!(next > ids[MAX_IN_FLIGHT - 1], "id は使い回さない");
    }

    #[test]
    fn clear_drops_entries_and_counts_running_work() {
        let (url, release) = held();
        let r = table();
        let running = get(r, &url).expect("始まる");
        r.clear();
        r.clear();
        assert_eq!(r.poll(running), None);
        assert_eq!(in_use(r), 1, "送信中の処理は終わるまで数える");
        drop(release);
        wait_until(|| in_use(r) == 0);
        assert_eq!(r.poll(running), None);
    }

    #[test]
    #[allow(clippy::panic)]
    fn panicked_work_is_reported_once_as_lost() {
        let r = table();
        let id = r.start(|| panic!("試験の panic")).expect("始まる");
        assert_eq!(wait_poll(r, id), Err(LOST));
        assert_eq!(r.poll(id), None);
        assert_eq!(in_use(r), 0);
    }

    #[test]
    fn begin_validates_before_using_an_id() {
        assert_eq!(
            begin_http_request(Request::new(Method::Get, "http://example.com/")),
            Err(HttpRequestError::InvalidRequest("unsupported url"))
        );
        let url = serve(|_| reply("204 No Content", "", b""));
        let id = begin_http_request(Request::new(Method::Get, url)).expect("始まる");
        let mut got = None;
        wait_until(|| {
            got = poll_http_request(id);
            got.is_some()
        });
        assert_eq!(got.map(|r| r.map(|res| res.status)), Some(Ok(204)));
        assert!(fandhe_runtime::teardown::registered("http-request"));
    }
}
