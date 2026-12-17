//! `cargo fandhe run|build --os ios` の手順（`run/mod.rs` の [`prepare`](super::prepare) から呼ばれる）。
//!
//! iOS シミュレータ向けと、`--device` の実機向け（署名・端末の選び方は `ios_device`）を扱う。Xcode プロジェクトを持たず、xcodebuild にも委譲しない。
//! 実機向けは triple が `aarch64-apple-ios`、`CFBundleSupportedPlatforms` が `iPhoneOS` で、entitlements は埋めずに
//! プロファイル由来のものを codesign に渡し、プロファイルを `embedded.mobileprovision` として同梱して実署名し、
//! （run は）`xcrun devicectl device install app`・`device process launch` で入れて起動する。
//! 流れは gen（iOS の分だけ）→ `cargo rustc --bin <bin> --target <シミュレータの triple>` → `.app` の作り直し →
//! 実行体と Info.plist（gen の出力に `CFBundleSupportedPlatforms` と Xcode が組み立て時に足す版のキーを足したもの）の配置 → `codesign --sign -`（ad-hoc）→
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
//! 到達した機能の拡張（`ios/extensions/<name>/`）は swiftc で `.appex` にして `PlugIns/` へ入れる（リンクの形は Xcode の app-extension と同じ）。
//! `AppIntents` を使う拡張は、Xcode と同じく swiftc の定数の抽出と `appintentsmetadataprocessor` で
//! `Metadata.appintents` を作って `.appex` に入れる（無いとシステムが intent を引けず、コントロール等の操作が届かない）。
//! 実機向けの拡張は拡張ごとのプロファイルを同梱し、その entitlements で本体より先に実署名する（`ios_device::extension_signing`）。
//! シミュレータは自動で起動しない（Android のエミュレータと同じ）。シミュレータ向けの署名は鍵の要らない ad-hoc だけで、秘密値は扱わない。
//! eject した Info.plist が bundle id・実行体名・最小 OS で Cargo.toml と食い違うと install・launch が原因の分からない失敗になるため、
//! 組み立て前に突き合わせて止める。`--device` とホストの検査は `load_app` より前に `run::check_os` が行う。

use std::collections::BTreeSet;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use super::ios_device::{self, Signing};
use super::windows::png_size;
use super::{output_of, Action, App, Env, Op, Options, Step};
use crate::native::{esc_xml, IosExtension, IOS_MIN_VERSION, IOS_TRIPLE};

/// gen の出力のうち本体の Info.plist と entitlements（`gen/` からの相対）。
const INFO_PLIST: &str = "ios/Info.plist";
const ENTITLEMENTS: &str = "ios/App.entitlements";
const EXTENSIONS: &str = "ios/extensions/";

/// release の profile の既定（鍵・cargo の環境変数・値）。実行体を小さくする（fat LTO と 1 単位のコード生成）。
/// 環境変数は利用者の `Cargo.toml` の profile より強いため、利用者が決めた鍵（[`App::release_profile`]）は渡さない。
pub const RELEASE_DEFAULTS: [(&str, &str, &str); 2] = [
    ("lto", "CARGO_PROFILE_RELEASE_LTO", "fat"),
    ("codegen-units", "CARGO_PROFILE_RELEASE_CODEGEN_UNITS", "1"),
];

/// TOML の本文（`Cargo.toml`・`.cargo/config.toml`）の `[profile.release]` に書かれた [`RELEASE_DEFAULTS`] の鍵。
/// 表の見出し・ドットの鍵・インラインの表（`profile.release = { lto = true }`・`profile = { release.lto = 1 }`）を見る。
/// インラインの表は括弧と引用符の深さを数えて項目に分け、`release` の下の鍵だけを拾う
/// （`profile = { dev = { lto = false } }` の入れ子で既定を消さない）。
// 注: 行ごとに読む簡易版。複数行の文字列・配列の中の行も鍵として読み、拾いすぎる（既定を入れない側へ倒れる）。
pub fn release_profile_keys(body: &str) -> BTreeSet<&'static str> {
    let mut table = String::new();
    let mut found = BTreeSet::new();
    for line in body.lines().map(str::trim) {
        if let Some(h) = line.strip_prefix('[') {
            table = norm_key(h.trim_start_matches('[').split(']').next().unwrap_or(""));
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let path = match table.as_str() {
            "" => norm_key(k),
            t => format!("{t}.{}", norm_key(k)),
        };
        visit_profile(&path, v, &mut found);
    }
    found
}

/// 鍵の空白と引用符を除く（`"profile" . release` → `profile.release`）。
fn norm_key(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(c, ' ' | '\t' | '"' | '\''))
        .collect()
}

/// `path` に値 `v` が書かれたとき、`profile.release` の下の [`RELEASE_DEFAULTS`] の鍵を `found` へ足す。
/// `profile`・`profile.release` のインラインの表は項目ごとに下りる。
fn visit_profile(path: &str, v: &str, found: &mut BTreeSet<&'static str>) {
    for (key, ..) in RELEASE_DEFAULTS {
        if path == format!("profile.release.{key}") {
            found.insert(key);
        }
    }
    if matches!(path, "profile" | "profile.release") {
        for (k, val) in inline_entries(v) {
            visit_profile(&format!("{path}.{k}"), val, found);
        }
    }
}

/// インラインの表 `{ … }` の深さ 1 の項目（[`norm_key`] した鍵, 値）。括弧（`{}`・`[]`）と
/// 文字列の中の `,`・`=`・括弧では切らない。表でなければ空。閉じ括弧が無ければ行の終わりまで。
fn inline_entries(v: &str) -> Vec<(String, &str)> {
    let Some(body) = v.trim().strip_prefix('{') else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let (mut depth, mut quote, mut esc) = (0usize, None, false);
    let (mut start, mut eq) = (0, None);
    let mut end = body.len();
    for (i, c) in body.char_indices() {
        if let Some(q) = quote {
            if esc {
                esc = false;
            } else if c == '\\' && q == '"' {
                esc = true;
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '{' | '[' => depth += 1,
            '}' | ']' if depth == 0 => {
                end = i;
                break;
            }
            '}' | ']' => depth -= 1,
            '=' if depth == 0 && eq.is_none() => eq = Some(i),
            ',' if depth == 0 => {
                if let Some(e) = eq.take() {
                    out.push((norm_key(&body[start..e]), body[e + 1..i].trim()));
                }
                start = i + 1;
            }
            _ => {}
        }
    }
    if let Some(e) = eq {
        out.push((norm_key(&body[start..e]), body[e + 1..end].trim()));
    }
    out
}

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
    /// App Intents のメタデータを作る道具の場所（`xcrun` があるときだけ調べる）。
    pub intents: Option<IntentsTools>,
    /// Info.plist に記す Xcode・SDK の版（`xcrun` があるときだけ調べる）。
    pub xcode: Option<XcodeStamp>,
}

/// Xcode がビルド時に Info.plist へ足す版のキー（`DT*`・`BuildMachineOSBuild`）の値。
/// App Store Connect はここから SDK と Xcode の版を読み、無いと受け取らない（90507・90534）。
/// 値は組み立てる時に `xcrun`・`xcodebuild -version`・`sw_vers` から取り、固定で書かない。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct XcodeStamp {
    /// `DTPlatformVersion`（`xcrun --show-sdk-platform-version`）。
    pub platform_version: String,
    /// `DTPlatformBuild`（platform の `version.plist` の `ProductBuildVersion`）。
    pub platform_build: String,
    /// `DTSDKName` の版の部分（`xcrun --show-sdk-version`）。
    pub sdk_version: String,
    /// `DTSDKBuild`（`xcrun --show-sdk-build-version`）。
    pub sdk_build: String,
    /// `DTXcode`（`Xcode 27.1` なら `2710`。[`dt_xcode`]）。
    pub xcode: String,
    /// `DTXcodeBuild`（`xcodebuild -version` の `Build version`）。
    pub xcode_build: String,
    /// `BuildMachineOSBuild`（`sw_vers -buildVersion`）。
    pub os_build: String,
}

/// `appintentsmetadataprocessor` に渡す Xcode の場所と版。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IntentsTools {
    /// `XcodeDefault.xctoolchain` の場所。
    pub toolchain: PathBuf,
    /// 対象の SDK の場所（`xcrun --sdk <sdk> --show-sdk-path`）。
    pub sdk_root: PathBuf,
    /// Xcode のビルド番号（`xcodebuild -version` の `Build version`）。メタデータに記録される。
    pub xcode_build: String,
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
    let sdk_root = output_of("xcrun", &["--sdk", sdk, "--show-sdk-path"]);
    i.sdk = sdk_root.is_some();
    let version = output_of("xcrun", &["xcodebuild", "-version"]);
    i.xcode = version.as_deref().and_then(|v| detect_stamp(sdk, v));
    i.intents = sdk_root.and_then(|r| {
        // swiftc は `<toolchain>/usr/bin/swiftc`。
        let swiftc = output_of("xcrun", &["--find", "swiftc"])?;
        let version = version?;
        Some(IntentsTools {
            toolchain: Path::new(swiftc.trim()).ancestors().nth(3)?.to_path_buf(),
            sdk_root: PathBuf::from(r.trim()),
            xcode_build: xcode_build(&version)?,
        })
    });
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

/// `sdk`（`iphoneos`・`iphonesimulator`）の [`XcodeStamp`] を観測する。1 つでも取れなければ `None`。
fn detect_stamp(sdk: &str, xcodebuild_version: &str) -> Option<XcodeStamp> {
    let x = |flag| {
        output_of("xcrun", &["--sdk", sdk, flag])
            .map(|o| o.trim().to_string())
            .filter(|o| !o.is_empty())
    };
    let platform = x("--show-sdk-platform-path")?;
    let version_plist = format!("{platform}/version.plist");
    let platform_build = output_of(
        "plutil",
        &["-extract", "ProductBuildVersion", "raw", &version_plist],
    )?;
    let os_build = output_of("sw_vers", &["-buildVersion"])?;
    let stamp = XcodeStamp {
        platform_version: x("--show-sdk-platform-version")?,
        platform_build: platform_build.trim().to_string(),
        sdk_version: x("--show-sdk-version")?,
        sdk_build: x("--show-sdk-build-version")?,
        xcode: dt_xcode(xcodebuild_version)?,
        xcode_build: xcode_build(xcodebuild_version)?,
        os_build: os_build.trim().to_string(),
    };
    (!stamp.platform_build.is_empty() && !stamp.os_build.is_empty()).then_some(stamp)
}

/// `xcodebuild -version` の出力から `DTXcode` の値を作る（`Xcode 27.1` → `2710`、`Xcode 16.2.1` → `1621`）。
/// Xcode の `XCODE_VERSION_ACTUAL` と同じ形: 主版を 2 桁、副版と修正版を 1 桁ずつ。どれかが範囲外なら `None`。
pub fn dt_xcode(version: &str) -> Option<String> {
    let v = version
        .lines()
        .find_map(|l| l.trim().strip_prefix("Xcode "))?
        .trim();
    let mut n = v.split('.').map(|p| p.parse::<u32>().ok());
    let (major, minor, patch) = (
        n.next()??,
        n.next().unwrap_or(Some(0))?,
        n.next().unwrap_or(Some(0))?,
    );
    (n.next().is_none() && major < 100 && minor < 10 && patch < 10)
        .then(|| format!("{major:02}{minor}{patch}"))
}

/// `xcodebuild -version` の出力からビルド番号（`Build version 27A9275` の `27A9275`）を取る。
pub fn xcode_build(version: &str) -> Option<String> {
    version
        .lines()
        .find_map(|l| l.trim().strip_prefix("Build version "))
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// 拡張が App Intents を使う（`frameworks` に `AppIntents` がある）。メタデータを作る段が要る。
fn uses_app_intents(e: &IosExtension) -> bool {
    e.frameworks.iter().any(|f| f == "AppIntents")
}

/// swiftc が定数を抽出する protocol（Xcode が `-const-gather-protocols-file` に渡すものと同じ）。
const INTENTS_PROTOCOLS: &str = r#"["AppIntent","EntityQuery","AppEntity","TransientEntity","AppEnum","AppShortcutProviding","AppShortcutsProvider","AnyResolverProviding","AppIntentsPackage","DynamicOptionsProvider"]"#;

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

pub(super) fn unescape_xml(v: &str) -> String {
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
    /// `<key>` の開始位置（項目ごと消すときに使う）。
    pub key_at: usize,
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
    let mut pending: Option<(String, usize)> = None; // 値を待つ最上位のキーとその `<key>` の位置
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
            pending = Some((text_until(&mut pos, "</key>"), start));
            continue;
        }
        if depth == 1 {
            if let Some((key, key_at)) = pending.take() {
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
                t.entries.push(Entry {
                    key,
                    key_at,
                    string,
                    span,
                });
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

/// Xcode が組み立て時に足す、版のキー。値は [`XcodeStamp`] から決まる。
const BUILD_KEYS: [&str; 9] = [
    "BuildMachineOSBuild",
    "DTCompiler",
    "DTPlatformBuild",
    "DTPlatformName",
    "DTPlatformVersion",
    "DTSDKBuild",
    "DTSDKName",
    "DTXcode",
    "DTXcodeBuild",
];

/// `.app`・`.appex` の Info.plist に、Xcode 27.1 が組み立て時に足すものと同じ版のキーを足す。
/// - 足すもの: [`BUILD_KEYS`]。実機（`device`）は `UIRequiredDeviceCapabilities` の `arm64` も
///   （実行体は arm64 だけ。無いと App Store Connect が 90502 で拒否する）
/// - エラー: [`BUILD_KEYS`] が既にある（eject・`info-plist` の追記。組み立て時の値と食い違いうる）。
///   実機で `UIRequiredDeviceCapabilities` が既にあり、`arm64` を含む配列でない
pub fn xcode_info_plist(body: &str, stamp: &XcodeStamp, device: bool) -> Result<String, String> {
    if let Some(key) = BUILD_KEYS.iter().find(|k| has_top_key(body, k)) {
        return Err(format!("Info.plist に {key} があります。組み立てる時に cargo fandhe が決める値のため、eject した Info.plist・`info-plist` の追記から消してください"));
    }
    let sdk = if device {
        "iphoneos"
    } else {
        "iphonesimulator"
    };
    let s = |v: &str| format!("<string>{}</string>", esc_xml(v));
    let mut out = body.to_string();
    for (key, value) in [
        ("BuildMachineOSBuild", s(&stamp.os_build)),
        ("DTCompiler", s("com.apple.compilers.llvm.clang.1_0")),
        ("DTPlatformBuild", s(&stamp.platform_build)),
        ("DTPlatformName", s(sdk)),
        ("DTPlatformVersion", s(&stamp.platform_version)),
        ("DTSDKBuild", s(&stamp.sdk_build)),
        ("DTSDKName", s(&format!("{sdk}{}", stamp.sdk_version))),
        ("DTXcode", s(&stamp.xcode)),
        ("DTXcodeBuild", s(&stamp.xcode_build)),
    ] {
        out = insert_top(&out, "Info.plist", key, &value)?;
    }
    let caps = "UIRequiredDeviceCapabilities";
    match scan_top(&out).entries.iter().find(|e| e.key == caps) {
        _ if !device => Ok(out),
        None => insert_top(
            &out,
            "Info.plist",
            caps,
            "<array>\n\t\t<string>arm64</string>\n\t</array>",
        ),
        Some(e) => {
            let v = e.span.clone().map(|r| &out[r]).unwrap_or_default();
            if v.starts_with("<array") && v.contains("<string>arm64</string>") {
                Ok(out)
            } else {
                Err(format!("Info.plist の {caps} に arm64 がありません。実行体が arm64 のため、`arm64` を含む配列にしてください"))
            }
        }
    }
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

/// 拡張の `sources`（ファイルかディレクトリ）を `.swift` のファイルへ展開する。ディレクトリは再帰する。名前順。
/// symlink は `sources` に直接書いたものもディレクトリ配下のものも辿らず、拾わない（拾うのは通常ファイルだけ）。
pub(crate) fn swift_files(
    sources: &[std::path::PathBuf],
) -> std::io::Result<Vec<std::path::PathBuf>> {
    let mut out = Vec::new();
    for s in sources {
        let md = std::fs::symlink_metadata(s)?;
        if md.is_dir() {
            let mut entries: Vec<_> = std::fs::read_dir(s)?
                .map(|e| e.map(|e| e.path()))
                .collect::<Result<_, _>>()?;
            entries.sort();
            out.extend(swift_files(&entries)?);
        } else if md.is_file() && s.extension().is_some_and(|x| x == "swift") {
            out.push(s.clone());
        }
    }
    Ok(out)
}

/// gen の拡張の Info.plist を、シミュレータ向けの `.appex` に入れる形にする（実機向けは [`device_extension_info_plist`]）。
/// - Xcode のビルド変数（名前・bundle id `<app>.<bundle-suffix>`・種類・版）を埋める。版は本体の Info.plist（`app_plist`）にそろえる
/// - `CFBundleSupportedPlatforms` と、無ければ `MinimumOSVersion`（宣言の `deployment-target`）を足す
/// - エラー: 埋められない変数が残る・`CFBundleSupportedPlatforms` が既にある
pub fn simulator_extension_info_plist(
    body: &str,
    e: &IosExtension,
    bundle: &str,
    app_plist: &str,
) -> Result<String, String> {
    extension_info_plist(body, e, bundle, app_plist, "iPhoneSimulator")
}

/// gen の拡張の Info.plist を、実機向けの `.appex` に入れる形にする（`CFBundleSupportedPlatforms` が `iPhoneOS`）。
pub fn device_extension_info_plist(
    body: &str,
    e: &IosExtension,
    bundle: &str,
    app_plist: &str,
) -> Result<String, String> {
    extension_info_plist(body, e, bundle, app_plist, "iPhoneOS")
}

fn extension_info_plist(
    body: &str,
    e: &IosExtension,
    bundle: &str,
    app_plist: &str,
    platform: &str,
) -> Result<String, String> {
    let version = |k| plist_string(app_plist, k).unwrap_or_default();
    let vars = [
        ("EXECUTABLE_NAME", e.name.clone()),
        ("PRODUCT_NAME", e.name.clone()),
        (
            "PRODUCT_BUNDLE_IDENTIFIER",
            format!("{bundle}.{}", e.bundle_suffix),
        ),
        ("PRODUCT_BUNDLE_PACKAGE_TYPE", "XPC!".into()),
        ("MARKETING_VERSION", version("CFBundleShortVersionString")),
        ("CURRENT_PROJECT_VERSION", version("CFBundleVersion")),
    ];
    let mut out = body.to_string();
    for (k, v) in vars {
        out = out.replace(&format!("$({k})"), &esc_xml(&v));
    }
    if let Some(i) = out.find("$(") {
        let var = out[i..].split(')').next().unwrap_or_default();
        return Err(format!("拡張 {} の Info.plist に cargo fandhe が埋められない Xcode の変数 {var}) があります。確定値にしてください", e.name));
    }
    let out = with_platform(&out, platform)?;
    if has_top_key(&out, "MinimumOSVersion") {
        return Ok(out);
    }
    let min = format!("<string>{}</string>", esc_xml(&e.deployment_target));
    insert_top(&out, "Info.plist", "MinimumOSVersion", &min)
}

/// 拡張 1 つを `.appex` の実行体にする swiftc の引数（`xcrun` の後ろ）。`arch` は swiftc の名前（`arm64`・`x86_64`）。
/// `-e _NSExtensionMain`・`-application-extension` は Xcode の app-extension のリンクと同じ。
/// `ents` は実行体に埋める entitlements（シミュレータ向けだけ。実機は署名に入れる）。
fn swiftc_args(
    e: &IosExtension,
    arch: &str,
    device: bool,
    release: bool,
    out: &Path,
    ents: Option<&Path>,
) -> Vec<String> {
    let sdk = if device {
        "iphoneos"
    } else {
        "iphonesimulator"
    };
    let target = ext_target(e, arch, device);
    let opt = if release { "-O" } else { "-Onone" };
    let mut a: Vec<String> = [
        "--sdk",
        sdk,
        "swiftc",
        "-target",
        &target,
        "-module-name",
        &e.name,
    ]
    .into_iter()
    .chain([
        "-parse-as-library",
        "-application-extension",
        opt,
        "-emit-executable",
        "-o",
    ])
    .map(String::from)
    .collect();
    a.push(out.display().to_string());
    if uses_app_intents(e) {
        // 定数の抽出は whole-module のときだけ 1 ファイルに出る。
        a.extend(["-wmo".into(), "-emit-const-values-path".into()]);
        a.push(format!("{}.swiftconstvalues", out.display()));
        a.extend(["-Xfrontend", "-const-gather-protocols-file", "-Xfrontend"].map(String::from));
        a.push(format!("{}.protocols.json", out.display()));
    }
    a.extend(e.sources.iter().map(|p| p.display().to_string()));
    let mut link = vec!["-e".to_string(), "_NSExtensionMain".into()];
    if let Some(p) = ents {
        link.extend(["-sectcreate", "__TEXT", "__entitlements"].map(String::from));
        link.push(p.display().to_string());
    }
    for x in link {
        a.extend(["-Xlinker".into(), x]);
    }
    for f in &e.frameworks {
        a.extend(["-framework".into(), f.clone()]);
    }
    a
}

/// 拡張の swiftc の `-target`（`arch` は `arm64`・`x86_64`）。
fn ext_target(e: &IosExtension, arch: &str, device: bool) -> String {
    let suffix = if device { "" } else { "-simulator" };
    format!("{arch}-apple-ios{}{suffix}", e.deployment_target)
}

/// `out`（swiftc が作った拡張の実行体）から `Metadata.appintents` を `<out>.intents/` に作る段。
fn intents_ops(
    e: &IosExtension,
    t: &IntentsTools,
    target: &str,
    out: &Path,
    within: &Path,
) -> Vec<Op> {
    let o = out.display();
    let list = |ext: &str, body: String| Op::Write {
        path: PathBuf::from(format!("{o}.{ext}")),
        within: within.to_path_buf(),
        body,
    };
    let sources: String = e
        .sources
        .iter()
        .map(|p| format!("{}\n", p.display()))
        .collect();
    let mut args: Vec<String> = ["appintentsmetadataprocessor", "--output"]
        .map(String::from)
        .into();
    args.push(format!("{o}.intents"));
    for (k, v) in [
        ("--toolchain-dir", t.toolchain.display().to_string()),
        ("--module-name", e.name.clone()),
        ("--sdk-root", t.sdk_root.display().to_string()),
        ("--xcode-version", t.xcode_build.clone()),
        ("--platform-family", "iOS".into()),
        ("--deployment-target", e.deployment_target.clone()),
        ("--target-triple", target.into()),
        ("--source-file-list", format!("{o}.sources")),
        ("--swift-const-vals-list", format!("{o}.constvalues")),
        ("--binary-file", o.to_string()),
    ] {
        args.extend([k.to_string(), v]);
    }
    args.extend(
        [
            "--force",
            "--deployment-aware-processing",
            "--no-app-shortcuts-localization",
        ]
        .map(String::from),
    );
    vec![
        list("sources", sources),
        list("constvalues", format!("{o}.swiftconstvalues\n")),
        Op::Spawn(Step {
            stage: "appintents",
            program: "xcrun".into(),
            args,
            env: Vec::new(),
        }),
    ]
}

/// asset catalog のアイコンの名前（actool の `--app-icon`・Info.plist の `CFBundleIconName`）。
const APP_ICON: &str = "AppIcon";

/// アイコンを宣言しないアプリへの案内。止めず、既定のアイコンも入れない。
/// - 止めない: run・build は開発中の確認に使い、アイコンが無くても入れて起動できる
/// - 既定を入れない: 仮の絵のまま提出まで気付かない。アイコンが無い提出を止めるのは提出の手順の役目
const NO_ICON: &str = "iOS: アプリアイコンがありません。ホーム画面のアイコンは空白になり、ストアの検証も通りません。`[package.metadata.fandhe-app.ios]` に `icon = \"<1024x1024 の PNG>\"` を書いてください";

/// `fandhe-app.ios.icon` を確かめ、絶対パスを返す（`load_app` が呼ぶ）。
/// - 前提: `rel` は crate からの相対の形（`AppConfig::parse` が検査済み）
/// - エラー: crate の外・通常ファイルでない・1024x1024 の PNG でない・透過あり（ストアの検証が透過を拒む）
pub(super) fn icon_path(app_dir: &Path, rel: &str) -> Result<PathBuf, Vec<String>> {
    let err = |m: String| vec![format!("fandhe-app.ios.icon: `{rel}` {m}")];
    let root = app_dir
        .canonicalize()
        .map_err(|e| err(format!("の置き場を解決できません: {e}")))?;
    let p = root
        .join(rel)
        .canonicalize()
        .map_err(|_| err("が存在しません".into()))?;
    if !p.starts_with(&root) {
        return Err(err("が crate の外を指しています".into()));
    }
    if !p.is_file() {
        return Err(err("は通常ファイルではありません".into()));
    }
    match std::fs::read(&p).map(|b| png_size(&b)) {
        Ok(Some((1024, 1024, false))) => Ok(p),
        Ok(Some((1024, 1024, true))) => Err(err("は透過を持っています。透過の無い PNG にしてください（App Store は透過のあるアイコンを拒否します）".into())),
        Ok(Some((w, h, _))) => Err(err(format!("は 1024x1024 の PNG にしてください（今は {w}x{h}）"))),
        Ok(None) => Err(err("は 1024x1024 の PNG にしてください（PNG ではないか、途中で切れています）".into())),
        Err(e) => Err(err(format!("を読めません: {e}"))),
    }
}

/// Info.plist に、actool が `.app` へ入れるアイコンを指す `CFBundleIcons`（iPhone・iPad）を足す。
/// 値は 1024 の 1 枚から actool が `--output-partial-info-plist` に出すものと同じ（Xcode 27.1 で確認）。
/// 既に書かれていれば（eject・`info-plist` の追記）、食い違いうるため拒否する。
pub fn icon_info_plist(body: &str) -> Result<String, String> {
    let mut out = body.to_string();
    for (key, files) in [
        ("CFBundleIcons", &["AppIcon60x60"][..]),
        ("CFBundleIcons~ipad", &["AppIcon60x60", "AppIcon76x76"]),
    ] {
        if has_top_key(body, key) {
            return Err(format!("Info.plist に {key} があります。`fandhe-app.ios.icon` から cargo fandhe が決める値のため、eject した Info.plist・`info-plist` の追記から消してください"));
        }
        let files: String = files
            .iter()
            .map(|f| format!("\t\t\t\t<string>{f}</string>\n"))
            .collect();
        let value = format!("<dict>\n\t\t<key>CFBundlePrimaryIcon</key>\n\t\t<dict>\n\t\t\t<key>CFBundleIconFiles</key>\n\t\t\t<array>\n{files}\t\t\t</array>\n\t\t\t<key>CFBundleIconName</key>\n\t\t\t<string>{APP_ICON}</string>\n\t\t</dict>\n\t</dict>");
        out = insert_top(&out, "Info.plist", key, &value)?;
    }
    Ok(out)
}

/// アイコンを 1 枚の asset catalog にし、actool で `.app` へ `Assets.car` と iPhone・iPad の PNG を入れる手順。
fn icon_ops(icon: &Path, dir: &Path, bundle_dir: &Path, within: &Path, device: bool) -> Vec<Op> {
    let work = dir.join("icon");
    let catalog = work.join("Assets.xcassets");
    let set = catalog.join(format!("{APP_ICON}.appiconset"));
    let platform = if device {
        "iphoneos"
    } else {
        "iphonesimulator"
    };
    let mut args: Vec<String> = vec![
        "actool".into(),
        "--compile".into(),
        bundle_dir.display().to_string(),
    ];
    for (k, v) in [
        ("--platform", platform),
        ("--minimum-deployment-target", IOS_MIN_VERSION),
        ("--app-icon", APP_ICON),
        ("--target-device", "iphone"),
        ("--target-device", "ipad"),
        ("--output-format", "human-readable-text"),
    ] {
        args.extend([k.into(), v.into()]);
    }
    args.extend([
        "--output-partial-info-plist".into(),
        work.join("partial.plist").display().to_string(),
        "--errors".into(),
        "--warnings".into(),
        catalog.display().to_string(),
    ]);
    vec![
        Op::Reset {
            dir: work,
            within: within.into(),
        },
        Op::Copy {
            from: icon.into(),
            to: set.join("icon.png"),
            within: within.into(),
        },
        Op::Write {
            path: set.join("Contents.json"),
            within: within.into(),
            body: r#"{"images":[{"filename":"icon.png","idiom":"universal","platform":"ios","size":"1024x1024"}],"info":{"author":"xcode","version":1}}"#.into(),
        },
        Op::Spawn(Step {
            stage: "actool",
            program: "xcrun".into(),
            args,
            env: Vec::new(),
        }),
    ]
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
    // SDK が無いときは上の検査が既に止める。
    if i.sdk && i.xcode.is_none() {
        problems.push("Xcode と SDK の版を読めません（`xcodebuild -version`・`xcrun --show-sdk-version` 等が通りません）。Xcode を入れ、`sudo xcode-select -s /Applications/Xcode.app/Contents/Developer` で選んでください".to_string());
    }
    let stamp = i.xcode.clone().unwrap_or_default();
    let with_stamp =
        |p: Result<String, String>| p.and_then(|p| xcode_info_plist(&p, &stamp, device));
    let plist = match app.apple_gen.as_ref().and_then(|g| g.get(INFO_PLIST)) {
        Some(p) if device => with_stamp(device_info_plist(p))
            .map_err(|e| problems.push(e))
            .ok(),
        Some(p) => with_stamp(simulator_info_plist(p))
            .map_err(|e| problems.push(e))
            .ok(),
        None => {
            problems.push(
                "iOS の gen 出力がありません（load_app を --os ios で呼んでください）".to_string(),
            );
            None
        }
    };
    let plist = match (plist, &app.ios_icon) {
        (Some(p), Some(_)) => icon_info_plist(&p).map_err(|e| problems.push(e)).ok(),
        (p, _) => p,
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
    // 拡張を `.appex` にして入れる。Info.plist・entitlements・プロファイルの誤りは組み立て前にまとめて出す。
    let mut exts = Vec::new();
    if let (Some(p), Some(b), Some(g)) = (&plist, &app.bundle_id, &app.apple_gen) {
        for e in &app.ios_extensions {
            let at = |f: &str| format!("{EXTENSIONS}{}/{f}", e.name);
            let Some(body) = g.get(&at("Info.plist")).filter(|_| !e.sources.is_empty()) else {
                problems.push(format!(
                    "拡張 {} の .swift のファイルか、gen の Info.plist がありません",
                    e.name
                ));
                continue;
            };
            let ext_bundle = format!("{b}.{}", e.bundle_suffix);
            // SDK が無いときは上の検査が既に止める。
            if uses_app_intents(e) && i.sdk && i.intents.is_none() {
                problems.push(format!(
                    "拡張 {} の App Intents のメタデータを作れません（Xcode の swiftc・xcodebuild が見つかりません）。Xcode を入れ、`sudo xcode-select -s /Applications/Xcode.app/Contents/Developer` で選んでください",
                    e.name
                ));
            }
            let gen_ents = g.get(&at(&format!("{}.entitlements", e.name)));
            // シミュレータは実行体に埋める entitlements、実機はプロファイルと署名に入れる entitlements。
            let (ents, ext_signed) = if device {
                let s = ios_device::extension_signing(
                    &i.signing,
                    &e.name,
                    &e.bundle_suffix,
                    &ext_bundle,
                    gen_ents.map(|s| s.as_str()),
                )
                .map_err(|x| problems.extend(x))
                .ok();
                (s.as_ref().map(|(_, x)| x.clone()), s.map(|(p, _)| p))
            } else {
                let x = gen_ents.and_then(|x| {
                    simulator_entitlements(x, &ext_bundle)
                        .map_err(|x| problems.push(x))
                        .ok()
                });
                (x, None)
            };
            let ext_plist = if device {
                device_extension_info_plist(body, e, b, p)
            } else {
                simulator_extension_info_plist(body, e, b, p)
            };
            let ext_plist = with_stamp(ext_plist);
            match ext_plist {
                Ok(ext_plist) => {
                    // 同梱する実行体名・bundle id・swiftc の -target の最小 OS と食い違うと拡張を起動できない。
                    let found = info_plist_problems(
                        &ext_plist,
                        &format!("ios/extensions/{}", e.name),
                        &[
                            (
                                "CFBundleIdentifier",
                                "本体の bundle-id と bundle-suffix",
                                &ext_bundle,
                            ),
                            ("CFBundleExecutable", "拡張の名前", &e.name),
                            (
                                "MinimumOSVersion",
                                "宣言の deployment-target",
                                &e.deployment_target,
                            ),
                        ],
                    );
                    if found.is_empty() {
                        exts.push((e, ext_plist, ents, ext_signed));
                    }
                    problems.extend(found);
                }
                Err(x) => problems.push(x),
            }
        }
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
    // release は実行体の記号表を除く（Xcode の release の既定と同じ。`.app` が 2 MB ほど縮む）。
    // `cargo rustc` の `--` の後ろは最後のリンクにだけ効くため、依存は作り直さない。
    if opts.release {
        if !args.iter().any(|a| a == "--") {
            args.push("--".into());
        }
        args.extend(["-C".into(), "strip=symbols".into()]);
    }
    let mut cargo_env = vec![("IPHONEOS_DEPLOYMENT_TARGET".into(), IOS_MIN_VERSION.into())];
    // LTO は依存を含む全体に効かせるため、`--` の後ろでなく profile（環境変数）で渡す。
    if opts.release {
        cargo_env.extend(
            RELEASE_DEFAULTS
                .iter()
                .filter(|(k, ..)| !app.release_profile.contains(k))
                .map(|(_, var, v)| (var.to_string(), v.into())),
        );
    }
    ops.push(Op::Spawn(Step {
        stage: "cargo",
        program: env.cargo.clone(),
        args,
        env: cargo_env,
    }));
    let ext_dir = dir.join("extensions");
    if !exts.is_empty() {
        ops.push(Op::Reset {
            dir: ext_dir.clone(),
            within: within.clone(),
        });
    }
    let arch = if triple.starts_with("x86_64") {
        "x86_64"
    } else {
        "arm64"
    };
    for (e, _, ents, _) in &exts {
        let ent = ents.as_ref().map(|body| {
            let p = ext_dir.join(format!("{}.entitlements", e.name));
            ops.push(Op::Write {
                path: p.clone(),
                within: within.clone(),
                body: body.clone(),
            });
            p
        });
        let out = ext_dir.join(&e.name);
        let intents = i.intents.as_ref().filter(|_| uses_app_intents(e));
        if intents.is_some() {
            ops.push(Op::Write {
                path: PathBuf::from(format!("{}.protocols.json", out.display())),
                within: within.clone(),
                body: INTENTS_PROTOCOLS.into(),
            });
        }
        ops.push(Op::Spawn(Step {
            stage: "swiftc",
            program: "xcrun".into(),
            args: swiftc_args(
                e,
                arch,
                device,
                opts.release,
                &out,
                ent.as_deref().filter(|_| !device),
            ),
            env: Vec::new(),
        }));
        if let Some(t) = intents {
            ops.extend(intents_ops(
                e,
                t,
                &ext_target(e, arch, device),
                &out,
                &within,
            ));
        }
    }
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
    // --deep を使わないため、拡張 → 本体の順に署名する。
    for (e, ext_plist, _, ext_profile) in exts {
        let appex = bundle_dir.join("PlugIns").join(format!("{}.appex", e.name));
        ops.extend([
            Op::Copy {
                from: ext_dir.join(&e.name),
                to: appex.join(&e.name),
                within: within.clone(),
            },
            Op::Write {
                path: appex.join("Info.plist"),
                within: within.clone(),
                body: ext_plist,
            },
        ]);
        if uses_app_intents(e) {
            ops.push(Op::CopyDir {
                from: ext_dir.join(format!("{}.intents/Metadata.appintents", e.name)),
                to: appex.join("Metadata.appintents"),
            });
        }
        let mut sign: Vec<String> = vec!["--force".into(), "--sign".into()];
        match (&signed, ext_profile) {
            (Some(s), Some(profile)) => {
                ops.push(Op::Sealed(Box::new(Op::Copy {
                    from: profile,
                    to: appex.join("embedded.mobileprovision"),
                    within: within.clone(),
                })));
                sign.extend([
                    s.identity.clone(),
                    "--entitlements".into(),
                    ext_dir
                        .join(format!("{}.entitlements", e.name))
                        .display()
                        .to_string(),
                ]);
            }
            _ => sign.push("-".into()),
        }
        sign.extend(["--timestamp=none".into(), appex.display().to_string()]);
        let codesign = Op::Spawn(Step {
            stage: "codesign-extension",
            program: "codesign".into(),
            args: sign,
            env: Vec::new(),
        });
        // 実機の codesign は署名 ID を引数に持つ（本体と同じく出力を捕まえる）。
        ops.push(if device {
            Op::Sealed(Box::new(codesign))
        } else {
            codesign
        });
    }
    if let Some(icon) = &app.ios_icon {
        ops.extend(icon_ops(icon, dir, &bundle_dir, &within, device));
    }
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
    if app.ios_icon.is_none() {
        ops.push(Op::Say(NO_ICON.into()));
    }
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

#[cfg(all(test, unix))]
mod tests {
    use super::{release_profile_keys, swift_files};

    /// `[profile.release]` の見出し・ドットの鍵・インラインの表を拾い、ほかの profile・package 別の上書きは拾わない。
    #[test]
    fn release_profile_keys_reads_only_the_release_profile() {
        let keys = |b: &str| release_profile_keys(b).into_iter().collect::<Vec<_>>();
        for (body, want) in [
            ("", vec![]),
            ("[profile.release]\nlto = false\n", vec!["lto"]),
            (
                "[ profile . \"release\" ] # 注\ncodegen-units=16",
                vec!["codegen-units"],
            ),
            ("profile.release.lto = \"thin\"\n", vec!["lto"]),
            (
                "[profile]\nrelease = { lto = true, codegen-units = 4 }\n",
                vec!["codegen-units", "lto"],
            ),
            ("profile.release = { \"lto\" = 'off' }\n", vec!["lto"]),
            // #2187: インラインの表は release の下だけを拾い、dev の入れ子・引用符の中は拾わない。
            ("profile = { dev = { lto = false } }\n", vec![]),
            (
                "profile = { dev = { lto = false }, release = { codegen-units = 4 } }\n",
                vec!["codegen-units"],
            ),
            ("profile = { release.lto = false }\n", vec!["lto"]),
            (
                "profile = { \"release\" . 'codegen-units' = 1, dev.lto = true }\n",
                vec!["codegen-units"],
            ),
            ("profile = { dev = { release = { lto = 1 } } }\n", vec![]),
            (
                "profile = { dev = { x = \"{\" }, release = { lto = true } }\n",
                vec!["lto"],
            ),
            (
                "profile = { dev = { x = \"}, release.lto = 1\" } }\n",
                vec![],
            ),
            (
                "profile = { dev = { x = '{' }, release.codegen-units = 1 }\n",
                vec!["codegen-units"],
            ),
            ("[profile.release]\nopt-level = 3\n# lto = true\n", vec![]),
            ("[profile.dev]\nlto = true\ncodegen-units = 1\n", vec![]),
            ("[profile.release.package.foo]\ncodegen-units = 1\n", vec![]),
            (
                "[profile.release.build-override]\ncodegen-units = 1\n",
                vec![],
            ),
            ("[profile.release]\n[package]\nlto = 1\n", vec![]),
        ] {
            assert_eq!(keys(body), want, "{body}");
        }
    }

    /// `sources` に直接書いた symlink（`.swift` 名のファイル・ディレクトリ）を拾わない。通常ファイルとディレクトリは拾う。
    #[test]
    fn swift_files_skips_symlinks_given_directly() {
        let d = std::env::temp_dir().join(format!("fandhe-ios-swift-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("dir")).expect("mkdir");
        std::fs::write(d.join("a.swift"), "").expect("write");
        std::fs::write(d.join("dir/b.swift"), "").expect("write");
        std::os::unix::fs::symlink(d.join("a.swift"), d.join("link.swift")).expect("link");
        std::os::unix::fs::symlink(d.join("dir"), d.join("ldir.swift")).expect("link");

        let got = swift_files(&[
            d.join("a.swift"),
            d.join("dir"),
            d.join("link.swift"),
            d.join("ldir.swift"),
        ]);
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(
            got.expect("swift_files"),
            vec![d.join("a.swift"), d.join("dir/b.swift")]
        );
    }
}
