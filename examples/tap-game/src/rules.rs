//! ゲームの規則（点・残り時間・的の位置）。描画・時計・端末機能に触れない純粋な関数だけを置く。

use std::time::Duration;

/// 1 回のプレイの長さ。
pub const ROUND: Duration = Duration::from_secs(30);
/// 盤の列数。盤は `COLUMNS` × `COLUMNS` のマス。
pub const COLUMNS: usize = 3;
/// マスの数。
pub const CELLS: usize = COLUMNS * COLUMNS;
/// 当てないまま的が留まる長さ。過ぎると別のマスへ移る。
pub const MOVE_EVERY: Duration = Duration::from_millis(900);

/// 1 回のプレイの進み。時間は呼び出し側が [`Round::advance`] で渡した分だけ進む。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Round {
    score: u32,
    elapsed: Duration,
    target: usize,
    move_at: Duration,
    rng: u64,
}

impl Round {
    /// `seed` から始める。同じ `seed` なら的の動きも同じ。
    pub fn new(seed: u64) -> Self {
        // xorshift は 0 から抜けられないため、0 だけ別の値に置き換える。
        let mut rng = if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        };
        let target = (next_rng(&mut rng) % CELLS as u64) as usize;
        Self {
            score: 0,
            elapsed: Duration::ZERO,
            target,
            move_at: MOVE_EVERY,
            rng,
        }
    }

    /// この回の点。
    pub fn score(&self) -> u32 {
        self.score
    }

    /// 的のあるマス（左上から行ごとに 0 始まり）。
    pub fn target(&self) -> usize {
        self.target
    }

    /// 残り時間（0 で止まる）。
    pub fn remaining(&self) -> Duration {
        ROUND.saturating_sub(self.elapsed)
    }

    /// 表示用の残り秒（切り上げ）。29.1 秒なら 30。
    pub fn seconds_left(&self) -> u64 {
        self.remaining().as_millis().div_ceil(1000) as u64
    }

    /// 30 秒を使い切ったか。
    pub fn is_over(&self) -> bool {
        self.elapsed >= ROUND
    }

    /// 時間を `dt` 進め、留まる長さを過ぎた的を動かす。終わった後は何もしない。
    pub fn advance(&mut self, dt: Duration) {
        if self.is_over() {
            return;
        }
        self.elapsed = self.elapsed.saturating_add(dt).min(ROUND);
        while !self.is_over() && self.elapsed >= self.move_at {
            self.move_target();
            self.move_at += MOVE_EVERY;
        }
    }

    /// `cell` をタップする。的に当たれば 1 点足して的を動かし `true`。外れ・終了後は何も変えず `false`。
    pub fn tap(&mut self, cell: usize) -> bool {
        if self.is_over() || cell != self.target {
            return false;
        }
        self.score += 1;
        self.move_target();
        self.move_at = self.elapsed + MOVE_EVERY;
        true
    }

    fn move_target(&mut self) {
        let r = next_rng(&mut self.rng);
        self.target = next_cell(self.target, r);
    }
}

/// `prev` 以外のマスを `r` で選ぶ（同じマスに留まって見えないように）。
pub fn next_cell(prev: usize, r: u64) -> usize {
    (prev + 1 + (r % (CELLS as u64 - 1)) as usize) % CELLS
}

fn next_rng(x: &mut u64) -> u64 {
    *x ^= *x << 13;
    *x ^= *x >> 7;
    *x ^= *x << 17;
    *x
}

/// 保存した最高点を読む。無い・読めない値は 0。
pub fn decode_best(bytes: Option<&[u8]>) -> u32 {
    bytes
        .and_then(|b| std::str::from_utf8(b).ok())
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

/// 最高点を保存する形（10 進の文字列）にする。
pub fn encode_best(best: u32) -> Vec<u8> {
    best.to_string().into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_scores_and_moves_the_target() {
        let mut r = Round::new(7);
        let first = r.target();
        assert!(r.tap(first));
        assert_eq!(r.score(), 1);
        assert_ne!(r.target(), first);
    }

    #[test]
    fn miss_changes_nothing() {
        let mut r = Round::new(7);
        let before = r.clone();
        assert!(!r.tap((r.target() + 1) % CELLS));
        assert_eq!(r, before);
    }

    #[test]
    fn target_moves_after_staying_too_long() {
        let mut r = Round::new(7);
        let first = r.target();
        r.advance(MOVE_EVERY - Duration::from_millis(1));
        assert_eq!(r.target(), first);
        r.advance(Duration::from_millis(1));
        assert_ne!(r.target(), first);
    }

    #[test]
    fn hit_restarts_the_stay() {
        let mut r = Round::new(7);
        r.advance(MOVE_EVERY / 2);
        assert!(r.tap(r.target()));
        let after_hit = r.target();
        r.advance(MOVE_EVERY - Duration::from_millis(1));
        assert_eq!(r.target(), after_hit);
    }

    #[test]
    fn round_ends_at_thirty_seconds_and_ignores_taps() {
        let mut r = Round::new(7);
        r.advance(Duration::from_millis(100));
        assert_eq!(r.seconds_left(), 30);
        r.advance(ROUND - Duration::from_millis(101));
        assert!(!r.is_over());
        assert_eq!(r.seconds_left(), 1);
        r.advance(Duration::from_secs(5));
        assert!(r.is_over());
        assert_eq!(r.remaining(), Duration::ZERO);
        assert!(!r.tap(r.target()));
        assert_eq!(r.score(), 0);
    }

    #[test]
    fn next_cell_never_stays_and_stays_on_the_board() {
        for prev in 0..CELLS {
            for r in 0..64 {
                let next = next_cell(prev, r);
                assert!(next < CELLS);
                assert_ne!(next, prev);
            }
        }
    }

    #[test]
    fn same_seed_same_moves_and_zero_seed_still_moves() {
        let mut a = Round::new(42);
        let mut b = Round::new(42);
        a.advance(Duration::from_secs(10));
        b.advance(Duration::from_secs(10));
        assert_eq!(a, b);

        let mut z = Round::new(0);
        let first = z.target();
        z.advance(MOVE_EVERY);
        assert_ne!(z.target(), first);
    }

    #[test]
    fn best_round_trips_and_bad_values_read_as_zero() {
        assert_eq!(decode_best(Some(&encode_best(12))), 12);
        assert_eq!(decode_best(None), 0);
        assert_eq!(decode_best(Some(b"x")), 0);
        assert_eq!(decode_best(Some(&[0xff])), 0);
    }
}
