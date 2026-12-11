//! iOS の App Attest の鍵の状態機械（`docs/architecture/app-attest-ios.md` 3〜5 節）。
//!
//! 1 インストールに鍵を 1 つ持ち、最初の要求で attestation、以後は同じ鍵の assertion を返す。
//! OS の操作と keyId の保存は [`Backend`] が持ち、ここは状態・実行中の印・鍵の番号・鍵を作った回数を
//! 1 つのロックで守る。OS の操作は専用のスレッドで完了まで待ち、期限は待つ要求だけが持つ。

use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::contract::{
    ATTEST_DEADLINE, Assertion, Attestation, Attested, Challenge, KEY_LIMIT, KEYSTORE, KeyNumber,
    Proof, SERVER_UNAVAILABLE, TIMEOUT, TOO_LARGE, check_proof,
};
use crate::error::AppAttestError;

/// 1 プロセスで鍵を作る回数の上限（最初の 1 本と作り直し 1 回）。
const MAX_KEYS_PER_PROCESS: u32 = 2;
/// `attestKey` を始める残り時間の下限。仮の値で、実機で見直す。
pub(crate) const MIN_ATTEST_LEFT: Duration = Duration::from_secs(ATTEST_DEADLINE.as_secs() / 2);
/// 上の識別子に当てはまらない OS の失敗。
const OTHER: &str = "app_attest";

/// OS が返した keyId。インストールを指す識別子のため、`Debug` で値を伏せる（設計書 7 節）。
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct KeyId(pub(crate) String);

impl fmt::Debug for KeyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("KeyId(<redacted>)")
    }
}

/// 保存する中身。keyId と「attest 済みか」の印だけ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Stored {
    Generated(KeyId),
    Attested(KeyId),
}

/// 保存の読み込みの失敗。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoadError {
    /// I/O の失敗・保護で開けない。鍵を作らずに要求を失敗させる。
    Unreadable,
    /// 中身が壊れている。保存を消して「なし」として扱う。
    Corrupt,
}

/// `DCError` のうち状態機械が区別するもの。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OsError {
    FeatureUnsupported,
    InvalidInput,
    InvalidKey,
    ServerUnavailable,
    /// OS が返した値が受け取りの上限を超えた（DCError ではなく OS 層の判定）。
    TooLarge,
    /// OS は鍵を作ったが keyId を受け取れない（鍵は見失う）。鍵を作った回数には数える。
    Unusable,
    Other,
}

impl From<OsError> for AppAttestError {
    fn from(e: OsError) -> Self {
        match e {
            OsError::FeatureUnsupported => AppAttestError::Unsupported,
            OsError::InvalidInput => AppAttestError::InvalidInput,
            OsError::InvalidKey => AppAttestError::Internal(KEYSTORE),
            OsError::ServerUnavailable => AppAttestError::Internal(SERVER_UNAVAILABLE),
            OsError::TooLarge => AppAttestError::Internal(TOO_LARGE),
            OsError::Unusable | OsError::Other => AppAttestError::Internal(OTHER),
        }
    }
}

/// OS の操作と keyId の保存。OS の操作は完了まで返らない（期限は状態機械が持つ）。
pub(crate) trait Backend: Send + Sync + 'static {
    fn is_supported(&self) -> bool;
    fn generate_key(&self) -> Result<KeyId, OsError>;
    /// clientDataHash は `challenge` の SHA-256（[`Backend::generate_assertion`] も同じ）。
    fn attest_key(&self, key: &KeyId, challenge: &Challenge) -> Result<Vec<u8>, OsError>;
    fn generate_assertion(&self, key: &KeyId, challenge: &Challenge) -> Result<Vec<u8>, OsError>;
    /// 保存を読む。無ければ `Ok(None)`。
    fn load(&self) -> Result<Option<Stored>, LoadError>;
    /// 保存を書き換える（`None` は消す）。失敗は返さず、状態機械はメモリの状態を正として続ける。
    fn store(&self, s: Option<&Stored>);
}

enum Key {
    Unloaded,
    None,
    Generated(KeyId, KeyNumber),
    Attested(KeyId, KeyNumber),
}

enum Op {
    Generate,
    Attest(KeyId, KeyNumber),
    Assert(KeyId, KeyNumber),
}

/// OS の操作の結果。
enum Done {
    Generate(Result<KeyId, OsError>),
    Attest(KeyId, KeyNumber, Result<Vec<u8>, OsError>),
    Assert(KeyNumber, Result<Vec<u8>, OsError>),
}

/// 要求へ渡す 1 操作の結果。鍵の生成なら同じ要求が続けて attest する。
enum Step {
    Generated,
    Done(Attested),
}

struct Inner {
    key: Key,
    /// OS の操作が走っている。
    running: bool,
    last_number: u64,
    keys_made: u32,
    /// 走っている操作の鍵を、完了の反映で捨てる予約。
    discard: Option<KeyNumber>,
    op_seq: u64,
    /// 結果を待っている要求の操作。期限で戻った要求は外す。
    waiting: Option<u64>,
    /// 反映済みで、待つ要求が受け取る前の結果。これがある間は次の操作を始めない。
    handed: Option<(u64, Result<Step, AppAttestError>)>,
}

impl Inner {
    fn number(&self) -> Option<KeyNumber> {
        match self.key {
            Key::Generated(_, n) | Key::Attested(_, n) => Some(n),
            Key::Unloaded | Key::None => None,
        }
    }

    fn new_number(&mut self) -> KeyNumber {
        self.last_number += 1;
        KeyNumber(self.last_number)
    }
}

struct Shared {
    backend: Box<dyn Backend>,
    inner: Mutex<Inner>,
    cv: Condvar,
    min_attest_left: Duration,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `busy` が真の間、`deadline` まで待つ。
    fn wait<'a>(
        &self,
        g: MutexGuard<'a, Inner>,
        deadline: Instant,
        busy: impl FnMut(&mut Inner) -> bool,
    ) -> MutexGuard<'a, Inner> {
        let left = deadline.saturating_duration_since(Instant::now());
        match self.cv.wait_timeout_while(g, left, busy) {
            Ok((g, _)) => g,
            Err(e) => e.into_inner().0,
        }
    }

    fn forget(&self, g: &mut Inner) {
        g.key = Key::None;
        self.backend.store(None);
    }

    /// 操作の完了を状態へ反映し（4 節の表）、待つ要求が残っていれば結果を渡す。
    fn complete(&self, id: u64, done: Done) {
        let mut g = self.lock();
        g.running = false;
        let present = g.waiting.take() == Some(id);
        let discard = g.discard.take();
        let step = match done {
            Done::Generate(Ok(k)) => {
                let n = g.new_number();
                g.keys_made += 1;
                self.backend.store(Some(&Stored::Generated(k.clone())));
                g.key = Key::Generated(k, n);
                Ok(Step::Generated)
            }
            Done::Generate(Err(e)) => {
                // 見失った鍵も端末に残るため、上限の数に入れる。
                if e == OsError::Unusable {
                    g.keys_made += 1;
                }
                Err(e.into())
            }
            Done::Attest(k, n, out) => {
                let proof = out
                    .map_err(AppAttestError::from)
                    .and_then(|b| check_proof(Proof::Attestation(Attestation { certs: vec![b] })));
                let wanted = discard != Some(n);
                match proof {
                    Ok(proof) if present && wanted => {
                        self.backend.store(Some(&Stored::Attested(k.clone())));
                        g.key = Key::Attested(k, n);
                        Ok(Step::Done(Attested { proof, key: n }))
                    }
                    // 渡せない・捨てる予約の付いた attestation の鍵は、サーバーへ登録されないため捨てる。
                    Ok(_) => {
                        self.forget(&mut g);
                        Err(AppAttestError::Internal(KEYSTORE))
                    }
                    Err(e @ AppAttestError::Internal(SERVER_UNAVAILABLE)) if wanted => Err(e),
                    Err(e) => {
                        self.forget(&mut g);
                        Err(e)
                    }
                }
            }
            Done::Assert(n, out) => {
                if discard == Some(n) || matches!(out, Err(OsError::InvalidKey)) {
                    self.forget(&mut g);
                }
                match out
                    .map_err(AppAttestError::from)
                    .and_then(|bytes| check_proof(Proof::Assertion(Assertion { bytes })))
                {
                    // 捨てた鍵の assertion は渡さない。
                    Ok(_) if discard == Some(n) => Err(AppAttestError::Internal(KEYSTORE)),
                    r => r.map(|proof| Step::Done(Attested { proof, key: n })),
                }
            }
        };
        if present {
            g.handed = Some((id, step));
        }
        self.cv.notify_all();
    }
}

/// OS の操作を呼ぶ。panic は `OsError::Other` にし、完了の反映を必ず通す（実行中の印を残さない）。
fn guarded<T>(f: impl FnOnce() -> Result<T, OsError>) -> Result<T, OsError> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(Err(OsError::Other))
}

/// 鍵の状態機械。プロセスに 1 つ持ち、画面の破棄では捨てない。
pub(crate) struct KeyMachine(Arc<Shared>);

impl KeyMachine {
    /// `min_attest_left` は `attestKey` を始める残り時間の下限（本番は [`MIN_ATTEST_LEFT`]）。
    pub(crate) fn new(backend: impl Backend, min_attest_left: Duration) -> Self {
        Self(Arc::new(Shared {
            backend: Box::new(backend),
            inner: Mutex::new(Inner {
                key: Key::Unloaded,
                running: false,
                last_number: 0,
                keys_made: 0,
                discard: None,
                op_seq: 0,
                waiting: None,
                handed: None,
            }),
            cv: Condvar::new(),
            min_attest_left,
        }))
    }

    /// 今の鍵で attestation か assertion を作る（契約は [`crate::AppAttest::attest`]）。
    ///
    /// - 実行中の操作があれば、自分の期限まで完了を待ってから今の状態で次を決める
    /// - 1 つの要求で作る鍵は高々 1 つ。期限で戻っても OS の操作は手放さない
    pub(crate) fn attest(
        &self,
        challenge: &Challenge,
        remaining: Duration,
    ) -> Result<Attested, AppAttestError> {
        let s = &self.0;
        if remaining.is_zero() {
            return Err(AppAttestError::Internal(TIMEOUT));
        }
        if !s.backend.is_supported() {
            return Err(AppAttestError::Unsupported);
        }
        // 1 日で切るのは Instant の桁あふれを避けるため。
        let deadline = Instant::now() + remaining.min(Duration::from_secs(86_400));
        let mut made_here = false;
        let mut g = s.lock();
        loop {
            g = s.wait(g, deadline, |i| i.running || i.handed.is_some());
            let left = deadline.saturating_duration_since(Instant::now());
            if g.running || g.handed.is_some() || left.is_zero() {
                return Err(AppAttestError::Internal(TIMEOUT));
            }
            let op = match &g.key {
                Key::Unloaded => {
                    match s.backend.load() {
                        Ok(None) => g.key = Key::None,
                        Ok(Some(Stored::Generated(k))) => g.key = Key::Generated(k, g.new_number()),
                        Ok(Some(Stored::Attested(k))) => g.key = Key::Attested(k, g.new_number()),
                        Err(LoadError::Corrupt) => s.forget(&mut g),
                        // 既にある鍵を見失ったまま作ると、使えない鍵が増える。
                        Err(LoadError::Unreadable) => {
                            return Err(AppAttestError::Internal(KEYSTORE));
                        }
                    }
                    continue;
                }
                Key::None if made_here => return Err(AppAttestError::Internal(KEYSTORE)),
                Key::None if g.keys_made >= MAX_KEYS_PER_PROCESS => {
                    return Err(AppAttestError::Internal(KEY_LIMIT));
                }
                Key::None => Op::Generate,
                Key::Generated(..) if left < s.min_attest_left => {
                    return Err(AppAttestError::Internal(TIMEOUT));
                }
                Key::Generated(k, n) => Op::Attest(k.clone(), *n),
                Key::Attested(k, n) => Op::Assert(k.clone(), *n),
            };
            made_here |= matches!(op, Op::Generate);
            g.op_seq += 1;
            let id = g.op_seq;
            g.running = true;
            g.waiting = Some(id);
            let shared = s.clone();
            let c = challenge.clone();
            let spawned = std::thread::Builder::new()
                .name("app-attest-key".into())
                .spawn(move || {
                    let b = &shared.backend;
                    let done = match op {
                        Op::Generate => Done::Generate(guarded(|| b.generate_key())),
                        Op::Attest(k, n) => {
                            let out = guarded(|| b.attest_key(&k, &c));
                            Done::Attest(k, n, out)
                        }
                        Op::Assert(k, n) => {
                            Done::Assert(n, guarded(|| b.generate_assertion(&k, &c)))
                        }
                    };
                    shared.complete(id, done);
                });
            if spawned.is_err() {
                g.running = false;
                g.waiting = None;
                return Err(AppAttestError::Internal(OTHER));
            }
            g = s.wait(
                g,
                deadline,
                |i| !matches!(i.handed, Some((h, _)) if h == id),
            );
            let Some((_, step)) = g.handed.take_if(|(h, _)| *h == id) else {
                // 期限で戻る。走っている操作は、完了の反映で attestation を渡さずに鍵を捨てる。
                g.waiting = None;
                return Err(AppAttestError::Internal(TIMEOUT));
            };
            s.cv.notify_all();
            match step? {
                Step::Generated => continue,
                Step::Done(a) => return Ok(a),
            }
        }
    }

    /// 今の鍵が `key` のときだけ捨てる。待たずに戻り、実行中なら完了の反映で捨てる。
    pub(crate) fn discard_key(&self, key: KeyNumber) {
        self.discard(Some(key));
    }

    /// 今の鍵を捨てる。未読込なら保存を読まずに消す。鍵を作っている途中は捨てる鍵が無く、何もしない。
    pub(crate) fn discard_current_key(&self) {
        self.discard(None);
    }

    fn discard(&self, which: Option<KeyNumber>) {
        let s = &self.0;
        let mut g = s.lock();
        if matches!(g.key, Key::Unloaded) {
            if which.is_none() {
                s.forget(&mut g);
            }
            return;
        }
        let Some(n) = g.number() else { return };
        if which.is_some_and(|w| w != n) {
            return;
        }
        if g.running {
            g.discard = Some(n);
            return;
        }
        s.forget(&mut g);
        // 反映済みで受け取り前の結果も、捨てた鍵のものなら渡さない。
        if let Some((id, Ok(Step::Done(a)))) = &g.handed
            && a.key == n
        {
            g.handed = Some((*id, Err(AppAttestError::Internal(KEYSTORE))));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::validate_challenge;
    use std::sync::mpsc::{self, Receiver, Sender};

    /// 待ちの上限（来ないはずのものを待つための sleep ではない。壊れたときに試験を止めるため）。
    const LIMIT: Duration = Duration::from_secs(10);
    const LONG: Duration = Duration::from_secs(60);
    /// 期限で戻らせる要求の残り時間。OS の操作を始めるまでに尽きないよう、負荷の高い CI でも余裕を持たせる。
    const SHORT: Duration = Duration::from_secs(2);

    #[derive(Debug, PartialEq)]
    enum Call {
        Generate,
        Attest(String),
        Assert(String),
    }

    /// OS の操作のたびに `Call` を送り、試験が返す値を受けるまで返らない偽物。
    struct Fake {
        supported: bool,
        calls: Mutex<Sender<Call>>,
        replies: Mutex<Receiver<Result<Vec<u8>, OsError>>>,
        saved: Arc<Mutex<Result<Option<Stored>, LoadError>>>,
    }

    impl Fake {
        fn os(&self, c: Call) -> Result<Vec<u8>, OsError> {
            let _ = self.calls.lock().unwrap().send(c);
            self.replies
                .lock()
                .unwrap()
                .recv()
                .unwrap_or(Err(OsError::Other))
        }
    }

    impl Backend for Fake {
        fn is_supported(&self) -> bool {
            self.supported
        }
        fn generate_key(&self) -> Result<KeyId, OsError> {
            self.os(Call::Generate)
                .map(|b| KeyId(String::from_utf8(b).unwrap()))
        }
        fn attest_key(&self, k: &KeyId, _: &Challenge) -> Result<Vec<u8>, OsError> {
            self.os(Call::Attest(k.0.clone()))
        }
        fn generate_assertion(&self, k: &KeyId, _: &Challenge) -> Result<Vec<u8>, OsError> {
            self.os(Call::Assert(k.0.clone()))
        }
        fn load(&self) -> Result<Option<Stored>, LoadError> {
            self.saved.lock().unwrap().clone()
        }
        fn store(&self, s: Option<&Stored>) {
            *self.saved.lock().unwrap() = Ok(s.cloned());
        }
    }

    struct Rig {
        m: Arc<KeyMachine>,
        calls: Receiver<Call>,
        reply: Sender<Result<Vec<u8>, OsError>>,
        saved: Arc<Mutex<Result<Option<Stored>, LoadError>>>,
    }

    fn rig_with(saved: Result<Option<Stored>, LoadError>, supported: bool) -> Rig {
        let (ctx, calls) = mpsc::channel();
        let (reply, rrx) = mpsc::channel();
        let saved = Arc::new(Mutex::new(saved));
        let fake = Fake {
            supported,
            calls: Mutex::new(ctx),
            replies: Mutex::new(rrx),
            saved: saved.clone(),
        };
        Rig {
            m: Arc::new(KeyMachine::new(fake, Duration::ZERO)),
            calls,
            reply,
            saved,
        }
    }

    fn rig(saved: Option<Stored>) -> Rig {
        rig_with(Ok(saved), true)
    }

    fn id(s: &str) -> KeyId {
        KeyId(s.into())
    }

    type Pending = std::thread::JoinHandle<Result<Attested, AppAttestError>>;

    impl Rig {
        fn start(&self, remaining: Duration) -> Pending {
            let m = self.m.clone();
            std::thread::spawn(move || {
                let c = validate_challenge(&[7; 32]).unwrap();
                m.attest(&c, remaining)
            })
        }
        /// 次の OS の操作が `want` であることを確かめ、`out` を返させる。
        fn expect(&self, want: Call, out: Result<&[u8], OsError>) {
            assert_eq!(self.calls.recv_timeout(LIMIT).unwrap(), want);
            self.reply.send(out.map(<[u8]>::to_vec)).unwrap();
        }
        /// 要求が戻った後、OS の操作が他に呼ばれていないこと。
        fn no_more_calls(&self) {
            assert!(self.calls.try_recv().is_err());
        }
        fn saved(&self) -> Option<Stored> {
            self.saved.lock().unwrap().clone().unwrap()
        }
    }

    fn err(p: Pending) -> AppAttestError {
        p.join().unwrap().unwrap_err()
    }

    fn timeout() -> AppAttestError {
        AppAttestError::Internal(TIMEOUT)
    }

    #[test]
    fn first_request_attests_and_later_ones_assert_with_the_same_key() {
        let r = rig(None);
        let p = r.start(LONG);
        r.expect(Call::Generate, Ok(b"k1"));
        r.expect(Call::Attest("k1".into()), Ok(b"att"));
        let a = p.join().unwrap().unwrap();
        assert!(matches!(a.proof, Proof::Attestation(_)));
        assert_eq!(r.saved(), Some(Stored::Attested(id("k1"))));

        let p = r.start(LONG);
        r.expect(Call::Assert("k1".into()), Ok(b"asr"));
        let b = p.join().unwrap().unwrap();
        assert!(matches!(b.proof, Proof::Assertion(_)));
        assert_eq!(b.key, a.key);
        r.no_more_calls();
    }

    #[test]
    fn a_request_after_a_timed_out_key_generation_waits_and_attests_the_same_key() {
        let r = rig(None);
        let first = r.start(SHORT);
        assert_eq!(r.calls.recv_timeout(LIMIT).unwrap(), Call::Generate);
        assert_eq!(err(first), timeout());
        let second = r.start(LONG);
        r.reply.send(Ok(b"k1".to_vec())).unwrap();
        r.expect(Call::Attest("k1".into()), Ok(b"att"));
        assert!(second.join().unwrap().is_ok());
        r.no_more_calls();
    }

    #[test]
    fn a_late_attestation_is_not_handed_over_and_its_key_is_discarded() {
        let r = rig(Some(Stored::Generated(id("k1"))));
        let first = r.start(SHORT);
        assert_eq!(
            r.calls.recv_timeout(LIMIT).unwrap(),
            Call::Attest("k1".into())
        );
        assert_eq!(err(first), timeout());
        let second = r.start(LONG);
        r.reply.send(Ok(b"att".to_vec())).unwrap();
        r.expect(Call::Generate, Ok(b"k2"));
        r.expect(Call::Attest("k2".into()), Ok(b"att"));
        assert!(matches!(
            second.join().unwrap().unwrap().proof,
            Proof::Attestation(_)
        ));
        assert_eq!(r.saved(), Some(Stored::Attested(id("k2"))));
    }

    #[test]
    fn keys_are_made_at_most_twice_per_process() {
        let r = rig(None);
        for k in ["k1", "k2"] {
            let p = r.start(LONG);
            r.expect(Call::Generate, Ok(k.as_bytes()));
            r.expect(Call::Attest(k.into()), Err(OsError::Other));
            assert_eq!(err(p), AppAttestError::Internal(OTHER));
        }
        assert_eq!(err(r.start(LONG)), AppAttestError::Internal(KEY_LIMIT));
        r.no_more_calls();
    }

    #[test]
    fn keys_whose_id_cannot_be_received_count_toward_the_limit() {
        let r = rig(None);
        for _ in 0..2 {
            let p = r.start(LONG);
            r.expect(Call::Generate, Err(OsError::Unusable));
            assert_eq!(err(p), AppAttestError::Internal(OTHER));
        }
        assert_eq!(err(r.start(LONG)), AppAttestError::Internal(KEY_LIMIT));
        r.no_more_calls();
    }

    #[test]
    fn attest_key_is_not_started_without_enough_time_left() {
        let (ctx, calls) = mpsc::channel();
        let (_reply, rrx) = mpsc::channel();
        let fake = Fake {
            supported: true,
            calls: Mutex::new(ctx),
            replies: Mutex::new(rrx),
            saved: Arc::new(Mutex::new(Ok(Some(Stored::Generated(id("k1")))))),
        };
        let m = KeyMachine::new(fake, MIN_ATTEST_LEFT);
        let c = validate_challenge(&[7; 32]).unwrap();
        let left = MIN_ATTEST_LEFT - Duration::from_millis(1);
        assert_eq!(m.attest(&c, left).unwrap_err(), timeout());
        assert!(calls.try_recv().is_err());
    }

    #[test]
    fn server_unavailable_keeps_the_key_for_the_next_request() {
        let r = rig(Some(Stored::Generated(id("k1"))));
        let p = r.start(LONG);
        r.expect(Call::Attest("k1".into()), Err(OsError::ServerUnavailable));
        assert_eq!(err(p), AppAttestError::Internal(SERVER_UNAVAILABLE));
        let p = r.start(LONG);
        r.expect(Call::Attest("k1".into()), Ok(b"att"));
        assert!(p.join().unwrap().is_ok());
    }

    #[test]
    fn invalid_key_on_assertion_forgets_the_key() {
        let r = rig(Some(Stored::Attested(id("k1"))));
        let p = r.start(LONG);
        r.expect(Call::Assert("k1".into()), Err(OsError::InvalidKey));
        assert_eq!(err(p), AppAttestError::Internal(KEYSTORE));
        assert_eq!(r.saved(), None);
        let p = r.start(LONG);
        r.expect(Call::Generate, Ok(b"k2"));
        r.expect(Call::Attest("k2".into()), Ok(b"att"));
        assert!(p.join().unwrap().is_ok());
    }

    #[test]
    fn other_assertion_failures_keep_the_key() {
        let r = rig(Some(Stored::Attested(id("k1"))));
        let p = r.start(LONG);
        r.expect(Call::Assert("k1".into()), Ok(b""));
        assert_eq!(err(p), AppAttestError::Internal(crate::contract::EMPTY));
        let p = r.start(LONG);
        r.expect(Call::Assert("k1".into()), Ok(b"asr"));
        assert!(p.join().unwrap().is_ok());
    }

    #[test]
    fn nothing_is_called_with_zero_time_or_without_support() {
        let r = rig_with(Err(LoadError::Unreadable), false);
        let c = validate_challenge(&[7; 32]).unwrap();
        assert_eq!(r.m.attest(&c, Duration::ZERO).unwrap_err(), timeout());
        assert_eq!(
            r.m.attest(&c, LONG).unwrap_err(),
            AppAttestError::Unsupported
        );
        r.no_more_calls();
    }

    #[test]
    fn an_unreadable_store_makes_no_key_and_a_corrupt_one_is_dropped() {
        let r = rig_with(Err(LoadError::Unreadable), true);
        assert_eq!(err(r.start(LONG)), AppAttestError::Internal(KEYSTORE));
        r.no_more_calls();
        *r.saved.lock().unwrap() = Err(LoadError::Corrupt);
        let p = r.start(LONG);
        r.expect(Call::Generate, Ok(b"k1"));
        r.expect(Call::Attest("k1".into()), Ok(b"att"));
        assert!(p.join().unwrap().is_ok());
    }

    #[test]
    fn discard_key_ignores_other_numbers_and_forgets_the_current_one() {
        let r = rig(Some(Stored::Attested(id("k1"))));
        let p = r.start(LONG);
        r.expect(Call::Assert("k1".into()), Ok(b"asr"));
        let n = p.join().unwrap().unwrap().key;
        r.m.discard_key(KeyNumber(n.0 + 1));
        assert_eq!(r.saved(), Some(Stored::Attested(id("k1"))));
        r.m.discard_key(n);
        assert_eq!(r.saved(), None);
        let p = r.start(LONG);
        r.expect(Call::Generate, Ok(b"k2"));
        r.expect(Call::Attest("k2".into()), Ok(b"att"));
        assert_ne!(p.join().unwrap().unwrap().key, n);
    }

    #[test]
    fn discard_while_running_returns_at_once_and_applies_on_completion() {
        let r = rig(Some(Stored::Attested(id("k1"))));
        let p = r.start(LONG);
        assert_eq!(
            r.calls.recv_timeout(LIMIT).unwrap(),
            Call::Assert("k1".into())
        );
        let (done_tx, done) = mpsc::channel();
        let m = r.m.clone();
        std::thread::spawn(move || {
            m.discard_key(KeyNumber(1));
            done_tx.send(()).unwrap();
        });
        done.recv_timeout(LIMIT)
            .expect("捨てる入口が OS の完了を待った");
        assert_eq!(r.saved(), Some(Stored::Attested(id("k1"))));
        r.reply.send(Ok(b"asr".to_vec())).unwrap();
        // 捨てた鍵の assertion は渡さない。
        assert_eq!(err(p), AppAttestError::Internal(KEYSTORE));
        assert_eq!(r.saved(), None);
    }

    #[test]
    fn discard_current_key_during_key_generation_does_nothing() {
        let r = rig(None);
        let p = r.start(LONG);
        assert_eq!(r.calls.recv_timeout(LIMIT).unwrap(), Call::Generate);
        let (done_tx, done) = mpsc::channel();
        let m = r.m.clone();
        std::thread::spawn(move || {
            m.discard_current_key();
            done_tx.send(()).unwrap();
        });
        done.recv_timeout(LIMIT)
            .expect("捨てる入口が OS の完了を待った");
        r.reply.send(Ok(b"k1".to_vec())).unwrap();
        r.expect(Call::Attest("k1".into()), Ok(b"att"));
        assert!(p.join().unwrap().is_ok());
        assert_eq!(r.saved(), Some(Stored::Attested(id("k1"))));
    }

    #[test]
    fn a_panic_in_the_os_layer_does_not_leave_the_machine_running() {
        struct Panics;
        impl Backend for Panics {
            fn is_supported(&self) -> bool {
                true
            }
            fn generate_key(&self) -> Result<KeyId, OsError> {
                panic!("OS 層の panic")
            }
            fn attest_key(&self, _: &KeyId, _: &Challenge) -> Result<Vec<u8>, OsError> {
                unreachable!()
            }
            fn generate_assertion(&self, _: &KeyId, _: &Challenge) -> Result<Vec<u8>, OsError> {
                unreachable!()
            }
            fn load(&self) -> Result<Option<Stored>, LoadError> {
                Ok(None)
            }
            fn store(&self, _: Option<&Stored>) {}
        }
        let m = KeyMachine::new(Panics, Duration::ZERO);
        let c = validate_challenge(&[7; 32]).unwrap();
        for _ in 0..2 {
            assert_eq!(
                m.attest(&c, LONG).unwrap_err(),
                AppAttestError::Internal(OTHER)
            );
        }
    }

    #[test]
    fn discard_current_key_before_loading_drops_the_store() {
        let r = rig(Some(Stored::Attested(id("k1"))));
        r.m.discard_current_key();
        assert_eq!(r.saved(), None);
        let p = r.start(LONG);
        r.expect(Call::Generate, Ok(b"k2"));
        r.expect(Call::Attest("k2".into()), Ok(b"att"));
        assert!(p.join().unwrap().is_ok());
    }

    #[test]
    fn failed_key_generation_maps_the_error_and_makes_no_key() {
        let r = rig(None);
        for (e, want) in [
            (OsError::FeatureUnsupported, AppAttestError::Unsupported),
            (OsError::InvalidInput, AppAttestError::InvalidInput),
            (OsError::InvalidKey, AppAttestError::Internal(KEYSTORE)),
            (OsError::Other, AppAttestError::Internal(OTHER)),
        ] {
            let p = r.start(LONG);
            r.expect(Call::Generate, Err(e));
            assert_eq!(err(p), want);
            assert_eq!(r.saved(), None);
        }
    }

    #[test]
    fn key_id_is_redacted() {
        assert_eq!(format!("{:?}", id("secret")), "KeyId(<redacted>)");
    }
}
