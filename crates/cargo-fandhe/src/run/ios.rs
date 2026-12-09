//! `cargo fandhe run|build --os ios` の手順（`run/mod.rs` の [`prepare`](super::prepare) から呼ばれる）。
//!
//! iOS シミュレータ向けと、`--device` の実機向け（署名・端末の選び方は `ios_device`）を扱う。Xcode プロジェクトを持たず、xcodebuild にも委譲しない。
//! 実機向けは triple が `aarch64-apple-ios`、`CFBundleSupportedPlatforms` が `iPhoneOS` で、entitlements は埋めずに
//! プロファイル由来のものを codesign に渡し、プロファイルを `embedded.mobileprovision` として同梱して実署名し、
//! （run は）`xcrun devicectl device install app`・`device process launch` で入れて起動する。
//! 流れは gen（iOS の分だけ）→ `cargo rustc --bin <bin> --target <シミュレータの triple>` → `.app` の作り直し →
//! 実行体と Info.plist（gen の出力に `CFBundleSupportedPlatforms` を足したもの）の配置 → `codesign --sign -`（ad-hoc）→
//! （run は）`xcrun simctl install`・`launch`。
//! entitlements は署名に入れず、実行体の `__TEXT,__entitlements` に埋める（Xcode のシミュレータ向けと同じ形）。
//! ad-hoc 署名に HealthKit 等の制限付きの entitlements を入れると、シミュレータが起動を拒否する（SBMainWorkspace に拒否される）。
//! シミュレータ（iOS 26.5 で確認）が読むのは XML の `__entitlements` で、DER の `__ents_der` だけでは HealthKit が entitlement 無しと答える。
//! HealthKit は `application-identifier` も見るため、無ければ bundle id を値として足す（Xcode のシミュレータ向けも足す）。
//! 埋め込みは最終の bin のリンクにだけ要るため、依存を作り直さない `cargo rustc` の追加引数で渡す。
//! cargo はリンク引数が指すファイルの中身を見ないため、置き場の名前に中身のハッシュを入れて、中身が変われば引数ごと変わるようにする。
//! cargo には gen の Info.plist の `MinimumOSVersion` と同じ値を `IPHONEOS_DEPLOYMENT_TARGET` で渡す
//! （cargo の `[env]` は依存先から引き継がれず、無いと rustc の既定の最小 OS でリンクされて Info.plist と食い違う）。
//! `.app` と gen の出力は `<target_dir>/fandhe/<package>/ios/` に置く（アプリの `gen/` には触れない）。
//! 拡張（`ios/extensions/<name>/`）は組み込まない（拡張のビルドは Xcode のターゲットを要する。#1212 系）。
//! シミュレータは自動で起動しない（Android のエミュレータと同じ）。シミュレータ向けの署名は鍵の要らない ad-hoc だけで、秘密値は扱わない。
//! eject した Info.plist が bundle id・実行体名・最小 OS で Cargo.toml と食い違うと install・launch が原因の分からない失敗になるため、
//! 組み立て前に突き合わせて止める。`--device` とホストの検査は `load_app` より前に `run::check_os` が行う。

use std::hash::{Hash, Hasher};
use std::path::Path;

use super::ios_device::{self, Signing};
use super::{output_of, Action, App, Env, Op, Options, Step};
use crate::native::{esc_xml, IOS_MIN_VERSION, IOS_TRIPLE};

/// gen の出力のうち本体の Info.plist と entitlements（`gen/` からの相対）。
const INFO_PLIST: &str = "ios/Info.plist";
const ENTITLEMENTS: &str = "ios/App.entitlements";
const EXTENSIONS: &str = "ios/extensions/";

/// 起動中の iOS シミュレータ 1 台。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Simulator {
    pub udid: String,
    pub name: String,
    /// ランタイムの iOS の版（major, minor）。
    pub version: (u32, u32),
}

/// iOS の環境のスナップショット。
#[derive(Clone, Debug, Default)]
pub struct IosEnv {
    /// cargo-fandhe がビルドされた CPU（`std::env::consts::ARCH`）。シミュレータの triple を決める
    /// （Rosetta 下の x86_64 版なら x86_64 のシミュレータ向けになり、Apple silicon でもそのまま動く）。
    pub arch: String,
    /// 対象の SDK が見つかる（`xcrun --sdk iphonesimulator|iphoneos --show-sdk-path` が通る。Xcode が入って選ばれている）。
    pub sdk: bool,
    /// `xcrun --find simctl` が通る（シミュレータの `run` のときだけ調べる）。
    pub simctl: bool,
    /// 起動中の iOS シミュレータ（シミュレータの `run` のときだけ調べる）。
    pub booted: Vec<Simulator>,
    /// 環境変数 `FANDHE_IOS_SIMULATOR`（端末名か UDID。未設定・空・UTF-8 でなければ `None`）。
    pub simulator_env: Option<String>,
    /// `xcrun --find devicectl` が通る（実機の `run` のときだけ調べる）。
    pub devicectl: bool,
    /// 接続中の iOS 実機の識別子（実機の `run` のときだけ調べる。エラー文に出さない）。
    pub devices: Vec<String>,
    /// 実機向けの署名の入力（`--device` のときだけ調べる）。
    pub signing: Signing,
}

impl IosEnv {
    /// 使うシミュレータ。[`choose_simulator`] を参照。
    fn chosen(&self) -> Result<&Simulator, String> {
        choose_simulator(&self.booted, self.simulator_env.as_deref())
    }
}

/// 起動中のシミュレータから使う 1 台を選ぶ。
/// - `wanted`（`FANDHE_IOS_SIMULATOR`）あり: UDID（大文字小文字を問わない）か端末名がちょうど 1 台に当たるもの
/// - `wanted` なし: iOS が最小 OS 以上のものがちょうど 1 台のとき
/// - エラー: 直し方の 1 行。UDID と `wanted` の値は出さない（端末名と iOS の版だけ）
pub fn choose_simulator<'a>(
    booted: &'a [Simulator],
    wanted: Option<&str>,
) -> Result<&'a Simulator, String> {
    let min = parse_version(IOS_MIN_VERSION).unwrap_or_default();
    let names = |s: &[&Simulator]| {
        s.iter()
            .map(|s| format!("{}（iOS {}.{}）", s.name, s.version.0, s.version.1))
            .collect::<Vec<_>>()
            .join("・")
    };
    let all: Vec<&Simulator> = booted.iter().collect();
    if let Some(w) = wanted {
        let hits: Vec<&Simulator> = all
            .iter()
            .copied()
            .filter(|s| s.udid.eq_ignore_ascii_case(w) || s.name == w)
            .collect();
        return match hits.as_slice() {
            [one] if one.version >= min => Ok(one),
            [old] => Err(format!(
                "FANDHE_IOS_SIMULATOR のシミュレータ {} は最小 OS（iOS {IOS_MIN_VERSION}）より古いため入れられません。iOS {IOS_MIN_VERSION} 以上のシミュレータを指定してください",
                names(&[old])
            )),
            [] if all.is_empty() => Err("FANDHE_IOS_SIMULATOR を指定していますが、起動中の iOS シミュレータがありません。`xcrun simctl boot \"<端末名>\"` で起動してください（端末名は `xcrun simctl list devices available`）".into()),
            [] => Err(format!(
                "FANDHE_IOS_SIMULATOR の指定が起動中の iOS シミュレータ（{}）のどれにも当たりません。端末名をそのまま書くか、`xcrun simctl list devices booted` の UDID を設定してください",
                names(&all)
            )),
            many => Err(format!(
                "FANDHE_IOS_SIMULATOR の端末名が起動中の iOS シミュレータの {} 台（{}）に当たります。`xcrun simctl list devices booted` の UDID を設定してください",
                many.len(),
                names(many)
            )),
        };
    }
    let usable: Vec<&Simulator> = all.iter().copied().filter(|s| s.version >= min).collect();
    match (usable.as_slice(), all.as_slice()) {
        ([one], _) => Ok(one),
        ([], []) => Err("起動中の iOS シミュレータがありません。`xcrun simctl boot \"<端末名>\"` で起動してください（端末名は `xcrun simctl list devices available`。iOS のランタイムが無ければ `xcodebuild -downloadPlatform iOS` で入れます。自動では起動しません）".into()),
        ([], old) => Err(format!(
            "起動中の iOS シミュレータ {} は最小 OS（iOS {IOS_MIN_VERSION}）より古いため入れられません。iOS {IOS_MIN_VERSION} 以上のシミュレータを起動してください",
            names(old)
        )),
        (many, _) => Err(format!(
            "起動中の iOS シミュレータが複数あります（{}）。環境変数 FANDHE_IOS_SIMULATOR に使う 1 台の端末名か UDID を設定するか、ほかを `xcrun simctl shutdown \"<端末名>\"` で止めてください",
            names(many)
        )),
    }
}

/// `17.0`・`26.5` を (major, minor) にする。
fn parse_version(s: &str) -> Option<(u32, u32)> {
    let mut it = s.split(['.', '-']);
    let major = it.next()?.parse().ok()?;
    let minor = it.next().map_or(Some(0), |m| m.parse().ok())?;
    Some((major, minor))
}

/// `xcrun simctl list devices booted -j` の出力から、起動中の iOS シミュレータを取り出す
/// （watchOS・tvOS・visionOS のランタイム、`Booted` でないもの、`isAvailable` が false のものは除く）。
pub fn parse_booted_simulators(json: &str) -> Vec<Simulator> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    let Some(runtimes) = v["devices"].as_object() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (runtime, devices) in runtimes {
        let Some(version) = runtime
            .split_once("SimRuntime.iOS-")
            .and_then(|(_, v)| parse_version(v))
        else {
            continue;
        };
        for d in devices.as_array().into_iter().flatten() {
            let (Some(udid), Some(name)) = (d["udid"].as_str(), d["name"].as_str()) else {
                continue;
            };
            if d["state"].as_str() == Some("Booted") && d["isAvailable"].as_bool() != Some(false) {
                out.push(Simulator {
                    udid: udid.into(),
                    name: name.into(),
                    version,
                });
            }
        }
    }
    out
}

/// cargo-fandhe がビルドされた CPU から、シミュレータ向けの Rust の triple を決める（aarch64 は arm64 のシミュレータ、x86_64 は x86_64）。
pub(crate) fn simulator_triple(arch: &str) -> Option<&'static str> {
    match arch {
        "aarch64" => Some("aarch64-apple-ios-sim"),
        "x86_64" => Some("x86_64-apple-ios"),
        _ => None,
    }
}

/// 依存の解決と gen に使う triple。実機は `aarch64-apple-ios`、シミュレータは [`host_simulator_triple`]。
pub(crate) fn triple_for(device: bool) -> &'static str {
    if device {
        IOS_TRIPLE
    } else {
        host_simulator_triple()
    }
}

/// この cargo-fandhe が動く CPU のシミュレータの triple。`load_app` の metadata と iOS の gen が、
/// ビルド（[`simulator_triple`]）と同じ依存集合を使うために使う。対応しない CPU は実機向けで代用する（`prepare` が止める）。
pub(crate) fn host_simulator_triple() -> &'static str {
    simulator_triple(std::env::consts::ARCH).unwrap_or(IOS_TRIPLE)
}

/// 実環境を観測する。`commands` は PATH 上にあったコマンド名。
pub(super) fn detect(
    commands: &std::collections::BTreeSet<String>,
    action: Action,
    device: bool,
) -> IosEnv {
    let mut i = IosEnv {
        arch: std::env::consts::ARCH.to_string(),
        ..IosEnv::default()
    };
    if device {
        i.signing = ios_device::detect_signing();
    }
    if !commands.contains("xcrun") {
        return i;
    }
    let sdk = if device {
        "iphoneos"
    } else {
        "iphonesimulator"
    };
    i.sdk = output_of("xcrun", &["--sdk", sdk, "--show-sdk-path"]).is_some();
    if action == Action::Run && device {
        i.devicectl = output_of("xcrun", &["--find", "devicectl"]).is_some();
        if i.devicectl {
            i.devices = ios_device::detect_devices();
        }
    } else if action == Action::Run {
        i.simulator_env = std::env::var_os("FANDHE_IOS_SIMULATOR")
            .filter(|v| !v.is_empty())
            .and_then(|v| v.into_string().ok());
        i.simctl = output_of("xcrun", &["--find", "simctl"]).is_some();
        if i.simctl {
            i.booted = output_of("xcrun", &["simctl", "list", "devices", "booted", "-j"])
                .map(|o| parse_booted_simulators(&o))
                .unwrap_or_default();
        }
    }
    i
}

/// XML の plist の最上位の dict の末尾へ、キーと値（XML の断片）を足す。位置は [`scan_top`] が決める
/// （コメント・入れ子の中の `</dict>` は数えない）。最上位が空の `<dict/>` なら開始・終了タグへ展開して足す。
fn insert_top(body: &str, what: &str, key: &str, value: &str) -> Result<String, String> {
    let frag = format!("\t<key>{key}</key>\n\t{value}\n");
    let mut out = body.to_string();
    match scan_top(body).end {
        Some(TopEnd::Close(at)) => out.insert_str(at, &frag),
        Some(TopEnd::Empty(r)) => out.replace_range(r, &format!("<dict>\n{frag}</dict>")),
        None => {
            return Err(format!(
                "{what} を読めません（XML の plist の最上位に dict がありません）"
            ))
        }
    }
    Ok(out)
}

fn unescape_xml(v: &str) -> String {
    v.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// 最上位の dict の終わり。
enum TopEnd {
    /// 最上位の `</dict>` の開始位置。
    Close(usize),
    /// 空の最上位 `<dict/>` の範囲。
    Empty(std::ops::Range<usize>),
}

/// XML の plist の最上位の dict の 1 項目。
pub(super) struct Entry {
    pub key: String,
    /// 値が `<string>` ならその文字列（それ以外は `None`）。
    pub string: Option<String>,
    /// 値の要素（開始タグから終了タグまで）の範囲。dict・array が閉じなければ `None`。
    pub span: Option<std::ops::Range<usize>>,
}

/// XML の plist の最上位の dict の走査結果。
pub(super) struct TopDict {
    pub entries: Vec<Entry>,
    end: Option<TopEnd>,
}

/// XML の plist の最上位の dict を走査する。コメント・処理命令・DOCTYPE は飛ばし、
/// 入れ子の dict・array の中のキーは数えない（`info-plist` の追記は入れ子に同名キーを持ちうる）。
/// 最初の最上位の dict が閉じたところで止める。
/// ponytail: タグを数えるだけの走査。CDATA は扱わない（gen も Xcode も出さない）。
pub(super) fn scan_top(body: &str) -> TopDict {
    let mut t = TopDict {
        entries: Vec::new(),
        end: None,
    };
    let mut depth = 0usize; // dict・array の深さ。最上位の dict の中が 1
    let mut pending: Option<String> = None; // 値を待つ最上位のキー
    let mut open: Option<(usize, usize)> = None; // 範囲の終わりを待つ値（項目の添字・開始位置）
    let mut pos = 0;
    // `pos` からの本文を `close` まで読み、その後ろへ進む。
    let text_until = |pos: &mut usize, close: &str| {
        let end = body[*pos..].find(close).map_or(body.len(), |e| *pos + e);
        let text = unescape_xml(&body[*pos..end]);
        *pos = (end + close.len()).min(body.len());
        text
    };
    while let Some(i) = body[pos..].find('<') {
        let start = pos + i;
        if body[start..].starts_with("<!--") {
            pos = body[start..]
                .find("-->")
                .map_or(body.len(), |e| start + e + 3);
            continue;
        }
        let Some(e) = body[start..].find('>') else {
            break;
        };
        let tag = &body[start + 1..start + e];
        pos = start + e + 1;
        if tag.starts_with('?') || tag.starts_with('!') {
            continue;
        }
        let closing = tag.starts_with('/');
        let empty = tag.ends_with('/');
        let name = tag
            .trim_matches('/')
            .split_whitespace()
            .next()
            .unwrap_or("");
        let container = matches!(name, "dict" | "array");
        if closing {
            if container {
                if depth == 1 && name == "dict" {
                    t.end = Some(TopEnd::Close(start));
                    break;
                }
                depth = depth.saturating_sub(1);
                if depth == 1 {
                    if let Some((i, s)) = open.take() {
                        t.entries[i].span = Some(s..pos);
                    }
                }
            }
            continue;
        }
        if depth == 0 && name == "dict" && empty {
            t.end = Some(TopEnd::Empty(start..pos));
            break;
        }
        if depth == 1 && name == "key" && !empty {
            pending = Some(text_until(&mut pos, "</key>"));
            continue;
        }
        if depth == 1 {
            if let Some(key) = pending.take() {
                let string = match (name, empty) {
                    ("string", true) => Some(String::new()),
                    ("string", false) => Some(text_until(&mut pos, "</string>")),
                    _ => None,
                };
                // `<integer>` など文字列でも入れ物でもない値は、終了タグまで飛ばして範囲に含める。
                if !container && !empty && string.is_none() {
                    text_until(&mut pos, &format!("</{name}>"));
                }
                let span = (!container || empty).then_some(start..pos);
                if container && !empty {
                    open = Some((t.entries.len(), start));
                }
                t.entries.push(Entry { key, string, span });
            }
        }
        if container && !empty {
            depth += 1;
        }
    }
    t
}

fn has_top_key(body: &str, key: &str) -> bool {
    scan_top(body).entries.iter().any(|e| e.key == key)
}

/// XML の plist の最上位の dict で、`key` の値の文字列。無い・文字列でなければ `None`。
fn plist_string(body: &str, key: &str) -> Option<String> {
    scan_top(body)
        .entries
        .into_iter()
        .find(|e| e.key == key)
        .and_then(|e| e.string)
}

/// XML の plist の最上位の dict で、`key` の値の dict を、それだけを持つ XML の plist として返す。無い・dict でなければ `None`。
pub(super) fn plist_dict(body: &str, key: &str) -> Option<String> {
    let e = scan_top(body).entries.into_iter().find(|e| e.key == key)?;
    let v = &body[e.span?];
    v.starts_with("<dict").then(|| {
        format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n{v}\n</plist>\n")
    })
}

/// gen の Info.plist に、シミュレータ向けの `CFBundleSupportedPlatforms` を足す。
/// 生成物も eject した XML の plist も、最上位の dict の末尾（最後の `</dict>` の前）へ入れる。
/// 既に書かれていれば（eject・`info-plist` の追記）、組み立て時に決まる値と食い違いうるため拒否する。
pub fn simulator_info_plist(body: &str) -> Result<String, String> {
    with_platform(body, "iPhoneSimulator")
}

/// 実機向け（`CFBundleSupportedPlatforms` が `iPhoneOS`）。足し方と拒否の条件は [`simulator_info_plist`] と同じ。
pub fn device_info_plist(body: &str) -> Result<String, String> {
    with_platform(body, "iPhoneOS")
}

fn with_platform(body: &str, platform: &str) -> Result<String, String> {
    if has_top_key(body, "CFBundleSupportedPlatforms") {
        return Err("Info.plist に CFBundleSupportedPlatforms があります。シミュレータか実機かで cargo fandhe が決める値のため、eject した Info.plist・`info-plist` の追記から消してください".into());
    }
    insert_top(
        body,
        "Info.plist",
        "CFBundleSupportedPlatforms",
        &format!("<array>\n\t\t<string>{platform}</string>\n\t</array>"),
    )
}

/// 最終の Info.plist の `checks`（キー・何の値か・期待値）が一致するかを見る（iOS と macOS の `prepare` が使う）。
/// 食い違いは eject した Info.plist でしか起きない（gen は同じ値から作る）ため、直し方は `eject/<os>/Info.plist` を案内する。
pub(super) fn info_plist_problems(
    plist: &str,
    os: &str,
    checks: &[(&str, &str, &str)],
) -> Vec<String> {
    checks
        .iter()
        .filter_map(|&(key, what, want)| {
            let got = plist_string(plist, key);
            (got.as_deref() != Some(want)).then(|| {
                let got = got.map_or("文字列で書かれていません".to_string(), |g| format!("`{g}` です"));
                format!("Info.plist の {key} が {got}。{what}（`{want}`）にそろえてください。eject した `eject/{os}/Info.plist` を直すか、消して生成へ戻してください")
            })
        })
        .collect()
}

/// 実行体に埋める entitlements。`application-identifier` が無ければ bundle id を値として足す
/// （HealthKit はシミュレータでもこれが無いと `Missing application-identifier entitlement` で失敗する）。
pub fn simulator_entitlements(body: &str, bundle: &str) -> Result<String, String> {
    if has_top_key(body, "application-identifier") {
        return Ok(body.to_string());
    }
    insert_top(
        body,
        "entitlements",
        "application-identifier",
        &format!("<string>{}</string>", esc_xml(bundle)),
    )
}

/// gen の出力に拡張（`<prefix><name>/`）があれば、`.app` に入れない旨の案内（iOS と macOS の `prepare` が使う）。
pub(super) fn extensions_note(
    os: &str,
    files: &std::collections::BTreeMap<String, String>,
    prefix: &str,
) -> Option<Op> {
    let names: std::collections::BTreeSet<&str> = files
        .keys()
        .filter_map(|k| k.strip_prefix(prefix)?.split('/').next())
        .collect();
    (!names.is_empty()).then(|| {
        Op::Say(format!(
            "{os}: 拡張（{}）は .app に入れません（cargo fandhe は拡張のビルドに未対応です）。拡張を要る機能は動きません",
            names.into_iter().collect::<Vec<_>>().join("・")
        ))
    })
}

/// 前提を全件検査し、問題がなければ手順を返す。`dir` は `.app` と gen の出力の置き場。
pub(super) fn prepare(
    app: &App,
    opts: &Options,
    env: &Env,
    dir: &Path,
) -> Result<Vec<Op>, Vec<String>> {
    let i = &env.ios;
    let run = opts.action == Action::Run;
    let device = opts.device;
    let mut problems = Vec::new();
    if !env.commands.contains("xcrun") {
        problems.push(
            "xcrun がありません。Xcode を入れてください（App Store か developer.apple.com）"
                .to_string(),
        );
    } else if !i.sdk && device {
        problems.push("iOS（実機）の SDK が見つかりません。Xcode を入れ、`sudo xcode-select -s /Applications/Xcode.app/Contents/Developer` で選んでください（コマンドラインツールだけでは足りません）".to_string());
    } else if !i.sdk {
        problems.push("iOS シミュレータの SDK が見つかりません。Xcode を入れ、`sudo xcode-select -s /Applications/Xcode.app/Contents/Developer` で選んでください（コマンドラインツールだけでは足りません）".to_string());
    } else if run && device && !i.devicectl {
        problems.push("xcrun devicectl が使えません。Xcode 15 以上を入れ、`sudo xcode-select -s /Applications/Xcode.app/Contents/Developer` で選んでください".to_string());
    } else if run && !device && !i.simctl {
        problems.push("xcrun simctl が使えません。Xcode を入れ、`sudo xcode-select -s /Applications/Xcode.app/Contents/Developer` で選んでください".to_string());
    }
    let triple = if device {
        Some(IOS_TRIPLE)
    } else {
        simulator_triple(&i.arch)
    };
    match (triple, &env.installed_targets) {
        (None, _) => problems.push(format!(
            "この Mac の CPU（{}）向けの iOS シミュレータには対応していません",
            i.arch
        )),
        (Some(t), Some(installed)) if !installed.contains(t) => problems.push(format!(
            "Rust の target {t} がありません。`rustup target add {t}` を実行してください"
        )),
        _ => {}
    }
    let sim = if run && !device && i.simctl {
        i.chosen().map_err(|e| problems.push(e)).ok()
    } else {
        None
    };
    let target_device = if run && device && i.devicectl {
        ios_device::chosen(&i.devices)
            .map_err(|e| problems.push(e))
            .ok()
    } else {
        None
    };
    let plist = match app.apple_gen.as_ref().and_then(|g| g.get(INFO_PLIST)) {
        Some(p) if device => device_info_plist(p).map_err(|e| problems.push(e)).ok(),
        Some(p) => simulator_info_plist(p).map_err(|e| problems.push(e)).ok(),
        None => {
            problems.push(
                "iOS の gen 出力がありません（load_app を --os ios で呼んでください）".to_string(),
            );
            None
        }
    };
    if app.bundle_id.is_none() {
        problems.push("bundle id がありません。`[package.metadata.fandhe-app.ios]` に `bundle-id = \"com.example.app\"` を書いてください".to_string());
    }
    // 実行体はちょうど 1 つ（gen も同じ条件で止まる。ここは gen を通らない入力への備え）。
    let bin = match app.bins.as_slice() {
        [b] => Some(b.as_str()),
        _ => {
            problems.push("実行体（bin）がちょうど 1 つ要ります。src/main.rs か `[[bin]]` を 1 つにしてください".to_string());
            None
        }
    };
    let gen_ents = app.apple_gen.as_ref().and_then(|g| g.get(ENTITLEMENTS));
    let signed = device
        .then(|| {
            ios_device::signing(
                &i.signing,
                app.bundle_id.as_deref(),
                gen_ents.map(|s| s.as_str()),
            )
            .map_err(|e| problems.extend(e))
            .ok()
        })
        .flatten();
    // シミュレータは実行体に埋める。実機はプロファイル由来のものを署名に入れる（`signed`）。
    let ents = match (&app.apple_gen, &app.bundle_id, device) {
        (Some(g), Some(b), false) => g.get(ENTITLEMENTS).and_then(|e| {
            simulator_entitlements(e, b)
                .map_err(|e| problems.push(e))
                .ok()
        }),
        _ => None,
    };
    if let (Some(p), Some(b), Some(n)) = (&plist, &app.bundle_id, bin) {
        problems.extend(info_plist_problems(
            p,
            "ios",
            &[
                ("CFBundleIdentifier", "Cargo.toml の bundle-id", b),
                ("CFBundleExecutable", "実行体（bin）の名前", n),
                (
                    "MinimumOSVersion",
                    "cargo fandhe が cargo へ渡す最小 OS",
                    IOS_MIN_VERSION,
                ),
            ],
        ));
    }
    let (Some(triple), Some(plist), Some(bundle), Some(bin), Some(files), true, true) = (
        triple,
        plist,
        &app.bundle_id,
        bin,
        &app.apple_gen,
        problems.is_empty(),
        device == signed.is_some(),
    ) else {
        return Err(problems);
    };

    let gen_dir = dir.join("gen");
    let bundle_dir = dir.join(format!("{}.app", app.name));
    let within = app.target_dir.clone();
    let mut ops = vec![Op::Gen {
        dir: gen_dir.clone(),
        within: within.clone(),
        files: files.clone(),
    }];
    let mut args: Vec<String> = ["rustc", "--bin", bin, "--target", triple]
        .map(String::from)
        .into();
    if opts.release {
        args.push("--release".into());
    }
    args.extend(["--manifest-path".into(), app.manifest.display().to_string()]);
    if let Some(body) = ents {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        body.hash(&mut h);
        let ent_dir = dir.join("entitlements");
        let ent = ent_dir.join(format!("{:016x}.entitlements", h.finish()));
        ops.push(Op::Reset {
            dir: ent_dir,
            within: within.clone(),
        });
        ops.push(Op::Write {
            path: ent.clone(),
            within: within.clone(),
            body,
        });
        args.push("--".into());
        for a in [
            "-sectcreate",
            "__TEXT",
            "__entitlements",
            &ent.display().to_string(),
        ] {
            args.extend(["-C".into(), "link-arg=-Xlinker".into()]);
            args.extend(["-C".into(), format!("link-arg={a}")]);
        }
    }
    ops.push(Op::Spawn(Step {
        stage: "cargo",
        program: env.cargo.clone(),
        args,
        env: vec![("IPHONEOS_DEPLOYMENT_TARGET".into(), IOS_MIN_VERSION.into())],
    }));
    let profile = if opts.release { "release" } else { "debug" };
    // `.app` の作り直しは cargo の後ろ（コンパイルに失敗しても前回の `.app` を消さない）。
    ops.extend([
        Op::Reset {
            dir: bundle_dir.clone(),
            within: within.clone(),
        },
        Op::Copy {
            from: app.target_dir.join(triple).join(profile).join(bin),
            to: bundle_dir.join(bin),
            within: within.clone(),
        },
        Op::Write {
            path: bundle_dir.join("Info.plist"),
            within: within.clone(),
            body: plist,
        },
    ]);
    // 実機はプロファイルを同梱し、その entitlements で実署名する。シミュレータは ad-hoc。
    let mut sign: Vec<String> = vec!["--force".into(), "--sign".into()];
    let what = match signed {
        Some(s) => {
            let ent = dir.join("device.entitlements");
            ops.push(Op::Sealed(Box::new(Op::Copy {
                from: s.profile,
                to: bundle_dir.join("embedded.mobileprovision"),
                within: within.clone(),
            })));
            ops.push(Op::Write {
                path: ent.clone(),
                within: within.clone(),
                body: s.entitlements,
            });
            sign.extend([
                s.identity,
                "--entitlements".into(),
                ent.display().to_string(),
            ]);
            "実機"
        }
        None => {
            sign.push("-".into());
            "シミュレータ"
        }
    };
    sign.extend(["--timestamp=none".into(), bundle_dir.display().to_string()]);
    let codesign = Op::Spawn(Step {
        stage: "codesign",
        program: "codesign".into(),
        args: sign,
        env: Vec::new(),
    });
    // 実機の codesign は署名 ID を引数に持ち、失敗時に出しうるため出力を捕まえる。
    ops.push(if device {
        Op::Sealed(Box::new(codesign))
    } else {
        codesign
    });
    ops.extend(extensions_note("iOS", files, EXTENSIONS));
    ops.push(Op::Say(format!(
        "iOS {what}向けの成果物: {}",
        bundle_dir.display()
    )));
    if let Some(id) = target_device {
        // devicectl は端末の名前・識別子を出すため、出力を捕まえて終了状態だけを出す。
        let devicectl = |stage, args: &[&str]| {
            Op::Sealed(Box::new(Op::Spawn(Step {
                stage,
                program: "xcrun".into(),
                args: ["devicectl", "device"]
                    .iter()
                    .chain(args)
                    .map(|s| s.to_string())
                    .collect(),
                env: Vec::new(),
            })))
        };
        // 端末の名前・識別子は出さない。
        ops.push(Op::Say("iOS 実機へ入れて起動します".into()));
        ops.push(devicectl(
            "devicectl-install",
            &[
                "install",
                "app",
                "--device",
                id,
                &bundle_dir.display().to_string(),
            ],
        ));
        // 前回の起動が残っていれば止めてから起動し直す。
        ops.push(devicectl(
            "devicectl-launch",
            &[
                "process",
                "launch",
                "--device",
                id,
                "--terminate-existing",
                bundle,
            ],
        ));
    }
    if let Some(sim) = sim {
        let simctl = |stage, args: Vec<String>| {
            let mut a = vec!["simctl".to_string()];
            a.extend(args);
            Op::Spawn(Step {
                stage,
                program: "xcrun".into(),
                args: a,
                env: Vec::new(),
            })
        };
        ops.push(Op::Say(format!(
            "シミュレータ {} へ入れて起動します",
            sim.name
        )));
        ops.push(simctl(
            "simctl-install",
            vec![
                "install".into(),
                sim.udid.clone(),
                bundle_dir.display().to_string(),
            ],
        ));
        // 起動に失敗すると simctl は非 0 で終わる。前回の起動が残っていれば止めてから起動し直す。
        ops.push(simctl(
            "simctl-launch",
            vec![
                "launch".into(),
                "--terminate-running-process".into(),
                sim.udid.clone(),
                bundle.clone(),
            ],
        ));
    }
    Ok(ops)
}
