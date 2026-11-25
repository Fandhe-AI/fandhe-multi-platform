//! 符号化済みのサンプルを MP4（ISO BMFF）へ包む書き出し（mux）の共有部品（Issue #1514）。
//!
//! Web の WebCodecs はコンテナを作らないため、機能 crate `fandhe-cap-media-transcode`（AAC → m4a）と
//! `fandhe-cap-video-transcode`（H.264 → MP4）の `web.rs` が、符号化チャンクのバイト列と `decoderConfig.description`
//! を本モジュールで包み、ネイティブと同じ検査（`check_m4a`・`check_mp4_video`）に通す。OS に触れない純粋な Rust で、
//! 時計を使わない（wasm32 でも動く）。対象は AAC（`mp4a` + `esds`）と H.264（`avc1` + `avcC`）の 1 トラックだけで、
//! Opus・VP9・VP8・複数トラック・fragmented MP4 は扱わない（機能の公開入口では `Unsupported`）。
//!
//! 形は `ftyp` + `moov` + `mdat`（`moov` が先。読み込みの途中から再生できる）。全サンプルを 1 チャンクに置き、
//! `stco` は 1 項目。B フレームを含まない前提で `ctts` を書かない（Web の符号化は Baseline の `avc1.42001f`）。
//! 入力の形が合わない・32 bit の箱に収まらないものは [`InvalidTrack`] で、呼び出し側が自機能のエラー種別へ写す。

use crate::media_transcode::bx;

/// 書き出せない入力（サンプル 0・空のサンプル・長さ 0・設定の形が違う・32 bit に収まらない）。理由は持たない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidTrack;

/// 符号化済みのサンプル 1 つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample<'a> {
    /// サンプルのバイト列（H.264 は長さ前置きの NAL 列。WebCodecs の `avc: { format: "avc" }` の出力のまま）。
    pub data: &'a [u8],
    /// 長さ（トラックの時間軸の単位）。
    pub duration: u32,
    /// 単独で復号できるサンプルか（H.264 のキーフレーム）。
    pub sync: bool,
}

/// AAC-LC の 1 フレームのサンプル数（ISO/IEC 14496-3）。
const AAC_FRAME_SAMPLES: u32 = 1024;

/// AAC のフレーム列（ADTS ヘッダーなしの生のフレーム）を m4a に包む。`asc` は AudioSpecificConfig
/// （WebCodecs の `decoderConfig.description`）。時間軸は `sample_rate` で、各フレームを 1024 サンプルとする
/// （AAC-LC 前提。HE-AAC は扱わない）。`sample_rate` は 1〜65535（`mp4a` の 16.16 固定小数に収まる範囲）。
pub fn mux_aac(
    asc: &[u8],
    sample_rate: u32,
    channels: u16,
    frames: &[&[u8]],
) -> Result<Vec<u8>, InvalidTrack> {
    if asc.is_empty() || sample_rate == 0 || sample_rate > 0xFFFF || channels == 0 {
        return Err(InvalidTrack);
    }
    let samples: Vec<Sample<'_>> = frames
        .iter()
        .map(|data| Sample {
            data,
            duration: AAC_FRAME_SAMPLES,
            sync: true,
        })
        .collect();
    let stats = Stats::of(&samples, sample_rate)?;
    // AudioSampleEntry: reserved(6) data_reference_index(2) reserved(8) channelcount(2) samplesize(2)
    // pre_defined(2) reserved(2) samplerate(16.16)
    let mut entry = vec![0, 0, 0, 0, 0, 0, 0, 1];
    entry.extend_from_slice(&[0; 8]);
    entry.extend_from_slice(&channels.to_be_bytes());
    entry.extend_from_slice(&16u16.to_be_bytes());
    entry.extend_from_slice(&[0; 4]);
    entry.extend_from_slice(&(sample_rate << 16).to_be_bytes());
    entry.extend(full_box(b"esds", 0, &es_descriptor(asc, &stats)));
    let track = Track {
        handler: *b"soun",
        sample_entry: bx(b"mp4a", &entry),
        timescale: sample_rate,
        width: 0,
        height: 0,
    };
    write(
        &track,
        &samples,
        &stats,
        b"M4A ",
        0,
        &[b"M4A ", b"isom", b"mp42"],
    )
}

/// H.264 のサンプル列を MP4 に包む。`avcc` は AVCDecoderConfigurationRecord（WebCodecs の
/// `decoderConfig.description`）。先頭のサンプルは単独で復号できるもの（`sync`）でなければならない。
pub fn mux_h264(
    avcc: &[u8],
    width: u16,
    height: u16,
    timescale: u32,
    samples: &[Sample<'_>],
) -> Result<Vec<u8>, InvalidTrack> {
    // configurationVersion は 1、固定部（7 バイト）を持たないものは avcC ではない
    if avcc.len() < 7 || avcc[0] != 1 || width == 0 || height == 0 || timescale == 0 {
        return Err(InvalidTrack);
    }
    if !samples.first().is_some_and(|s| s.sync) {
        return Err(InvalidTrack);
    }
    let stats = Stats::of(samples, timescale)?;
    // VisualSampleEntry: reserved(6) data_reference_index(2) pre_defined/reserved(16) width(2) height(2)
    // horiz/vertresolution(72 dpi) reserved(4) frame_count(2) compressorname(32) depth(2) pre_defined(-1)
    let mut entry = vec![0, 0, 0, 0, 0, 0, 0, 1];
    entry.extend_from_slice(&[0; 16]);
    entry.extend_from_slice(&width.to_be_bytes());
    entry.extend_from_slice(&height.to_be_bytes());
    entry.extend_from_slice(&0x0048_0000u32.to_be_bytes());
    entry.extend_from_slice(&0x0048_0000u32.to_be_bytes());
    entry.extend_from_slice(&[0; 4]);
    entry.extend_from_slice(&1u16.to_be_bytes());
    entry.extend_from_slice(&[0; 32]);
    entry.extend_from_slice(&[0x00, 0x18, 0xFF, 0xFF]);
    entry.extend(bx(b"avcC", avcc));
    let track = Track {
        handler: *b"vide",
        sample_entry: bx(b"avc1", &entry),
        timescale,
        width,
        height,
    };
    write(
        &track,
        samples,
        &stats,
        b"isom",
        0x200,
        &[b"isom", b"iso2", b"avc1", b"mp41"],
    )
}

/// トラックごとに違う部分。
struct Track {
    handler: [u8; 4],
    sample_entry: Vec<u8>,
    timescale: u32,
    /// 映像の寸法（音声は 0）。
    width: u16,
    height: u16,
}

/// サンプル列の集計（検証込み）。
struct Stats {
    duration: u32,
    /// サンプルの総バイト数（`mdat` の本体の長さ）。
    bytes: u64,
    max_size: u32,
    avg_bitrate: u32,
}

impl Stats {
    /// サンプル 0・空のサンプル・長さ 0・合計の長さが u32 を超えるものは [`InvalidTrack`]。
    fn of(samples: &[Sample<'_>], timescale: u32) -> Result<Self, InvalidTrack> {
        if samples.is_empty() {
            return Err(InvalidTrack);
        }
        let (mut duration, mut bytes, mut max) = (0u32, 0u64, 0usize);
        for s in samples {
            if s.data.is_empty() || s.duration == 0 {
                return Err(InvalidTrack);
            }
            duration = duration.checked_add(s.duration).ok_or(InvalidTrack)?;
            bytes += s.data.len() as u64;
            max = max.max(s.data.len());
        }
        // 中間の積は u64 を超えうる（時間軸が大きく長さが短いとき）ため u128 で計算して u32 へ飽和させる
        let avg = u128::from(bytes) * 8 * u128::from(timescale) / u128::from(duration);
        Ok(Self {
            duration,
            bytes,
            max_size: u32::try_from(max).map_err(|_| InvalidTrack)?,
            avg_bitrate: u32::try_from(avg).unwrap_or(u32::MAX),
        })
    }
}

/// `ftyp` + `moov` + `mdat` を組む。出力全体が 32 bit の箱（`bx` は長さを u32 へ切り詰める）と
/// 対象環境の確保の上限（wasm32 では `isize::MAX` が 2 GiB）に収まらなければ、サンプルを写す前に [`InvalidTrack`]。
fn write(
    track: &Track,
    samples: &[Sample<'_>],
    stats: &Stats,
    major: &[u8; 4],
    minor: u32,
    compatible: &[&[u8; 4]],
) -> Result<Vec<u8>, InvalidTrack> {
    let mut ftyp = major.to_vec();
    ftyp.extend_from_slice(&minor.to_be_bytes());
    for brand in compatible {
        ftyp.extend_from_slice(*brand);
    }
    let ftyp = bx(b"ftyp", &ftyp);
    // stco は固定長のため、仮の位置で組んだ moov の長さから mdat の本体の位置が決まる
    let header = ftyp.len() + moov(track, samples, stats, 0).len() + 8;
    let total = (header as u64)
        .checked_add(stats.bytes)
        .ok_or(InvalidTrack)?;
    if u32::try_from(total).is_err() || isize::try_from(total).is_err() {
        return Err(InvalidTrack);
    }
    // 上で total ≤ u32::MAX を確かめたため、以下の u32 への変換は切り詰めない
    let mut out = Vec::with_capacity(total as usize);
    out.extend(ftyp);
    out.extend(moov(track, samples, stats, header as u32));
    out.extend_from_slice(&((stats.bytes + 8) as u32).to_be_bytes());
    out.extend_from_slice(b"mdat");
    for s in samples {
        out.extend_from_slice(s.data);
    }
    Ok(out)
}

/// 単位行列（`mvhd`・`tkhd`）。
const MATRIX: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];

fn moov(track: &Track, samples: &[Sample<'_>], stats: &Stats, offset: u32) -> Vec<u8> {
    let video = track.width != 0;
    let matrix: Vec<u8> = MATRIX.iter().flat_map(|v| v.to_be_bytes()).collect();
    // mvhd v0: creation(4) modification(4) timescale(4) duration(4) rate(4) volume(2) reserved(10)
    // matrix(36) pre_defined(24) next_track_ID(4)。時間軸は映像・音声の時間軸と同じにする
    let mut mvhd = vec![0; 8];
    mvhd.extend_from_slice(&track.timescale.to_be_bytes());
    mvhd.extend_from_slice(&stats.duration.to_be_bytes());
    mvhd.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    mvhd.extend_from_slice(&0x0100u16.to_be_bytes());
    mvhd.extend_from_slice(&[0; 10]);
    mvhd.extend_from_slice(&matrix);
    mvhd.extend_from_slice(&[0; 24]);
    mvhd.extend_from_slice(&2u32.to_be_bytes());
    // tkhd v0（flags = enabled | in_movie）: creation(4) modification(4) track_ID(4) reserved(4) duration(4)
    // reserved(8) layer(2) alternate_group(2) volume(2) reserved(2) matrix(36) width(16.16) height(16.16)
    let mut tkhd = vec![0; 8];
    tkhd.extend_from_slice(&1u32.to_be_bytes());
    tkhd.extend_from_slice(&[0; 4]);
    tkhd.extend_from_slice(&stats.duration.to_be_bytes());
    tkhd.extend_from_slice(&[0; 12]);
    tkhd.extend_from_slice(&(if video { 0u16 } else { 0x0100 }).to_be_bytes());
    tkhd.extend_from_slice(&[0; 2]);
    tkhd.extend_from_slice(&matrix);
    tkhd.extend_from_slice(&(u32::from(track.width) << 16).to_be_bytes());
    tkhd.extend_from_slice(&(u32::from(track.height) << 16).to_be_bytes());
    // mdhd v0: creation(4) modification(4) timescale(4) duration(4) language(2、'und') pre_defined(2)
    let mut mdhd = vec![0; 8];
    mdhd.extend_from_slice(&track.timescale.to_be_bytes());
    mdhd.extend_from_slice(&stats.duration.to_be_bytes());
    mdhd.extend_from_slice(&[0x55, 0xC4, 0, 0]);
    // hdlr: pre_defined(4) handler_type(4) reserved(12) name（空の C 文字列）
    let mut hdlr = vec![0; 4];
    hdlr.extend_from_slice(&track.handler);
    hdlr.extend_from_slice(&[0; 13]);
    let media_header = if video {
        // vmhd は flags = 1 が必須。graphicsmode(2) opcolor(6)
        full_box(b"vmhd", 1, &[0; 8])
    } else {
        // smhd: balance(2) reserved(2)
        full_box(b"smhd", 0, &[0; 4])
    };
    // dref の 1 項目は「同じファイル」（url の flags = 1）
    let dinf = bx(
        b"dinf",
        &full_box(
            b"dref",
            0,
            &[&1u32.to_be_bytes()[..], &full_box(b"url ", 1, &[])].concat(),
        ),
    );
    let minf = [
        media_header,
        dinf,
        bx(b"stbl", &stbl(track, samples, offset)),
    ]
    .concat();
    let mdia = [
        full_box(b"mdhd", 0, &mdhd),
        full_box(b"hdlr", 0, &hdlr),
        bx(b"minf", &minf),
    ]
    .concat();
    let trak = [full_box(b"tkhd", 3, &tkhd), bx(b"mdia", &mdia)].concat();
    bx(
        b"moov",
        &[full_box(b"mvhd", 0, &mvhd), bx(b"trak", &trak)].concat(),
    )
}

/// サンプル表。全サンプルを 1 チャンク（`stsc`・`stco` は 1 項目）に置く。
fn stbl(track: &Track, samples: &[Sample<'_>], offset: u32) -> Vec<u8> {
    let count = samples.len() as u32;
    let mut stsd = 1u32.to_be_bytes().to_vec();
    stsd.extend_from_slice(&track.sample_entry);
    // stts: 同じ長さが続く区間を 1 項目にまとめる
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for s in samples {
        match runs.last_mut() {
            Some((n, d)) if *d == s.duration => *n += 1,
            _ => runs.push((1, s.duration)),
        }
    }
    let mut stts = (runs.len() as u32).to_be_bytes().to_vec();
    for (n, d) in &runs {
        stts.extend_from_slice(&n.to_be_bytes());
        stts.extend_from_slice(&d.to_be_bytes());
    }
    let mut out = [full_box(b"stsd", 0, &stsd), full_box(b"stts", 0, &stts)].concat();
    // stss は全サンプルが sync なら書かない（無いことが「全部 sync」を意味する）
    if samples.iter().any(|s| !s.sync) {
        let sync: Vec<u32> = (1..=count)
            .zip(samples)
            .filter(|(_, s)| s.sync)
            .map(|(i, _)| i)
            .collect();
        let mut stss = (sync.len() as u32).to_be_bytes().to_vec();
        stss.extend(sync.iter().flat_map(|i| i.to_be_bytes()));
        out.extend(full_box(b"stss", 0, &stss));
    }
    let mut stsc = 1u32.to_be_bytes().to_vec();
    for v in [1, count, 1] {
        stsc.extend_from_slice(&v.to_be_bytes());
    }
    // stsz: sample_size 0（可変長）・sample_count・各サンプルの長さ
    let mut stsz = 0u32.to_be_bytes().to_vec();
    stsz.extend_from_slice(&count.to_be_bytes());
    stsz.extend(
        samples
            .iter()
            .flat_map(|s| (s.data.len() as u32).to_be_bytes()),
    );
    let stco = [1u32.to_be_bytes(), offset.to_be_bytes()].concat();
    out.extend(full_box(b"stsc", 0, &stsc));
    out.extend(full_box(b"stsz", 0, &stsz));
    out.extend(full_box(b"stco", 0, &stco));
    out
}

/// ES_Descriptor（ISO/IEC 14496-1）。DecoderConfigDescriptor の objectTypeIndication は 0x40（MPEG-4 Audio）、
/// streamType は音声（0x05）。maxBitrate は平均で代える。
// ponytail: maxBitrate は平均値。プレイヤーは参照しないため、厳密な最大が要る相手が現れたら区間ごとの最大を測る
fn es_descriptor(asc: &[u8], stats: &Stats) -> Vec<u8> {
    let mut config = vec![0x40, 0x05 << 2 | 1];
    config.extend_from_slice(&stats.max_size.min(0x00FF_FFFF).to_be_bytes()[1..]);
    config.extend_from_slice(&stats.avg_bitrate.to_be_bytes());
    config.extend_from_slice(&stats.avg_bitrate.to_be_bytes());
    config.extend(descriptor(0x05, asc));
    // ES_ID(2) flags(1)、SLConfigDescriptor は predefined = 2（MP4 用）
    let mut es = vec![0, 0, 0];
    es.extend(descriptor(0x04, &config));
    es.extend(descriptor(0x06, &[0x02]));
    descriptor(0x03, &es)
}

/// 記述子 1 つ（タグ + 7 bit ずつの可変長の長さ + 本体）。
fn descriptor(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut len = Vec::new();
    let mut n = body.len();
    loop {
        len.push((n & 0x7F) as u8);
        n >>= 7;
        if n == 0 {
            break;
        }
    }
    len.reverse();
    let last = len.len() - 1;
    for b in &mut len[..last] {
        *b |= 0x80;
    }
    [&[tag][..], &len, body].concat()
}

/// full box（version 0 + 24 bit の flags + 本体）。
fn full_box(kind: &[u8; 4], flags: u32, body: &[u8]) -> Vec<u8> {
    bx(
        kind,
        &[&(flags & 0x00FF_FFFF).to_be_bytes()[..], body].concat(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media_transcode::{be32, boxes, child};

    fn stbl_of(file: &[u8]) -> Vec<u8> {
        let top = boxes(file).expect("top");
        let moov = top.iter().find(|(k, _)| k == b"moov").expect("moov").1;
        let mdia = child(child(moov, b"trak").expect("trak"), b"mdia").expect("mdia");
        child(child(mdia, b"minf").expect("minf"), b"stbl")
            .expect("stbl")
            .to_vec()
    }

    #[test]
    fn chunk_offset_points_at_first_sample() {
        let a = [7u8; 5];
        let b = [9u8; 3];
        let file = mux_aac(&[0x11, 0x88], 48_000, 1, &[&a, &b]).expect("mux");
        let stbl = stbl_of(&file);
        let stco = child(&stbl, b"stco").expect("stco");
        let at = be32(stco, 8).expect("offset") as usize;
        assert_eq!(&file[at..at + 8], &[7, 7, 7, 7, 7, 9, 9, 9]);
        assert_eq!(at + 8, file.len());
        // moov が mdat より先（読み込みの途中から再生できる）
        let kinds: Vec<[u8; 4]> = boxes(&file).expect("top").iter().map(|e| e.0).collect();
        assert_eq!(kinds, [*b"ftyp", *b"moov", *b"mdat"]);
    }

    #[test]
    fn sample_tables_compress_durations_and_list_key_frames() {
        let d = [1u8, 2, 3];
        let s = |duration, sync| Sample {
            data: &d,
            duration,
            sync,
        };
        let avcc = [1, 0x42, 0, 0x1f, 0xff, 0xe0, 0];
        let file = mux_h264(
            &avcc,
            640,
            360,
            15,
            &[s(1, true), s(1, false), s(1, false), s(2, true)],
        )
        .expect("mux");
        let stbl = stbl_of(&file);
        let stts = child(&stbl, b"stts").expect("stts");
        assert_eq!(
            &stts[4..],
            &[0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 2]
        );
        let stss = child(&stbl, b"stss").expect("stss");
        assert_eq!(&stss[4..], &[0, 0, 0, 2, 0, 0, 0, 1, 0, 0, 0, 4]);
        // 全部 sync なら stss を書かない
        let all = mux_h264(&avcc, 640, 360, 15, &[s(1, true), s(1, true)]).expect("mux");
        assert!(child(&stbl_of(&all), b"stss").is_err());
    }

    #[test]
    fn descriptor_length_uses_continuation_bits() {
        assert_eq!(descriptor(0x05, &[0xAA]), [0x05, 0x01, 0xAA]);
        let long = descriptor(0x05, &[0; 200]);
        assert_eq!(&long[..3], &[0x05, 0x81, 0x48]);
        assert_eq!(long.len(), 203);
    }

    #[test]
    fn rejects_malformed_tracks() {
        let d = [1u8];
        let key = Sample {
            data: &d,
            duration: 1,
            sync: true,
        };
        let avcc = [1, 0x42, 0, 0x1f, 0xff, 0xe0, 0];
        let asc = [0x11, 0x88];
        assert_eq!(mux_aac(&asc, 48_000, 1, &[]), Err(InvalidTrack));
        assert_eq!(mux_aac(&asc, 48_000, 1, &[&[]]), Err(InvalidTrack));
        assert_eq!(mux_aac(&[], 48_000, 1, &[&d]), Err(InvalidTrack));
        assert_eq!(mux_aac(&asc, 96_000, 1, &[&d]), Err(InvalidTrack));
        assert_eq!(mux_aac(&asc, 48_000, 0, &[&d]), Err(InvalidTrack));
        assert_eq!(
            mux_h264(&avcc[..6], 640, 360, 15, &[key]),
            Err(InvalidTrack)
        );
        assert_eq!(mux_h264(&[0; 7], 640, 360, 15, &[key]), Err(InvalidTrack));
        assert_eq!(mux_h264(&avcc, 0, 360, 15, &[key]), Err(InvalidTrack));
        assert_eq!(mux_h264(&avcc, 640, 360, 0, &[key]), Err(InvalidTrack));
        let delta = Sample { sync: false, ..key };
        assert_eq!(
            mux_h264(&avcc, 640, 360, 15, &[delta, key]),
            Err(InvalidTrack)
        );
        let zero = Sample { duration: 0, ..key };
        assert_eq!(mux_h264(&avcc, 640, 360, 15, &[zero]), Err(InvalidTrack));
        let long = Sample {
            duration: u32::MAX,
            ..key
        };
        assert_eq!(
            mux_h264(&avcc, 640, 360, 15, &[long, long]),
            Err(InvalidTrack)
        );
        // 平均ビットレートの中間の積が u64 を超えても panic せず飽和する
        let big = vec![0u8; 1 << 20];
        let frames = vec![Sample { data: &big, ..key }; 513];
        // （集計だけを見る。書き出すと 513 MiB の mdat を組むため）
        // 出力が 32 bit の箱に収まらない入力は、サンプルを写す前（確保の前）に弾く
        let frames_4g = vec![&big[..]; 4096];
        assert_eq!(mux_aac(&asc, 48_000, 1, &frames_4g), Err(InvalidTrack));
        let stats = Stats::of(&frames, u32::MAX).expect("stats");
        assert_eq!(stats.avg_bitrate, u32::MAX);
    }
}
