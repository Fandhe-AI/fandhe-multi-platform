//! `cargo fandhe run|build`: アプリを各 OS 向けにビルド・起動する（REQ-21 / TASK-21.5）。
//!
//! 構成は 3 層に分ける。
//! - 純粋関数 [`prepare`]: アプリ情報（[`App`]）・オプション・環境のスナップショット（[`Env`]）から、
//!   前提の不足を全件集めて返すか、実行する手順（[`Op`] の列）を返す。ファイルにも環境変数にも触れない
//! - 入力の取得 [`load_app`]・[`detect_env`]: `cargo metadata` と実環境（PATH・rustup・wasm-bindgen の版）から入力を作る
//! - 実行器 [`execute`]: 手順を順に実行するだけ。判断は持たない
//!
//! Windows・Linux は cargo への委譲（パッケージ ID を宣言した Windows の build だけ `windows` モジュール）、macOS は `macos` モジュール（gen の Info.plist を入れた `.app`）、Web は `web` モジュール、
//! Android は `android` モジュール、iOS は `ios` モジュール（実機の `--device` は `ios_device` も使う）。`scripts/` は gallery 専用で利用者に配られないため呼ばない。
//! 終了コードは `main.rs` が決める（失敗は 1）。エラー文に環境変数の値は出さない（security.md）。
//! 設計は `docs/architecture/run-build-cli.md`。

mod android;
mod ios;
mod ios_device;
mod macos;
mod serve;
mod submit;
mod web;
mod windows;

pub use android::{parse_adb_devices, AndroidEnv, PLAY_CREDENTIALS};
pub use ios::{
    choose_simulator, device_extension_info_plist, device_info_plist, dt_xcode, icon_info_plist,
    parse_booted_simulators, simulator_entitlements, simulator_extension_info_plist,
    simulator_info_plist, xcode_build, xcode_info_plist, IntentsTools, IosEnv, Simulator,
    XcodeStamp, RELEASE_DEFAULTS,
};
pub use ios_device::{
    device_entitlements, extension_profile_var, identity_matches, is_distribution,
    parse_devicectl_devices, Profile, Signing,
};
pub use macos::host_triple as macos_host_triple;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
pub use submit::{
    describe as submit_describe, parse_submit_args, perform as submit_perform,
    prepare as submit_prepare, submit_cli, SubmitEnv, SubmitOptions, ASC_ISSUER_ID, ASC_KEY_FILE,
    ASC_KEY_ID,
};

use crate::native::{
    app_root, generate_android, generate_ios, generate_macos, generate_web, is_version_code,
    shell_overlay, windows_manifest, AppInfo, IosExtension, ANDROID_TRIPLE, EJECT_NOTE,
    WEB_MANIFEST_PATH, WEB_TRIPLE,
};
use crate::reach::reachable;
use crate::workspace::{collect, run_metadata, Found};

/// 対象 OS。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Macos,
    Windows,
    Linux,
    Web,
    Android,
    /// iOS。省略はシミュレータ、`--device` で実機。
    Ios,
}

impl Os {
    /// `--os` の値。
    pub fn name(self) -> &'static str {
        match self {
            Os::Macos => "macos",
            Os::Windows => "windows",
            Os::Linux => "linux",
            Os::Web => "web",
            Os::Android => "android",
            Os::Ios => "ios",
        }
    }

    fn parse(s: &str) -> Option<Os> {
        [
            Os::Macos,
            Os::Windows,
            Os::Linux,
            Os::Web,
            Os::Android,
            Os::Ios,
        ]
        .into_iter()
        .find(|o| o.name() == s)
    }

    /// このプロセスが動いているデスクトップ OS。対応外（BSD 等）は `None`。
    pub fn host() -> Option<Os> {
        match std::env::consts::OS {
            "macos" => Some(Os::Macos),
            "windows" => Some(Os::Windows),
            "linux" => Some(Os::Linux),
            _ => None,
        }
    }

    /// `cargo metadata --filter-platform` に渡す triple。デスクトップはホスト向けなので絞らない。iOS は `device` で実機かシミュレータかが決まる。
    fn triple(self, device: bool) -> Option<&'static str> {
        match self {
            Os::Web => Some(WEB_TRIPLE),
            Os::Android => Some(ANDROID_TRIPLE),
            Os::Ios => Some(ios::triple_for(device)),
            Os::Macos | Os::Windows | Os::Linux => None,
        }
    }
}

/// サブコマンド。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Run,
    Build,
}

/// `run` / `build` のオプション。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    /// `run`（ビルドして起動）か `build`。
    pub action: Action,
    /// 省略はホストのデスクトップ OS。
    pub os: Option<Os>,
    /// `--release`。
    pub release: bool,
    /// `--manifest-path`。省略はカレントのパッケージ。
    pub manifest: Option<PathBuf>,
    /// `--device`（iOS の実機）。`--os ios` 以外では `check_os` が止める。
    pub device: bool,
    /// submit（Android）だけが真。殻に Gradle Play Publisher を足し、内部テストへ送る段を足す。
    pub publish: bool,
    /// `--version-code`（Android の殻の `versionCode`）。`fandhe-app.android.version-code` より優先する。
    /// `--os android` 以外では `check_os` が止める。
    pub version_code: Option<u32>,
}

/// `args` は `run` / `build` から始まる引数列。解釈できなければ `None`（使い方を出す側が終了コード 2 にする）。
/// 同じオプションの重複、`-` で始まる `--manifest-path` の値、範囲外（1〜2100000000 の外）の `--version-code`、
/// 未知のオプションは拒否する。
pub fn parse_args(args: &[&str]) -> Option<Options> {
    let (action, rest) = match args.split_first()? {
        (&"run", r) => (Action::Run, r),
        (&"build", r) => (Action::Build, r),
        _ => return None,
    };
    let mut o = Options {
        action,
        os: None,
        release: false,
        manifest: None,
        device: false,
        publish: false,
        version_code: None,
    };
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        match *a {
            "--release" if !o.release => o.release = true,
            "--device" if !o.device => o.device = true,
            "--os" if o.os.is_none() => o.os = Some(Os::parse(it.next()?)?),
            "--version-code" if o.version_code.is_none() => {
                o.version_code = Some(it.next()?.parse().ok().filter(|&n| is_version_code(n))?);
            }
            "--manifest-path" if o.manifest.is_none() => {
                let v = it.next()?;
                if v.starts_with('-') {
                    return None;
                }
                o.manifest = Some(PathBuf::from(v));
            }
            _ => return None,
        }
    }
    Some(o)
}

/// アプリ（`cargo metadata` の root package）から、手順の組み立てに要る値だけを抜いたもの。
#[derive(Clone, Debug)]
pub struct App {
    /// package 名。成果物の置き場 `<target_dir>/fandhe/<name>/<os>/` に使う。
    pub name: String,
    /// アプリの `Cargo.toml`（絶対パス）。cargo へ `--manifest-path` で渡す。
    pub manifest: PathBuf,
    /// アプリの crate のディレクトリ。
    pub dir: PathBuf,
    /// `cargo metadata` の `target_directory`。成果物の置き場の根。
    pub target_dir: PathBuf,
    /// 実行体（bin target）の名前。
    pub bins: Vec<String>,
    /// package の版。Android の殻の `versionName`。
    pub version: String,
    /// `fandhe-app.android.version-code`（Android のときだけ読む）。殻の `versionCode` の既定（無ければ 1）。
    pub version_code: Option<u32>,
    /// `cdylib` を含む lib の名前（`_` 区切り）。Web の wasm・Android の `.so` の元。
    pub cdylib: Option<String>,
    /// アプリの依存解決（Cargo.lock）にある `wasm-bindgen` の版（Web のときだけ調べる）。
    pub wasm_bindgen: Option<String>,
    /// アプリの `web/` ディレクトリ（あれば。Web のときだけ調べる）。成果物へ丸ごと写す。
    pub web_dir: Option<PathBuf>,
    /// `web_dir` に `index.html` があるか。無ければ既定の `index.html` を出す。
    pub web_has_index: bool,
    /// 配信する CJK フォント（`fandhe-fonts` の資産）。解決できなければ `None`（既定フォントで続行）。
    pub font: Option<PathBuf>,
    /// `cargo fandhe gen --os web` 相当の manifest の中身。`fandhe-app.web` があるアプリだけ `Some`。
    pub web_manifest: Option<String>,
    /// wasm32 で到達した機能の `web.files`（成果物の直下での名前 → 写し元の絶対パス）。Web のときだけ調べる。
    /// 名前の衝突（機能どうし・アプリの `web/`）は `load_app` が止める。
    pub web_files: BTreeMap<String, PathBuf>,
    /// `fandhe-app.android.application-id`（Android のときだけ読む）。
    pub application_id: Option<String>,
    /// `fandhe-app.android.application-attributes`（Android のときだけ読む）。殻の `<application>` の属性を置き換える・足す。
    pub application_attributes: BTreeMap<String, String>,
    /// `cargo fandhe gen`（Android の分だけ）の出力。Android のときだけ作る。
    pub android_gen: Option<BTreeMap<String, String>>,
    /// `eject/android/shell/` に置いたファイル（置き場からの相対）。Android のときだけ読む。殻へ重ねる。
    pub shell_overlay: Vec<String>,
    /// `cargo fandhe gen`（対象 OS の分だけ）の出力。iOS・macOS のときだけ作る。
    pub apple_gen: Option<BTreeMap<String, String>>,
    /// `fandhe-app.<ios|macos>.bundle-id`（iOS・macOS のときだけ、対象 OS の分を読む）。iOS は `simctl launch` に渡す。
    pub bundle_id: Option<String>,
    /// iOS に到達した機能の拡張（iOS のときだけ読む）。`sources` は `.swift` のファイルへ展開済み（`ios::swift_files`）。
    pub ios_extensions: Vec<IosExtension>,
    /// `fandhe-app.ios.icon` の絶対パス（iOS のときだけ読む。1024x1024・透過なしの PNG であることを確かめ済み）。
    pub ios_icon: Option<PathBuf>,
    /// 利用者が release の profile で決めた [`RELEASE_DEFAULTS`] の鍵（iOS のときだけ読む。`user_release_keys`）。
    pub release_profile: BTreeSet<&'static str>,
    /// `AppxManifest.xml` の中身。`fandhe-app.windows` を書いたアプリを Windows 向けに build するときだけ作る。
    pub appx_manifest: Option<String>,
    /// `eject/windows/Assets/` に置いた画像の名前。`appx_manifest` を作るときだけ読み、仮の画像の代わりに入れる。
    pub windows_images: Vec<&'static str>,
}

/// 実行環境のスナップショット。判定を純粋にするため、実環境の観測は [`detect_env`] だけが行う。
#[derive(Clone, Debug)]
pub struct Env {
    /// ホストのデスクトップ OS。対応外は `None`。
    pub host: Option<Os>,
    /// PATH 上にあるコマンド名（`rustup`・`wasm-bindgen`・`wasm-opt`・`cargo-ndk`・`gradle`・`gradle.bat`・`java`・`adb`・`xcrun`・`makeappx`）。
    pub commands: BTreeSet<String>,
    /// `rustup target list --installed`。rustup が無い・取得できないときは `None`（検査を飛ばす）。
    pub installed_targets: Option<BTreeSet<String>>,
    /// `wasm-bindgen --version` の版。取得できなければ `None`。
    pub wasm_bindgen_version: Option<String>,
    /// Android の環境（Android のときだけ調べる）。
    pub android: android::AndroidEnv,
    /// iOS の環境（iOS のときだけ調べる）。
    pub ios: ios::IosEnv,
    /// 子プロセスとして起動する cargo（環境変数 `CARGO` か `cargo`）。値はエラー文に出さない。
    pub cargo: OsString,
}

/// 実行する 1 コマンド。`stage` は失敗時に利用者へ出す段の名前。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub stage: &'static str,
    pub program: OsString,
    pub args: Vec<String>,
    /// 子プロセスの環境変数の上書き（継承した環境に足す）。秘密値は入れない（継承のまま渡す）。
    pub env: Vec<(String, OsString)>,
}

/// 手順の 1 要素。実行器は上から順に処理する。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    Spawn(Step),
    /// `dir` を消して作り直す。`dir` が `within` の配下で、`within` から `dir` までに symlink が無いことを確かめてから消す。
    Reset {
        dir: PathBuf,
        within: PathBuf,
    },
    /// `cargo fandhe gen` の出力を `dir` へ書く（`native::write`。印のある `gen/` だけを置き換える）。
    /// `dir` は `within` の配下で、途中に symlink が無いことを確かめてから書く。
    Gen {
        dir: PathBuf,
        within: PathBuf,
        files: BTreeMap<String, String>,
    },
    /// ファイルを書く（親ディレクトリは作る）。`path` が `within` の配下で、`within` から `path` までに
    /// symlink が無いことを確かめてから書く（`Reset` と同じ検査）。
    Write {
        path: PathBuf,
        within: PathBuf,
        body: String,
    },
    /// `Write` のバイナリ版（cargo-fandhe に埋め込んだ画像）。
    WriteBytes {
        path: PathBuf,
        within: PathBuf,
        body: &'static [u8],
    },
    /// 前回の殻の重ね置きが書いたファイルを消す（`dir` の `.fandhe-overlay` に控えがある分だけ。Gradle の
    /// `build/`・`.gradle/` など他のものは消さない。控えの項目が通常ファイルでなければ飛ばし、空になった親ディレクトリは消す）。
    /// `within` の配下で symlink を通らないことを確かめてから消す。
    Prune {
        dir: PathBuf,
        within: PathBuf,
    },
    /// `files`（`from` からの相対）を `to` の同じ相対パスへ重ねて写し、写した一覧を `to` の `.fandhe-overlay` に控える。
    /// 同じパスは置き換える。`from` 側が symlink なら拒否し、写し先は `within` の配下で symlink を通らないことを確かめる。
    Overlay {
        from: PathBuf,
        to: PathBuf,
        within: PathBuf,
        files: Vec<String>,
    },
    /// ファイルを写す（親ディレクトリは作る）。`to` が `within` の配下で、途中に symlink が無いことを確かめてから写す。
    Copy {
        from: PathBuf,
        to: PathBuf,
        within: PathBuf,
    },
    /// ディレクトリを丸ごと写す。symlink は写さない。
    CopyDir {
        from: PathBuf,
        to: PathBuf,
    },
    /// 利用者への案内（標準出力）。
    Say(String),
    /// `dir` を 127.0.0.1 の空きポートで配る。URL を出し、プロセスが終わるまで戻らない。
    Serve {
        dir: PathBuf,
    },
    /// 署名 ID・プロファイルのパス・端末の識別子を扱う手順（中身は `Spawn` か `Copy`）。
    /// 失敗理由に入力（コマンド行・写し元）を含めず、子の出力は捕まえて捨てる（`sealed`）。
    Sealed(Box<Op>),
    /// 秘密・識別情報を引数に取るコマンド。手順には変数名だけを持ち、実行器が `from_env`（フラグ → 環境変数の名前）の値を
    /// 環境変数から読んで `step` の引数の後ろへ足す（シェルを通さない）。出力は [`Op::Sealed`] と同じく捕まえて捨てる。
    EnvArgs {
        step: Step,
        from_env: Vec<(&'static str, &'static str)>,
    },
}

/// 対象 OS を決める。省略はホストのデスクトップ OS。決める場所はここだけ（`run_cli` と `prepare` が使う）。
fn resolve_os(opts: &Options, host: Option<Os>) -> Result<Os, Vec<String>> {
    opts.os.or(host).ok_or_else(|| {
        vec!["ホスト OS がデスクトップ（macos・windows・linux）ではありません。--os を指定してください".to_string()]
    })
}

/// 対象 OS を決め、アプリを読む前に分かる不足で止める（`run_cli` が `load_app` の前に、`prepare` も同じく呼ぶ）。
/// `--device`（iOS の実機）は `--os ios` で、`--version-code` は `--os android` でだけ使える。`--os ios` は macOS でだけ組める。
/// デスクトップ OS はホストと同じときだけ（macOS も gen を走らせるため、ここで止める）。
/// `load_app` は gen を走らせるため、これより後に判定すると gen のエラーが先に出て原因が分からなくなる。
pub fn check_os(opts: &Options, host: Option<Os>) -> Result<Os, Vec<String>> {
    let os = resolve_os(opts, host)?;
    if opts.version_code.is_some() && os != Os::Android {
        return Err(vec![
            "--version-code は --os android でだけ使えます（殻の versionCode）".into(),
        ]);
    }
    match (os, opts.device) {
        (Os::Ios, _) if host != Some(Os::Macos) => Err(vec![format!(
            "--os ios は macOS でだけビルドできます（ホスト: {}）",
            host.map_or("対応外", Os::name)
        )]),
        (Os::Ios, _) => Ok(os),
        (_, true) => Err(vec!["--device は --os ios でだけ使えます（iOS の実機）".into()]),
        (Os::Macos | Os::Windows | Os::Linux, false) if host != Some(os) => Err(vec![format!(
            "--os {} はホスト（{}）と違うため、クロスビルドの実行はできません。{} 上で実行してください",
            os.name(),
            host.map_or("対応外", Os::name),
            os.name()
        )]),
        _ => Ok(os),
    }
}

/// 成果物の置き場 `<target_dir>/fandhe/<package 名>/<os>/`。
fn out_dir(app: &App, os: Os) -> PathBuf {
    app.target_dir
        .join("fandhe")
        .join(&app.name)
        .join(os.name())
}

/// 前提を全件検査し、問題がなければ手順を返す。問題は 1 件 1 行「何が無いか。直し方」。
pub fn prepare(app: &App, opts: &Options, env: &Env) -> Result<Vec<Op>, Vec<String>> {
    let os = check_os(opts, env.host)?;
    match os {
        Os::Web => web::prepare(app, opts, env, &out_dir(app, os)),
        Os::Android => android::prepare(app, opts, env, &out_dir(app, os)),
        Os::Ios => ios::prepare(app, opts, env, &out_dir(app, os)),
        Os::Macos => macos::prepare(app, opts, env, &out_dir(app, os)),
        Os::Windows => match &app.appx_manifest {
            Some(m) => windows::prepare(app, opts, env, &out_dir(app, os), m),
            None => desktop_prepare(app, opts, env),
        },
        Os::Linux => desktop_prepare(app, opts, env),
    }
}

/// Windows（パッケージ ID を宣言した build を除く）・Linux は cargo へ委譲する（ホストとの一致は `check_os` が見る）。
fn desktop_prepare(app: &App, opts: &Options, env: &Env) -> Result<Vec<Op>, Vec<String>> {
    if app.bins.is_empty() {
        return Err(vec![
            "実行体（bin）がありません。src/main.rs か `[[bin]]` を足してください".to_string(),
        ]);
    }
    Ok(vec![Op::Spawn(cargo_step(app, opts, env, &[]))])
}

/// `cargo <build|run> [extra] [--release] --manifest-path <app>`。
fn cargo_step(app: &App, opts: &Options, env: &Env, extra: &[&str]) -> Step {
    let sub = match opts.action {
        Action::Run => "run",
        Action::Build => "build",
    };
    let mut args = vec![sub.to_string()];
    args.extend(extra.iter().map(|s| s.to_string()));
    if opts.release {
        args.push("--release".into());
    }
    args.push("--manifest-path".into());
    args.push(app.manifest.display().to_string());
    Step {
        stage: "cargo",
        program: env.cargo.clone(),
        args,
        env: Vec::new(),
    }
}

/// 利用者が release の profile で決めた [`RELEASE_DEFAULTS`] の鍵。cargo が profile を読む所を見る:
/// ワークスペースの root の `Cargo.toml`（ほかの member の profile は cargo が読まない）、カレントから上の
/// `.cargo/config.toml`・`config`、`$CARGO_HOME`（無ければ `~/.cargo`）の同じ名前、`CARGO_PROFILE_RELEASE_*`。
fn user_release_keys(workspace_root: &Path) -> BTreeSet<&'static str> {
    let cwd = std::env::current_dir().ok();
    let home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".cargo")));
    let dirs = cwd
        .iter()
        .flat_map(|d| d.ancestors().map(|a| a.join(".cargo")))
        .chain(home);
    let files = std::iter::once(workspace_root.join("Cargo.toml"))
        .chain(dirs.flat_map(|d| [d.join("config.toml"), d.join("config")]));
    let mut keys: BTreeSet<_> = files
        .filter_map(|f| std::fs::read_to_string(f).ok())
        .flat_map(|b| ios::release_profile_keys(&b))
        .collect();
    keys.extend(
        RELEASE_DEFAULTS
            .iter()
            .filter(|(_, var, _)| std::env::var_os(var).is_some())
            .map(|(k, ..)| *k),
    );
    keys
}

/// `cargo metadata` からアプリの情報を作る。Web は wasm32 向けに依存を解決し、`web/`・フォント・manifest も調べる。
pub fn load_app(opts: &Options, os: Os) -> Result<App, Vec<String>> {
    let meta = run_metadata(opts.manifest.as_deref(), os.triple(opts.device))?;
    let (dir, cfg, pkg) = app_root(&meta)?;
    let info = AppInfo::from_package(&pkg, dir.clone(), dir.join("gen"));
    let manifest = pkg["manifest_path"]
        .as_str()
        .map(PathBuf::from)
        .ok_or_else(|| vec!["manifest_path を読めません".to_string()])?;
    let target_dir = meta["target_directory"]
        .as_str()
        .map(PathBuf::from)
        .ok_or_else(|| vec!["target_directory を読めません".to_string()])?;
    let package = |name: &str| {
        meta["packages"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|p| p["name"].as_str() == Some(name))
    };
    let appx_manifest = match (os, opts.action) {
        (Os::Windows, Action::Build) => windows_manifest(
            opts.manifest.as_deref(),
            &cfg,
            &info,
            windows::host_target().0,
        )?,
        _ => None,
    };
    let mut app = App {
        name: info.name,
        version: info.version,
        version_code: None,
        manifest,
        dir,
        target_dir,
        bins: info.bins,
        cdylib: info.cdylib,
        wasm_bindgen: None,
        web_dir: None,
        web_has_index: false,
        font: None,
        web_manifest: None,
        web_files: BTreeMap::new(),
        application_id: None,
        application_attributes: BTreeMap::new(),
        android_gen: None,
        shell_overlay: Vec::new(),
        apple_gen: None,
        bundle_id: None,
        ios_extensions: Vec::new(),
        ios_icon: None,
        release_profile: BTreeSet::new(),
        appx_manifest,
        windows_images: Vec::new(),
    };
    match os {
        Os::Web => {
            app.wasm_bindgen =
                package("wasm-bindgen").and_then(|p| p["version"].as_str().map(String::from));
            // `fandhe-fonts` は描画層の wasm32 以外の依存なので、wasm32 に絞った解決には現れない。
            // 資産の置き場だけを知りたいため、絞らない解決から探す。
            let all = run_metadata(opts.manifest.as_deref(), None)?;
            app.font = all["packages"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|p| p["name"].as_str() == Some("fandhe-fonts"))
                .and_then(|p| p["manifest_path"].as_str())
                .and_then(|m| Path::new(m).parent())
                .map(|d| d.join("assets/NotoSansJP-Regular.otf"))
                .filter(|f| f.is_file());
            // symlink の web/ は読み取り元の外を指しうるため、無いものとして扱う（`copy_dir` も入口で拒否する）。
            app.web_dir = Some(app.dir.join("web")).filter(|d| is_real_dir(d));
            // symlink の index.html は `copy_dir` が写さないため、無いものとして既定ページへ倒す。
            // 採らなかった web/（symlink）の中は見ない（親の symlink を辿って true にしない）。
            app.web_has_index = app.web_dir.as_deref().is_some_and(|d| {
                std::fs::symlink_metadata(d.join("index.html")).is_ok_and(|m| m.is_file())
            });
            let reach = reachable(&meta);
            let found: Vec<Found> = collect(&meta)?
                .into_iter()
                .filter(|f| reach.contains(&f.pkg_id))
                .collect();
            // フォントと web.files の衝突はまとめて挙げる。
            let mut problems: Vec<String> = app
                .font
                .as_ref()
                .and(app.web_dir.as_deref())
                .and_then(web::font_collision)
                .into_iter()
                .collect();
            match web::collect_files(&found, app.web_dir.as_deref()) {
                Ok(files) => app.web_files = files,
                Err(e) => problems.extend(e),
            }
            if !problems.is_empty() {
                return Err(problems);
            }
            // `fandhe-app.web` がテーブル以外ならここで gen と同じエラーで止まる（基礎 manifest の読み込みも同じ関数）。
            if !cfg["web"].is_null() {
                app.web_manifest = generate_web(opts.manifest.as_deref())?
                    .files
                    .remove(WEB_MANIFEST_PATH);
            }
        }
        Os::Android => {
            // gen の出力はアプリの `gen/` ではなく成果物の置き場へ出す（アプリの iOS・macOS の生成物を消さない）。
            let gen_dir = out_dir(&app, Os::Android).join("gen");
            let (g, shell) = generate_android(opts.manifest.as_deref(), gen_dir)?;
            for n in g.notes.iter().filter(|n| n.starts_with(EJECT_NOTE)) {
                eprintln!("{n}");
            }
            app.shell_overlay = shell_overlay(&app.dir)?;
            if !app.shell_overlay.is_empty() {
                eprintln!(
                    "{EJECT_NOTE}android/shell（{} ファイル）",
                    app.shell_overlay.len()
                );
            }
            app.android_gen = Some(g.files);
            app.application_id = shell.application_id;
            app.version_code = shell.android_version_code;
            app.application_attributes = shell.application_attributes;
        }
        Os::Ios => {
            // Android と同じく、gen の出力はアプリの `gen/` ではなく成果物の置き場へ出す。
            let gen_dir = out_dir(&app, Os::Ios).join("gen");
            let (g, shell) = generate_ios(
                opts.manifest.as_deref(),
                gen_dir,
                ios::triple_for(opts.device),
            )?;
            for n in g.notes.iter().filter(|n| n.starts_with(EJECT_NOTE)) {
                eprintln!("{n}");
            }
            app.apple_gen = Some(g.files);
            app.bundle_id = shell.ios_bundle_id;
            app.release_profile = meta["workspace_root"]
                .as_str()
                .map(|r| user_release_keys(Path::new(r)))
                .unwrap_or_default();
            app.ios_extensions = shell
                .ios_extensions
                .into_iter()
                .map(|mut e| {
                    e.sources = ios::swift_files(&e.sources).map_err(|err| {
                        vec![format!("拡張 {} のソースを読めません: {err}", e.name)]
                    })?;
                    Ok(e)
                })
                .collect::<Result<_, Vec<String>>>()?;
            app.ios_icon = shell
                .ios_icon
                .map(|rel| ios::icon_path(&app.dir, &rel))
                .transpose()?;
        }
        Os::Macos => {
            // iOS と同じく、gen の出力はアプリの `gen/` ではなく成果物の置き場へ出す。
            // 依存はビルド（`cargo build --target`）と同じホストの triple で解く。
            let (g, shell) = generate_macos(
                opts.manifest.as_deref(),
                out_dir(&app, os).join("gen"),
                macos::host_triple(),
            )?;
            for n in g.notes.iter().filter(|n| n.starts_with(EJECT_NOTE)) {
                eprintln!("{n}");
            }
            app.apple_gen = Some(g.files);
            app.bundle_id = shell.macos_bundle_id;
        }
        Os::Windows if app.appx_manifest.is_some() => {
            app.windows_images = windows::images(&app.dir)?;
            for name in &app.windows_images {
                eprintln!("{EJECT_NOTE}windows/Assets/{name}");
            }
        }
        Os::Windows | Os::Linux => {}
    }
    Ok(app)
}

/// `wasm-bindgen --version` の出力（`wasm-bindgen 0.2.126`）から版を取り出す。
pub fn parse_wasm_bindgen_version(out: &str) -> Option<String> {
    let mut w = out.split_whitespace();
    (w.next()? == "wasm-bindgen").then(|| w.next().map(String::from))?
}

/// 実環境を観測して [`Env`] にする。rustup の target は Web・Android・iOS だけ、wasm-bindgen の版は Web だけ調べる。
/// `device` は `--device`（iOS の実機。署名の環境変数・iOS 実機の SDK・接続中の実機を調べる）。
pub fn detect_env(os: Os, action: Action, device: bool) -> Env {
    let commands: BTreeSet<String> = [
        "rustup",
        "wasm-bindgen",
        "wasm-opt",
        "cargo-ndk",
        "gradle",
        "gradle.bat",
        "java",
        "adb",
        "xcrun",
        "makeappx",
    ]
    .into_iter()
    .filter(|c| on_path(c))
    .map(String::from)
    .collect();
    let rust_targets = match os {
        Os::Web | Os::Android | Os::Ios => true,
        Os::Macos | Os::Windows | Os::Linux => false,
    };
    let web = os == Os::Web;
    let android = match os {
        Os::Android => android::detect(&commands, action),
        _ => android::AndroidEnv::default(),
    };
    let ios = match os {
        Os::Ios => ios::detect(&commands, action, device),
        _ => ios::IosEnv::default(),
    };
    let installed_targets = (rust_targets && commands.contains("rustup"))
        .then(|| output_of("rustup", &["target", "list", "--installed"]))
        .flatten()
        .map(|t| t.lines().map(|l| l.trim().to_string()).collect());
    let wasm_bindgen_version = (web && commands.contains("wasm-bindgen"))
        .then(|| output_of("wasm-bindgen", &["--version"]))
        .flatten()
        .and_then(|t| parse_wasm_bindgen_version(&t));
    Env {
        host: Os::host(),
        commands,
        installed_targets,
        wasm_bindgen_version,
        android,
        ios,
        cargo: std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()),
    }
}

fn on_path(cmd: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths)
        .any(|d| d.join(cmd).is_file() || d.join(format!("{cmd}.exe")).is_file())
}

fn output_of(cmd: &str, args: &[&str]) -> Option<String> {
    let o = Command::new(cmd).args(args).output().ok()?;
    o.status
        .success()
        .then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}

/// 手順を順に実行する。子プロセスの出力はそのまま流し（[`Op::Sealed`] は捕まえて捨てる）、失敗した段を 1 行のエラーで返す。
/// 段の名前しか出さない（コマンド行・環境変数の値は出さない）。
pub fn execute(ops: &[Op]) -> Result<(), String> {
    for op in ops {
        match op {
            Op::Say(m) => println!("{m}"),
            Op::Gen { dir, within, files } => {
                check_within(dir, within)?;
                crate::native::write(dir, files)?;
            }
            Op::Reset { dir, within } => reset_dir(dir, within)?,
            Op::Write { path, within, body } => write_file(path, within, body.as_bytes())?,
            Op::WriteBytes { path, within, body } => write_file(path, within, body)?,
            Op::Prune { dir, within } => prune_overlay(dir, within)?,
            Op::Overlay {
                from,
                to,
                within,
                files,
            } => overlay(from, to, within, files)?,
            Op::Copy { from, to, within } => {
                check_within(to, within)?;
                make_parent(to)?;
                std::fs::copy(from, to).map_err(|e| {
                    format!("{} を {} へ写せません: {e}", from.display(), to.display())
                })?;
            }
            Op::CopyDir { from, to } => copy_dir(from, to)?,
            Op::Serve { dir } => serve::serve(dir)?,
            Op::Spawn(s) => {
                let status = command(s)
                    .status()
                    .map_err(|e| format!("{} の段を起動できません: {e}", s.stage))?;
                finished(s.stage, status)?;
            }
            Op::Sealed(op) => sealed(op)?,
            Op::EnvArgs { step, from_env } => {
                let mut s = step.clone();
                for (flag, var) in from_env {
                    let v = std::env::var(var)
                        .ok()
                        .filter(|v| !v.is_empty())
                        .ok_or_else(|| {
                            format!("{var} がありません。{} の段の前で止めました", step.stage)
                        })?;
                    s.args.extend([flag.to_string(), v]);
                }
                sealed(&Op::Spawn(s))?;
            }
        }
    }
    Ok(())
}

fn write_file(path: &Path, within: &Path, body: &[u8]) -> Result<(), String> {
    check_within(path, within)?;
    make_parent(path)?;
    std::fs::write(path, body).map_err(|e| format!("{} を書けません: {e}", path.display()))
}

fn command(s: &Step) -> Command {
    let mut c = Command::new(&s.program);
    c.args(&s.args).envs(s.env.iter().map(|(k, v)| (k, v)));
    c
}

/// 段の終了状態だけをエラーにする。
fn finished(stage: &str, status: std::process::ExitStatus) -> Result<(), String> {
    if status.success() {
        return Ok(());
    }
    let code = status.code().map_or("シグナルで終了".to_string(), |c| {
        format!("終了コード {c}")
    });
    Err(format!("{stage} の段が失敗しました（{code}）"))
}

/// [`Op::Sealed`] の実行。子の出力（devicectl は端末の名前・識別子を、codesign は署名 ID を、Play への送信はパッケージ名を出しうる）は捕まえて捨て、
/// 段の名前と終了状態だけを返す。写すときは写し元（プロファイルのパス）を失敗理由に含めない（security.md）。
fn sealed(op: &Op) -> Result<(), String> {
    match op {
        Op::Spawn(s) => {
            let o = command(s)
                .output()
                .map_err(|e| format!("{} の段を起動できません（{}）", s.stage, e.kind()))?;
            finished(s.stage, o.status).map_err(|e| {
                format!("{e}。出力は署名 ID・端末の識別子・パッケージ名などを含みうるため出していません。同じコマンドを手で実行して確かめてください")
            })
        }
        Op::Copy { from, to, within } => {
            check_within(to, within)?;
            make_parent(to)?;
            std::fs::copy(from, to)
                .map(drop)
                .map_err(|e| format!("{} へ写せません（{}）", to.display(), e.kind()))
        }
        // 封をする手順は Spawn・Copy だけ。それ以外を黙って汎用の経路へ流さない。
        _ => Err("封をした手順は Spawn か Copy だけです".into()),
    }
}

/// 重ね置きが書いたファイルの控え（`to` の直下。`.` 始まりなので重ね置きの対象にならない）。
const OVERLAY_RECORD: &str = ".fandhe-overlay";

/// 控えにあるファイルを消し、控えも消す。控えが無ければ何もしない。壊れた控え・`..` を含む項目では何も消さずに止まる。
/// 控えの項目が通常ファイルでなければ（ディレクトリ等）飛ばす。項目の親ディレクトリは、空なら `dir` の手前まで消す。
fn prune_overlay(dir: &Path, within: &Path) -> Result<(), String> {
    let record = dir.join(OVERLAY_RECORD);
    check_within(&record, within)?;
    let body = match std::fs::read_to_string(&record) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("{} を読めません: {e}", record.display())),
    };
    let broken = || {
        format!(
            "{} が壊れています。消してから実行し直してください",
            record.display()
        )
    };
    let files: Vec<String> = serde_json::from_str(&body).map_err(|_| broken())?;
    let targets: Vec<PathBuf> = files.iter().map(|rel| dir.join(rel)).collect();
    // 1 件でも範囲外なら、何も消す前に止める（check_within は `..`・絶対パス・symlink を拒否する）。
    for t in &targets {
        // 字句上の範囲外（`..`・絶対パス）だけが「壊れた控え」。symlink や I/O の失敗は check_within の文言のまま返す。
        let rel = t.strip_prefix(dir).ok().filter(|r| {
            r.components().next().is_some()
                && r.components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)))
        });
        if rel.is_none() {
            return Err(broken());
        }
        check_within(t, within)?;
    }
    for t in targets {
        // 重ね置きが書くのは通常ファイルだけ。ディレクトリ等に変わっていれば（写し先が既存のディレクトリで写せなかった等）
        // 自分の書いたものではないので消さない（消そうとして毎回失敗し、控えが永久に残るのを防ぐ）。
        match std::fs::symlink_metadata(&t) {
            Ok(m) if m.is_file() => std::fs::remove_file(&t)
                .map_err(|e| format!("{} を消せません: {e}", t.display()))?,
            Ok(_) => continue,
            // 元から無い（写す途中で失敗した・途中の要素が通常ファイル）。親の空ディレクトリは残りうるので下へ落とす。
            Err(e) if is_absent(&e) => {}
            Err(e) => return Err(format!("{} を調べられません: {e}", t.display())),
        }
        // 空になった親ディレクトリを `dir` の手前まで消す（入力が `extra/a.txt` から通常ファイル `extra` に変わっても
        // 写せるように）。空でなければ（殻のファイル・Gradle の出力がある）そこで止める。
        let mut parent = t.parent();
        while let Some(p) = parent.filter(|p| *p != dir) {
            if std::fs::remove_dir(p).is_err() {
                break;
            }
            parent = p.parent();
        }
    }
    // 控えに自身の名前があると、上の削除で既に消えている。
    match std::fs::remove_file(&record) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{} を消せません: {e}", record.display())),
    }
}

/// 殻の重ね置き。控えを先に書き（途中で失敗しても次回の `prune_overlay` が拾えるように）、そのあと 1 件ずつ写す。
fn overlay(from: &Path, to: &Path, within: &Path, files: &[String]) -> Result<(), String> {
    let record = to.join(OVERLAY_RECORD);
    check_within(&record, within)?;
    make_parent(&record)?;
    let list = serde_json::to_string(files).map_err(|e| e.to_string())?;
    std::fs::write(&record, list).map_err(|e| format!("{} を書けません: {e}", record.display()))?;
    for rel in files {
        let (src, dest) = (from.join(rel), to.join(rel));
        check_within(&src, from)?;
        check_within(&dest, within)?;
        check_within(&dest, to)?;
        if !std::fs::symlink_metadata(&src).is_ok_and(|m| m.is_file()) {
            return Err(format!(
                "{} は通常ファイルではないため写しません",
                src.display()
            ));
        }
        make_parent(&dest)?;
        std::fs::copy(&src, &dest)
            .map_err(|e| format!("{} を {} へ写せません: {e}", src.display(), dest.display()))?;
    }
    Ok(())
}

/// `dir` を消して作り直す。消す前に、`within` の配下であること・`within` から `dir` までに symlink が無いことを確かめる。
fn reset_dir(dir: &Path, within: &Path) -> Result<(), String> {
    check_within(dir, within)?;
    match std::fs::remove_dir_all(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{} を消せません: {e}", dir.display())),
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("{} を作れません: {e}", dir.display()))
}

/// `path` が `within` の配下であること・`within` から `path` までに symlink が無いことを確かめる
/// （消す・書く前の検査。`path` 自身が symlink でも拒否する。存在しない部分は問題にしない）。
pub(crate) fn check_within(path: &Path, within: &Path) -> Result<(), String> {
    let rel = path
        .strip_prefix(within)
        .ok()
        // 空（`within` 自身）と、`..` などの字句上だけ配下に見える形（`within/../x`）は拒否する。
        .filter(|r| {
            r.components().next().is_some()
                && r.components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)))
        })
        .ok_or_else(|| {
            format!(
                "{} は {} の配下ではないため操作しません",
                path.display(),
                within.display()
            )
        })?;
    let mut cur = within.to_path_buf();
    for c in rel.components() {
        cur.push(c);
        match std::fs::symlink_metadata(&cur) {
            Ok(md) if md.file_type().is_symlink() => {
                return Err(format!("{} は symlink のため操作しません", cur.display()))
            }
            Ok(_) => {}
            Err(e) if is_absent(&e) => break,
            Err(e) => return Err(format!("{} を調べられません: {e}", cur.display())),
        }
    }
    Ok(())
}

/// パスが存在しないことを表すエラーか。途中の要素が通常ファイルのとき unix は `NotFound` ではなく `NotADirectory` を返す
/// （直前の要素は symlink でないと確かめ済みなので、ここから先は存在しない扱いでよい）。
fn is_absent(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
    )
}

/// symlink でない実体のディレクトリか（`is_dir` はリンク先を辿るため使わない）。
fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

/// `from` 配下を `to` へ写す。`from` 自身と配下の symlink は辿らない（読み取り元の外を成果物に取り込まない）。
fn copy_dir(from: &Path, to: &Path) -> Result<(), String> {
    if !is_real_dir(from) {
        return Err(format!(
            "{} は symlink でないディレクトリではないため写しません",
            from.display()
        ));
    }
    std::fs::create_dir_all(to).map_err(|e| format!("{} を作れません: {e}", to.display()))?;
    let rd =
        std::fs::read_dir(from).map_err(|e| format!("{} を読めません: {e}", from.display()))?;
    for ent in rd {
        let ent = ent.map_err(|e| format!("{} を列挙できません: {e}", from.display()))?;
        let ty = ent
            .file_type()
            .map_err(|e| format!("{} を調べられません: {e}", ent.path().display()))?;
        let dest = to.join(ent.file_name());
        if ty.is_symlink() {
            continue;
        } else if ty.is_dir() {
            copy_dir(&ent.path(), &dest)?;
        } else if ty.is_file() {
            std::fs::copy(ent.path(), &dest).map_err(|e| {
                format!(
                    "{} を {} へ写せません: {e}",
                    ent.path().display(),
                    dest.display()
                )
            })?;
        }
    }
    Ok(())
}

fn make_parent(path: &Path) -> Result<(), String> {
    match path.parent() {
        Some(d) => {
            std::fs::create_dir_all(d).map_err(|e| format!("{} を作れません: {e}", d.display()))
        }
        None => Ok(()),
    }
}

/// `cargo fandhe run|build` の本体。問題は 1 件ずつの文字列で返す。
pub fn run_cli(opts: &Options) -> Result<(), Vec<String>> {
    let os = check_os(opts, Os::host())?;
    let env = detect_env(os, opts.action, opts.device);
    let app = load_app(opts, os)?;
    let ops = prepare(&app, opts, &env)?;
    execute(&ops).map_err(|e| vec![e])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_wasm_bindgen_version_output() {
        assert_eq!(
            parse_wasm_bindgen_version("wasm-bindgen 0.2.126\n").as_deref(),
            Some("0.2.126")
        );
        assert_eq!(
            parse_wasm_bindgen_version("wasm-bindgen 0.2.128 (abc123)").as_deref(),
            Some("0.2.128")
        );
        for bad in ["", "wasm-bindgen", "wasm-opt 1.2.3", "0.2.126"] {
            assert_eq!(parse_wasm_bindgen_version(bad), None, "{bad:?}");
        }
    }

    /// 封をした段は、子の出力（端末の識別子を含みうる）を親へ流さず、失敗理由にも混ぜない。
    /// 親の標準出力は試験の中から見えないため、試験の実行体を子として起動し直し（`sealed_child`）、その出力を見る。
    #[cfg(unix)]
    #[test]
    fn sealed_spawn_keeps_the_childs_output_and_reports_only_the_status() {
        let o = Command::new(std::env::current_exe().expect("試験の実行体"))
            .args([
                "--exact",
                "run::tests::sealed_child",
                "--ignored",
                "--nocapture",
            ])
            .env("FANDHE_SEALED_CHILD", "1")
            .output()
            .expect("起動できる");
        let (out, err) = (
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr),
        );
        assert!(o.status.success(), "{out}{err}");
        assert!(out.contains("1 passed"), "{out}");
        assert!(
            !out.contains("FAKE-ID") && !err.contains("FAKE-ID"),
            "{out}{err}"
        );
    }

    /// `sealed_spawn_keeps_the_childs_output_and_reports_only_the_status` から子として起動される。
    #[cfg(unix)]
    #[test]
    #[ignore = "親の試験から起動する"]
    fn sealed_child() {
        if std::env::var_os("FANDHE_SEALED_CHILD").is_none() {
            return;
        }
        let step = |script: &str| {
            Op::Sealed(Box::new(Op::Spawn(Step {
                stage: "devicectl-install",
                program: "sh".into(),
                args: vec!["-c".into(), script.into()],
                env: Vec::new(),
            })))
        };
        let e = execute(&[step("echo FAKE-ID; echo FAKE-ID >&2; exit 3")]).expect_err("失敗する");
        assert!(
            e.starts_with("devicectl-install の段が失敗しました（終了コード 3）。")
                && !e.contains("FAKE-ID"),
            "{e}"
        );
        execute(&[step("echo FAKE-ID; echo FAKE-ID >&2")]).expect("通る");
    }
}
