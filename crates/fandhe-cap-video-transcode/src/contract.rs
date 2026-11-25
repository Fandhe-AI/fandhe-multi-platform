//! 動画の変換の抽象（Phase 11 の拡充ループ、対応表 `docs/device/capabilities/video-transcode.json`、
//! 親 #340、Issue #1014）。
//!
//! 扱う範囲は「実行時に作った元動画（[`SOURCE_WIDTH`]×[`SOURCE_HEIGHT`]・[`SOURCE_FPS`] fps・
//! [`SOURCE_FRAMES`] フレーム＝2 秒・映像のみ・H.264）を OS の変換経路で小さい解像度の MP4 へ
//! 1 回書き出す」ことだけ。保存・共有・再生・進捗・取り消し・形式の選択・利用者の動画は扱わない。
//! 対象は macOS / iOS（`AVAssetWriter` + `AVAssetExportSession`）、Windows（`MediaTranscoder`）、
//! Android（`MediaCodec` + `MediaMuxer`）、Web（WebCodecs）。
//! 一発呼び出し型の同期 API で、呼び出し側（`driver` の effect ドライバ）は
//! UI を止めないようワーカースレッドから呼ぶ。Web は今は DOM 出力の画面だけが `fandhe-web-dom` の非同期 effect で
//! 変換する（出力はコンテナなしの符号化チャンク。移した後は下の「Web（wasm32）」）。元動画のフレームの絵は [`fill_source_frame_bgra`] が
//! 作り、Apple・Windows・Web が共用する。
//!
//! # 契約
//!
//! - **成功**: 出力を読み直して [`check_mp4_video`] を満たしたものだけ。0 バイトでない・映像トラックがある・
//!   幅と高さがともに 0 でなく元動画より小さい・サンプルが 1 以上で `mdat` に収まる・長さが元動画の
//!   [`source_duration`] ±[`DURATION_TOLERANCE`] の中、をすべて満たす（契約表 6「嘘の成功」）。
//!   符号形式（fourcc）は拒まず、そのまま表示する
//! - **失敗の区別**: 非対応 → `Err(Unsupported)`、期限切れ → `Internal(`[`TIMEOUT`]`)`、
//!   出力が 0 バイト → [`EMPTY`]、解析できない・映像が無い・寸法 0 → [`UNREADABLE`]、
//!   幅か高さが元動画以上 → [`NOT_SMALLER`]、長さの不一致 → [`MISMATCH`]、
//!   前回の解放を確認できない → [`RELEASE_PENDING`]、それ以外 → `Internal`（段階ごとの固定ラベル。OS の文言は出さない）
//! - **結果の三値**（契約表 10）: 成功 / 中断 / 失敗。中断は Web の `pagehide` のみで、画面側が失敗とは別の
//!   状態として扱う。**取り消しの操作と OS の権限は存在しない**ため、キャンセル・権限拒否の失敗系は無い
//! - **OS を正にする**: 成否は OS の完了通知ではなく出力の読み直しで決める。出力の寸法は OS が書いた値を
//!   そのまま出す（Apple はプリセット `AVAssetExportPreset640x480` に任せる）。[`TARGET_WIDTH`]・
//!   [`TARGET_HEIGHT`] は Web と Android へ渡す指定値
//! - **期限**（契約表 3）: 期限は Rust のドライバだけが持つ（[`TRANSCODE_DEADLINE`]。実測の根拠が無い仮の値で、
//!   実機確認で見直す）。起点は要求を観測した時の単調時計 `Instant`。OS 側が中断できる実装は
//!   `remaining` で中断し、解放してから `TIMEOUT` を返す。期限後に届いた結果はドライバが捨てる
//! - **並行性**（契約表 2）: 世代は画面側が要求ごとに進め、完了は「処理中かつ同じ世代」のときだけ適用する。
//!   処理中の再押下は無視する
//! - **解放の失敗**（契約表 9）: 一時ファイルを消せなかった場合も、出力を読み終えていれば結果は返し、
//!   未解放として記録する。次の要求の開始前に再削除と前回の OS 操作の完了を確かめ、確かめられなければ
//!   OS を呼ばずに [`RELEASE_PENDING`] で失敗にする
//! - **ライフサイクル**（契約表 1）: 変換は短いため背景遷移では中断しない
//!
//! # 守る範囲と守らない範囲（契約表 11）
//!
//! 守る範囲: 1 プロセス内での要求と完了の順序、嘘の成功の禁止、一時ファイル・コーデック・export session・
//! `MediaStreamSource`・`VideoFrame` の解放。
//! 守らない範囲: OS ごとの所要時間・ビットレート・符号形式の違い、Apple のプリセットが決める出力寸法、
//! 背景へ移ったときの OS の挙動、複数プロセス・複数タブ。出力のバイト列・OS のエラー文はログへ出さない。
//!
//! # Web（wasm32）
//!
//! Web の実装を `fandhe-web-dom` から本 crate の `web.rs` へ移した後（#1514）の契約。移すまで wasm32 は `Unsupported`。
//! WebCodecs（`VideoEncoder` / `VideoDecoder` / `VideoFrame`）は Promise とコールバックで結果を返し、[`VideoTranscode::transcode`] の
//! 同期の戻り値では返せない。そのため同期の `platform_video_transcode()` は wasm32 でも [`UnsupportedVideoTranscode`]。
//!
//! - 入口: 新しい `begin_video_transcode()` が要求 id を返し、`poll_video_transcode(id)` が
//!   `Option<Result<Vec<u8>, VideoTranscodeError>>` を 1 度だけ返す。使わない要求は `discard_video_transcode(id)` で捨てる。
//!   wasm32 以外の 3 関数は `Unsupported` / `None` / `false`（同期の [`VideoTranscode`] を使う）。入力は無い（元動画は
//!   [`fill_source_frame_bgra`] で作る。ネイティブと同じ）
//! - 出力はネイティブと同じ MP4 のバイト列で、成功は上の「契約」と同じく [`check_mp4_video`] を満たしたものだけ。WebCodecs は
//!   コンテナを作らないため、符号化チャンクのバイト列（`copyTo`）・時刻・キーフレームの印と `decoderConfig.description`（avcC）を
//!   `fandhe-device` の MP4 の書き出し（別 PR で先に足す。外部依存なし）で包む。包む前に、DOM 出力の画面と同じく `VideoDecoder` で
//!   復号し直して [`check_decoded`] に通す（寸法は [`TARGET_WIDTH`]×[`TARGET_HEIGHT`] を符号化器へ渡す）
//! - 符号形式は H.264（`avc1.42001f`、`avc: { format: "avc" }`）だけ。`isConfigSupported` で符号化と復号の両方に対応しなければ
//!   `Err(Unsupported)`。VP9・VP8 しか使えないブラウザは公開入口では `Unsupported`（MP4 へ包む形式を H.264 に限るため。
//!   DOM 出力の画面は移す前と同じく VP9 → VP8 へ落として表示する）
//! - begin: secure context でない・`VideoEncoder` / `VideoDecoder` / `VideoFrame` が無い → `Err(Unsupported)`、公開入口の要求が途中 →
//!   `Err(Internal("video_transcode busy"))`（新しい識別子）。どれも結果は届かない。対応の確かめ（`isConfigSupported`）は Promise の
//!   ため、非対応はその後に結果として `Err(Unsupported)` が届く。[`RELEASE_PENDING`] は Web では起きない（一時ファイルが無く、
//!   `close()` は同期のため）
//! - 期限: [`TRANSCODE_DEADLINE`] を begin の呼び出しから単調時計 `performance.now()` で測り（`Instant::now()` は wasm32 で panic する）、
//!   `setTimeout` で codec を閉じて `Err(Internal(`[`TIMEOUT`]`))` で確定する。期限の後に届いた成功も `TIMEOUT` にする
//! - 公開入口は自分だけの要求の記録（公開入口だけの `RequestSlot`）を持ち、画面（DOM 出力の `video_transcode`。マウントごと）と
//!   共有しない。codec は要求ごとに作って閉じる独立の資源のため（画面のマウント同士と同じ扱い）。画面の挙動は移す前と同じ
//! - discard は記録を捨て、途中の要求の codec を閉じて取り消す（取り消せる操作。`consumer-app-structure.md` 8.2 節）。
//!   Promise の連なりが終わるまで次の begin は busy で、確定した結果は id で照合して捨てる
//! - `pagehide` で途中の要求の codec を閉じ、`Err(Internal("video_transcode interrupted"))`（新しい識別子。上の「結果の三値」の中断）
//!   で確定する。`pageshow` で戻っても再開しない。裏に回っただけ（`visibilitychange` で hidden）では止めない（変換は短いため）。
//!   リスナーは初回の begin で登録し、ページの寿命まで持つ
//! - 資源: 成功・失敗・期限切れ・discard・`pagehide` のすべての経路で codec を閉じ、`VideoFrame`（入力・復号出力）を使い終えた直後に
//!   `close()` し、タイマーを解く。ページ終了時の後片付けはブラウザに任せる
//! - 守らない範囲: ブラウザごとのコーデックの有無・ビットレート・所要時間、符号化器が縮小した寸法の細部（[`check_decoded`] と
//!   [`check_mp4_video`] で確かめる範囲まで）、複数タブ
//! - 出力のバイト列・例外の `message` はログへ出さない。出力は poll で渡すまでの間だけ記録に持つ

use std::time::Duration;

use crate::error::VideoTranscodeError;
use fandhe_device::media_transcode::{
    BoxEntry, be32, be64, boxes as shared_boxes, check_samples_fit, child,
};

pub use fandhe_device::media_transcode::DURATION_TOLERANCE;

/// 元動画の幅。
pub const SOURCE_WIDTH: u32 = 1280;
/// 元動画の高さ。
pub const SOURCE_HEIGHT: u32 = 720;
/// 元動画のフレームレート。
pub const SOURCE_FPS: u32 = 15;
/// 元動画のフレーム数（2 秒）。
pub const SOURCE_FRAMES: u32 = 30;
/// 出力の指定幅（Web と Android へ渡す。Apple はプリセット、Windows は OS が決める）。
pub const TARGET_WIDTH: u32 = 640;
/// 出力の指定高さ（同上）。
pub const TARGET_HEIGHT: u32 = 360;
/// 要求を観測してから結果を確定するまでの期限（Rust のドライバだけが持つ）。
pub const TRANSCODE_DEADLINE: Duration = Duration::from_secs(20);

/// 期限切れのときの `Internal` の識別子（SSOT）。
pub const TIMEOUT: &str = "video_transcode timeout";
/// 出力が 0 バイト（Web はチャンク 0）のときの `Internal` の識別子（SSOT）。
pub const EMPTY: &str = "video_transcode empty";
/// 出力を解析できない・映像が無い・寸法が 0 のときの `Internal` の識別子（SSOT）。
pub const UNREADABLE: &str = "video_transcode unreadable";
/// 出力の幅か高さが元動画以上のときの `Internal` の識別子（SSOT）。
pub const NOT_SMALLER: &str = "video_transcode not smaller";
/// 出力の長さが元動画と合わないときの `Internal` の識別子（SSOT）。
pub const MISMATCH: &str = "video_transcode mismatch";
/// 前回の解放（一時ファイルの削除・OS 操作の完了）を確認できないときの `Internal` の識別子（SSOT）。
pub const RELEASE_PENDING: &str = "video_transcode release pending";

/// 元動画の長さ（フレーム数 / フレームレート = 2 秒）。
pub const fn source_duration() -> Duration {
    Duration::from_millis(SOURCE_FRAMES as u64 * 1000 / SOURCE_FPS as u64)
}

/// 動画変換の契約（モジュール doc の「契約」節）。
pub trait VideoTranscode: Send + Sync {
    /// 実行時に元動画を作り、小さい解像度の MP4 へ変換して出力のバイト列を返す。
    /// `remaining` は期限までの残り時間。
    fn transcode(&self, remaining: Duration) -> Result<Vec<u8>, VideoTranscodeError>;
}

/// 対象外 OS（Linux 等）・未実装 OS のフォールバック。ダミーの成功実装へは倒さない。
pub struct UnsupportedVideoTranscode;

impl VideoTranscode for UnsupportedVideoTranscode {
    fn transcode(&self, _: Duration) -> Result<Vec<u8>, VideoTranscodeError> {
        Err(VideoTranscodeError::Unsupported)
    }
}

/// 元動画の `index` 枚目を BGRA（行間 `stride` バイト）で `dst` へ描く。フレームごとに位置が変わる
/// 縦縞で、同一フレームの間引きで長さが縮まないようにする。`stride < width*4`・`dst` 不足・
/// 寸法 0 のときは書かずに `false`（panic しない）。
pub fn fill_source_frame_bgra(
    index: u32,
    width: u32,
    height: u32,
    stride: usize,
    dst: &mut [u8],
) -> bool {
    let (w, h) = (width as usize, height as usize);
    let Some(row) = w.checked_mul(4) else {
        return false;
    };
    if w == 0 || h == 0 || stride < row {
        return false;
    }
    let Some(need) = (h - 1).checked_mul(stride).and_then(|v| v.checked_add(row)) else {
        return false;
    };
    if dst.len() < need {
        return false;
    }
    let shift = index as usize * 16;
    for y in 0..h {
        let line = &mut dst[y * stride..y * stride + row];
        for (x, px) in line.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let on = ((x + shift) / 32).is_multiple_of(2);
            px.copy_from_slice(if on {
                &[40, 160, 240, 255]
            } else {
                &[230, 230, 230, 255]
            });
        }
    }
    true
}

/// MP4 から読み取った、検証に要る最小の映像の情報。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mp4VideoInfo {
    /// `stsd` の先頭エントリの型（H.264 は `avc1`）。
    pub codec: [u8; 4],
    /// 映像の幅。
    pub width: u32,
    /// 映像の高さ。
    pub height: u32,
    /// `mdhd` の時間軸。
    pub timescale: u32,
    /// `mdhd` の長さ（`timescale` 単位）。
    pub duration: u64,
    /// `stsz` のサンプル数。
    pub sample_count: u32,
}

impl Mp4VideoInfo {
    /// 再生時間。
    pub fn length(&self) -> Duration {
        let nanos = u128::from(self.duration) * 1_000_000_000 / u128::from(self.timescale.max(1));
        Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX))
    }
}

fn unreadable() -> VideoTranscodeError {
    VideoTranscodeError::Internal(UNREADABLE)
}

/// 共有ヘルパーのエラーを本モジュールの識別子へ写す（他機能の識別子を漏らさない）。
fn boxes(data: &[u8]) -> Result<Vec<BoxEntry<'_>>, VideoTranscodeError> {
    shared_boxes(data).map_err(|_| unreadable())
}

fn sub<'a>(data: &'a [u8], kind: &[u8; 4]) -> Result<&'a [u8], VideoTranscodeError> {
    child(data, kind).map_err(|_| unreadable())
}

/// MP4（ISO BMFF）を解析し、映像トラックの符号形式・寸法・長さ・サンプル数を取り出す。
/// `moov` 配下の全 `trak` から `hdlr` が `vide` のものを選ぶ（音声が先でも映像を選ぶ）。
/// 範囲外の読みで panic しない。映像トラックが無い・`timescale == 0`・サンプル 0・寸法 0・`mdat` に
/// 収まらないものは `Internal(UNREADABLE)`。
pub fn parse_mp4_video(bytes: &[u8]) -> Result<Mp4VideoInfo, VideoTranscodeError> {
    let top = boxes(bytes)?;
    if !top.iter().any(|(k, _)| k == b"ftyp") {
        return Err(unreadable());
    }
    let moov = top
        .iter()
        .find(|(k, _)| k == b"moov")
        .map(|(_, b)| *b)
        .ok_or_else(unreadable)?;
    let mut video = None;
    for (kind, trak) in boxes(moov)? {
        if &kind != b"trak" {
            continue;
        }
        let mdia = sub(trak, b"mdia")?;
        let hdlr = sub(mdia, b"hdlr")?;
        if hdlr.get(8..12) == Some(b"vide".as_slice()) {
            video = Some(mdia);
            break;
        }
    }
    let mdia = video.ok_or_else(unreadable)?;
    let mdhd = sub(mdia, b"mdhd")?;
    let (timescale, duration) = match mdhd.first() {
        Some(0) => (be32(mdhd, 12), be32(mdhd, 16).map(u64::from)),
        Some(1) => (be32(mdhd, 20), be64(mdhd, 24)),
        _ => (None, None),
    };
    let (timescale, duration) = timescale.zip(duration).ok_or_else(unreadable)?;
    let stbl = sub(sub(mdia, b"minf")?, b"stbl")?;
    let stsd = sub(stbl, b"stsd")?;
    let codec: [u8; 4] = stsd
        .get(12..16)
        .and_then(|t| t.try_into().ok())
        .ok_or_else(unreadable)?;
    let width = stsd
        .get(40..42)
        .map(|b| u32::from(u16::from_be_bytes([b[0], b[1]])))
        .ok_or_else(unreadable)?;
    let height = stsd
        .get(42..44)
        .map(|b| u32::from(u16::from_be_bytes([b[0], b[1]])))
        .ok_or_else(unreadable)?;
    let stsz = sub(stbl, b"stsz")?;
    let sample_count = be32(stsz, 8).ok_or_else(unreadable)?;
    if timescale == 0 || sample_count == 0 || width == 0 || height == 0 {
        return Err(unreadable());
    }
    check_samples_fit(stsz, sample_count, &top).map_err(|_| unreadable())?;
    Ok(Mp4VideoInfo {
        codec,
        width,
        height,
        timescale,
        duration,
        sample_count,
    })
}

/// 測った長さを元動画の長さと照合する。差が [`DURATION_TOLERANCE`] を超えたら `Internal(MISMATCH)`
/// （境界は含む）。
fn check_length(measured: Duration) -> Result<Duration, VideoTranscodeError> {
    if measured.abs_diff(source_duration()) <= DURATION_TOLERANCE {
        Ok(measured)
    } else {
        Err(VideoTranscodeError::Internal(MISMATCH))
    }
}

/// 出力を読み直して成功の条件を確かめる。空 → `EMPTY`、解析できない・映像が無い・寸法 0 →
/// `UNREADABLE`、幅か高さが元動画以上 → `NOT_SMALLER`、長さが外れている → `MISMATCH`。
pub fn check_mp4_video(bytes: &[u8]) -> Result<Mp4VideoInfo, VideoTranscodeError> {
    if bytes.is_empty() {
        return Err(VideoTranscodeError::Internal(EMPTY));
    }
    let info = parse_mp4_video(bytes)?;
    if info.width >= SOURCE_WIDTH || info.height >= SOURCE_HEIGHT {
        return Err(VideoTranscodeError::Internal(NOT_SMALLER));
    }
    check_length(info.length())?;
    Ok(info)
}

/// Web で復号した 1 フレーム（コンテナなしのため、復号結果から検証する）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodedFrame {
    /// 復号フレームの幅。
    pub width: u32,
    /// 復号フレームの高さ。
    pub height: u32,
    /// 表示時刻（マイクロ秒）。
    pub timestamp_us: u64,
}

/// Web の復号結果を確かめる。チャンク 0 → `EMPTY`、復号フレーム 0 → `UNREADABLE`、寸法が元動画以上 →
/// `NOT_SMALLER`、寸法が設定値と違う → `UNREADABLE`、（最大 ts − 最小 ts + 1 フレーム）が
/// 元動画 ±[`DURATION_TOLERANCE`] の外 → `MISMATCH`。成功なら測った長さを返す。
pub fn check_decoded(
    chunks: usize,
    frames: &[DecodedFrame],
    expected_w: u32,
    expected_h: u32,
) -> Result<Duration, VideoTranscodeError> {
    if chunks == 0 {
        return Err(VideoTranscodeError::Internal(EMPTY));
    }
    if frames.is_empty() {
        return Err(unreadable());
    }
    if frames
        .iter()
        .any(|f| f.width >= SOURCE_WIDTH || f.height >= SOURCE_HEIGHT)
    {
        return Err(VideoTranscodeError::Internal(NOT_SMALLER));
    }
    if frames
        .iter()
        .any(|f| f.width != expected_w || f.height != expected_h)
    {
        return Err(unreadable());
    }
    let min = frames.iter().map(|f| f.timestamp_us).min().unwrap_or(0);
    let max = frames.iter().map(|f| f.timestamp_us).max().unwrap_or(0);
    let frame_us = 1_000_000 / u64::from(SOURCE_FPS);
    // 加算が u64 を超える時刻は復元不能な長さなので MISMATCH にする（折り返しで成功させない）
    let len = (max - min)
        .checked_add(frame_us)
        .ok_or(VideoTranscodeError::Internal(MISMATCH))?;
    check_length(Duration::from_micros(len))
}

/// テスト・フェイク実装用に、解析に要る最小の MP4 を組む（`ftyp` + `moov/trak…` + `mdat`）。
/// 実際に再生できる映像ではない（`mdat` は `samples` バイトの 0）。`with_audio_track_first` は
/// 映像の前に音声 `trak`（1 サンプル）を置く。
pub fn minimal_mp4_video(
    codec: &[u8; 4],
    width: u16,
    height: u16,
    timescale: u32,
    duration: u32,
    samples: u32,
    with_audio_track_first: bool,
) -> Vec<u8> {
    use fandhe_device::media_transcode::bx;
    let trak = |handler: &[u8; 4], entry: Vec<u8>, ts: u32, dur: u32, n: u32| {
        let mut hdlr = vec![0u8; 8];
        hdlr.extend_from_slice(handler);
        hdlr.extend_from_slice(&[0; 13]);
        let mut mdhd = vec![0u8; 12];
        mdhd.extend_from_slice(&ts.to_be_bytes());
        mdhd.extend_from_slice(&dur.to_be_bytes());
        let mut stsd = vec![0, 0, 0, 0, 0, 0, 0, 1];
        stsd.extend_from_slice(&entry);
        let mut stsz = vec![0u8; 8];
        stsz[7] = 1; // 固定長 1 バイト
        stsz.extend_from_slice(&n.to_be_bytes());
        let stbl = [bx(b"stsd", &stsd), bx(b"stsz", &stsz)].concat();
        let mdia = [
            bx(b"mdhd", &mdhd),
            bx(b"hdlr", &hdlr),
            bx(b"minf", &bx(b"stbl", &stbl)),
        ]
        .concat();
        bx(b"trak", &bx(b"mdia", &mdia))
    };
    let mut visual = vec![0u8; 24];
    visual.extend_from_slice(&width.to_be_bytes());
    visual.extend_from_slice(&height.to_be_bytes());
    visual.extend_from_slice(&[0; 44]);
    let video = trak(b"vide", bx(codec, &visual), timescale, duration, samples);
    let mut moov = Vec::new();
    let mut mdat = samples as usize;
    if with_audio_track_first {
        moov.extend(trak(b"soun", bx(b"mp4a", &[0; 28]), 48_000, 96_000, 1));
        mdat += 1;
    }
    moov.extend(video);
    [
        bx(b"ftyp", b"isom\0\0\0\0isom"),
        bx(b"moov", &moov),
        bx(b"mdat", &vec![0; mdat]),
    ]
    .concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn good() -> Vec<u8> {
        minimal_mp4_video(b"avc1", 640, 360, 15_000, 30_000, 30, false)
    }

    fn at(ms: i64) -> Result<Mp4VideoInfo, VideoTranscodeError> {
        let d = (2000 + ms) as u32;
        check_mp4_video(&minimal_mp4_video(b"avc1", 640, 360, 1000, d, 30, false))
    }

    #[test]
    fn source_is_two_seconds() {
        assert_eq!(source_duration(), Duration::from_secs(2));
    }

    #[test]
    fn parses_video_fields() {
        let i = parse_mp4_video(&good()).unwrap();
        assert_eq!(&i.codec, b"avc1");
        assert_eq!((i.width, i.height, i.sample_count), (640, 360, 30));
        assert_eq!(i.length(), Duration::from_secs(2));
        assert!(check_mp4_video(&good()).is_ok());
    }

    #[test]
    fn picks_video_track_even_when_audio_comes_first() {
        let m = minimal_mp4_video(b"avc1", 640, 360, 15_000, 30_000, 30, true);
        let i = parse_mp4_video(&m).unwrap();
        assert_eq!((i.width, i.sample_count), (640, 30));
    }

    #[test]
    fn truncated_input_fails_without_panic() {
        let m = good();
        for n in 0..m.len() {
            assert!(parse_mp4_video(&m[..n]).is_err(), "len {n}");
        }
    }

    #[test]
    fn malformed_inputs_fail_with_own_identifier() {
        let mut big = good();
        big[0..4].copy_from_slice(&u32::MAX.to_be_bytes());
        let mut small = good();
        small[0..4].copy_from_slice(&4u32.to_be_bytes());
        let m = good();
        let ftyp_len = u32::from_be_bytes(m[0..4].try_into().unwrap()) as usize;
        let mdat_at = m.len() - (8 + 30);
        let mut short = m[..mdat_at].to_vec();
        short.extend_from_slice(&9u32.to_be_bytes());
        short.extend_from_slice(b"mdat");
        short.push(0);
        // 音声のみ（hdlr を soun に書き換える）
        let mut audio_only = good();
        let at = audio_only.windows(4).position(|w| w == b"vide").unwrap();
        audio_only[at..at + 4].copy_from_slice(b"soun");
        let cases: Vec<Vec<u8>> = vec![
            big,
            small,
            m[..ftyp_len].to_vec(),
            m[..mdat_at].to_vec(),
            short,
            vec![0xff; 64],
            audio_only,
            minimal_mp4_video(b"avc1", 640, 360, 0, 1, 1, false),
            minimal_mp4_video(b"avc1", 640, 360, 1000, 1, 0, false),
            minimal_mp4_video(b"avc1", 0, 360, 1000, 2000, 30, false),
            minimal_mp4_video(b"avc1", 640, 0, 1000, 2000, 30, false),
        ];
        for c in cases {
            let r = parse_mp4_video(&c);
            assert!(
                matches!(r, Err(VideoTranscodeError::Internal(UNREADABLE))),
                "{r:?}"
            );
        }
    }

    #[test]
    fn check_mp4_video_failure_kinds() {
        assert!(matches!(
            check_mp4_video(&[]),
            Err(VideoTranscodeError::Internal(EMPTY))
        ));
        assert!(matches!(
            check_mp4_video(b"garbage"),
            Err(VideoTranscodeError::Internal(UNREADABLE))
        ));
        for (w, h) in [(1280, 360), (640, 720), (1280, 720), (2000, 2000)] {
            let m = minimal_mp4_video(b"avc1", w, h, 15_000, 30_000, 30, false);
            assert!(
                matches!(
                    check_mp4_video(&m),
                    Err(VideoTranscodeError::Internal(NOT_SMALLER))
                ),
                "{w}x{h}"
            );
        }
    }

    #[test]
    fn unknown_codec_is_not_rejected() {
        let m = minimal_mp4_video(b"hvc1", 640, 360, 15_000, 30_000, 30, false);
        assert_eq!(&check_mp4_video(&m).unwrap().codec, b"hvc1");
    }

    #[test]
    fn duration_boundary() {
        assert!(at(200).is_ok());
        assert!(at(-200).is_ok());
        assert!(matches!(
            at(201),
            Err(VideoTranscodeError::Internal(MISMATCH))
        ));
        assert!(matches!(
            at(-201),
            Err(VideoTranscodeError::Internal(MISMATCH))
        ));
    }

    fn frames(n: u64, step_us: u64, w: u32, h: u32) -> Vec<DecodedFrame> {
        (0..n)
            .map(|i| DecodedFrame {
                width: w,
                height: h,
                timestamp_us: i * step_us,
            })
            .collect()
    }

    #[test]
    fn check_decoded_conditions() {
        let ok = frames(30, 66_667, 640, 360);
        assert!(check_decoded(30, &ok, 640, 360).is_ok());
        assert!(matches!(
            check_decoded(0, &ok, 640, 360),
            Err(VideoTranscodeError::Internal(EMPTY))
        ));
        assert!(matches!(
            check_decoded(30, &[], 640, 360),
            Err(VideoTranscodeError::Internal(UNREADABLE))
        ));
        assert!(matches!(
            check_decoded(30, &frames(30, 66_667, 1280, 720), 640, 360),
            Err(VideoTranscodeError::Internal(NOT_SMALLER))
        ));
        assert!(matches!(
            check_decoded(30, &ok, 320, 180),
            Err(VideoTranscodeError::Internal(UNREADABLE))
        ));
        // 間引かれて短くなる
        assert!(matches!(
            check_decoded(30, &frames(15, 66_667, 640, 360), 640, 360),
            Err(VideoTranscodeError::Internal(MISMATCH))
        ));
    }

    #[test]
    fn check_decoded_boundary() {
        // 長さ = last + 66_666 us。2000 ms ± 200 ms の境界。
        let dur = |last_us: u64| {
            let f = frames(2, last_us, 640, 360);
            check_decoded(2, &f, 640, 360)
        };
        assert!(dur(2_000_000 + 200_000 - 66_666).is_ok());
        assert!(dur(2_000_000 - 200_000 - 66_666).is_ok());
        assert!(dur(2_000_000 + 200_000 - 66_665).is_err());
        assert!(dur(2_000_000 - 200_000 - 66_667).is_err());
    }

    #[test]
    fn check_decoded_rejects_timestamp_overflow() {
        // max - min + frame_us が u64 を超えても panic・折り返し成功しない
        let mut f = frames(2, 0, 640, 360);
        f[1].timestamp_us = u64::MAX - 1_000;
        assert!(matches!(
            check_decoded(2, &f, 640, 360),
            Err(VideoTranscodeError::Internal(MISMATCH))
        ));
    }

    #[test]
    fn source_frames_differ_and_respect_stride() {
        let (w, h, stride) = (64u32, 4u32, 64 * 4 + 8);
        let mut a = vec![7u8; stride * h as usize];
        let mut b = a.clone();
        assert!(fill_source_frame_bgra(0, w, h, stride, &mut a));
        assert!(fill_source_frame_bgra(1, w, h, stride, &mut b));
        assert_ne!(a, b);
        // 余白は触らない
        assert_eq!(&a[256..264], &[7u8; 8]);
    }

    #[test]
    fn source_frame_rejects_bad_buffers() {
        let mut d = vec![0u8; 100];
        assert!(!fill_source_frame_bgra(0, 64, 4, 64 * 4, &mut d));
        assert!(!fill_source_frame_bgra(0, 64, 1, 10, &mut vec![0; 4096]));
        assert!(!fill_source_frame_bgra(0, 0, 4, 0, &mut d));
        assert!(!fill_source_frame_bgra(0, 4, 0, 16, &mut d));
    }

    #[test]
    fn unsupported_never_succeeds() {
        assert!(matches!(
            UnsupportedVideoTranscode.transcode(Duration::ZERO),
            Err(VideoTranscodeError::Unsupported)
        ));
    }

    /// Web の書き出し（`fandhe_device::mp4_mux`）で包んだ MP4 が、ネイティブと同じ検査を通る（#1514）。
    #[test]
    fn muxed_h264_passes_check_mp4_video() {
        use fandhe_device::mp4_mux::{Sample, mux_h264};
        let data = [0u8, 0, 0, 2, 0x65, 0x88];
        let avcc = [1, 0x42, 0, 0x1f, 0xff, 0xe1, 0, 0];
        let frames: Vec<Sample<'_>> = (0..SOURCE_FRAMES)
            .map(|i| Sample {
                data: &data,
                duration: 1,
                sync: i == 0,
            })
            .collect();
        let (w, h) = (TARGET_WIDTH as u16, TARGET_HEIGHT as u16);
        let mp4 = mux_h264(&avcc, w, h, SOURCE_FPS, &frames).unwrap();
        let info = check_mp4_video(&mp4).unwrap();
        assert_eq!(&info.codec, b"avc1");
        assert_eq!((info.width, info.height), (TARGET_WIDTH, TARGET_HEIGHT));
        assert_eq!(info.sample_count, SOURCE_FRAMES);
        assert_eq!(info.length(), source_duration());
        // 元動画と同じ寸法は NOT_SMALLER（書き出しは寸法を変えない）
        let same = mux_h264(&avcc, 1280, 720, SOURCE_FPS, &frames).unwrap();
        assert!(matches!(
            check_mp4_video(&same),
            Err(VideoTranscodeError::Internal(NOT_SMALLER))
        ));
    }
}
