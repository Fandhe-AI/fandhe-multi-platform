//! `cargo fandhe submit`: 利用者のアプリをストアの内部テストへ送る（REQ-21 / TASK-21.6）。
//!
//! Android は `build --os android --release` の殻に Gradle Play Publisher を足し、`:app:publishReleaseBundle` で
//! Play の内部テストへ送る（`android.rs` の `PLAY_BLOCK`。鍵は `FANDHE_ANDROID_PLAY_CREDENTIALS` のパス）。
//! iOS は `build --os ios --device --release` と同じ手順で App Store 用のプロファイルで署名した `.app` を作り、
//! `Payload/` の `.ipa` に包んで `xcrun altool --upload-package` で TestFlight へ送る。
//! altool の形は Xcode 27.1（altool 27.0.5）の `--help` で確かめた: 例は `--upload-package <ipa> --api-key --api-issuer` で、
//! `--upload-app` は UDP 転送の節にだけ残る。秘密鍵は `--p8-file-path` で渡す。
//! 秘密・識別情報は手順（[`Op`]）に値を持たせない。altool の値は実行器が環境変数から読んで引数へ直接渡し（[`Op::EnvArgs`]）、
//! 出力は捕まえて捨てる。`--dry-run` は前提検査まで行い、手順を変数名のまま出して何も実行しない。
//! 設計は `docs/architecture/run-build-cli.md` の「`cargo fandhe submit`」。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::ios::scan_top;
use super::ios_device::extension_profile_var;
use super::{
    check_os, detect_env, execute, load_app, out_dir, prepare as build_prepare, Action, App, Env,
    Op, Options, Os, Step,
};

/// App Store Connect の API キーの ID。
pub const ASC_KEY_ID: &str = "FANDHE_IOS_ASC_KEY_ID";
/// App Store Connect の API キーの Issuer ID。
pub const ASC_ISSUER_ID: &str = "FANDHE_IOS_ASC_ISSUER_ID";
/// API キーの秘密鍵（`.p8`）のパス。
pub const ASC_KEY_FILE: &str = "FANDHE_IOS_ASC_KEY_FILE";

/// `submit` のオプション。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubmitOptions {
    /// 送り先の OS（iOS か Android）。
    pub os: Os,
    /// `--manifest-path`。省略はカレントのパッケージ。
    pub manifest: Option<PathBuf>,
    /// `--dry-run`。前提検査と手順の表示だけ。
    pub dry_run: bool,
}

impl SubmitOptions {
    /// 提出物を作る `build` のオプション（iOS は実機向けの release）。
    pub fn build_options(&self) -> Options {
        Options {
            action: Action::Build,
            os: Some(self.os),
            release: true,
            manifest: self.manifest.clone(),
            device: self.os == Os::Ios,
            publish: self.os == Os::Android,
            // submit は Play の最大 + 1 で足りるため受け取らない（`fandhe-app.android.version-code` は効く）。
            version_code: None,
        }
    }
}

/// `args` は `submit` から始まる引数列。`--os` は必須。解釈できなければ `None`（使い方を出す側が終了コード 2 にする）。
pub fn parse_submit_args(args: &[&str]) -> Option<SubmitOptions> {
    let (&"submit", rest) = args.split_first()? else {
        return None;
    };
    let (mut os, mut manifest, mut dry_run) = (None, None, false);
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        match *a {
            "--dry-run" if !dry_run => dry_run = true,
            "--os" if os.is_none() => match *it.next()? {
                "ios" => os = Some(Os::Ios),
                "android" => os = Some(Os::Android),
                _ => return None,
            },
            "--manifest-path" if manifest.is_none() => {
                let v = it.next()?;
                if v.starts_with('-') {
                    return None;
                }
                manifest = Some(PathBuf::from(v));
            }
            _ => return None,
        }
    }
    Some(SubmitOptions {
        os: os?,
        manifest,
        dry_run,
    })
}

/// 送るための環境のスナップショット。値は持たない（非空か・ファイルがあるかだけ）。
#[derive(Clone, Debug, Default)]
pub struct SubmitEnv {
    /// 非空で設定された環境変数の名前。
    pub set: BTreeSet<&'static str>,
    /// [`ASC_KEY_FILE`] が通常ファイルを指すか。
    pub key_file: bool,
}

/// 環境変数を観測する。
pub fn detect_submit_env() -> SubmitEnv {
    // 実行器（`Op::EnvArgs`）と同じく UTF-8 の値だけを設定済みとみなす。
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    SubmitEnv {
        set: [ASC_KEY_ID, ASC_ISSUER_ID, ASC_KEY_FILE]
            .into_iter()
            .filter(|k| var(k).is_some())
            .collect(),
        key_file: var(ASC_KEY_FILE).is_some_and(|p| Path::new(&p).is_file()),
    }
}

/// 端末を限ったプロファイル（開発用・Ad Hoc・Enterprise）か。
/// 最上位の dict に `ProvisionedDevices` があるか、`ProvisionsAllDevices` が `<true/>` なら真。
/// App Store 用は端末の一覧を持たない。
fn limited_to_devices(profile: &str) -> bool {
    scan_top(profile)
        .entries
        .into_iter()
        .any(|e| match e.key.as_str() {
            "ProvisionedDevices" => true,
            "ProvisionsAllDevices" => e.span.is_some_and(|s| profile[s].starts_with("<true")),
            _ => false,
        })
}

/// 前提を全件検査し、提出物を作って送る手順を返す。不足は `build` の分のあとに送る分を足して返す。
pub fn prepare(
    app: &App,
    s: &SubmitOptions,
    env: &Env,
    senv: &SubmitEnv,
) -> Result<Vec<Op>, Vec<String>> {
    let built = build_prepare(app, &s.build_options(), env);
    let mut problems = built.as_ref().err().cloned().unwrap_or_default();
    if s.os == Os::Ios {
        ios_problems(app, env, senv, &mut problems);
    }
    let mut ops = match built {
        Ok(ops) if problems.is_empty() => ops,
        _ => return Err(problems),
    };
    match s.os {
        Os::Ios => ops.extend(ios_upload(app)),
        // 送る段は build の手順の中（`android.rs` の publish）。
        Os::Android => ops.push(Op::Say(
            "送りました。Play Console の内部テストで処理が終わるのを待ってください".into(),
        )),
        _ => {
            return Err(vec![
                "cargo fandhe submit が送れるのは ios と android だけです".into(),
            ])
        }
    }
    Ok(ops)
}

/// iOS で送るための前提（配布用の署名・App Store 用のプロファイル・アイコン・API キー）。
fn ios_problems(app: &App, env: &Env, senv: &SubmitEnv, problems: &mut Vec<String>) {
    let signing = &env.ios.signing;
    // 当たらない・2 つ以上に当たるときは build の検査が止める。
    if signing.identity_matches == 1 && !signing.distribution {
        problems.push("FANDHE_IOS_CODESIGN_IDENTITY が配布用の署名 ID ではありません。提出には Apple Distribution の署名 ID を設定してください（値は出しません）".into());
    }
    if signing
        .profile_plist
        .as_deref()
        .is_some_and(limited_to_devices)
    {
        problems.push("FANDHE_IOS_PROVISIONING_PROFILE が端末を限ったプロファイル（開発用・Ad Hoc・Enterprise）です。提出には App Store 用のプロファイルと、FANDHE_IOS_CODESIGN_IDENTITY に Apple Distribution の署名 ID を設定してください（値は出しません）".into());
    }
    // 拡張のプロファイルの欠け・読めないは build の検査が止める。
    for e in &app.ios_extensions {
        let var = extension_profile_var(&e.bundle_suffix);
        let limited = signing
            .extension_profiles
            .get(&var)
            .and_then(|p| p.plist.as_deref())
            .is_some_and(limited_to_devices);
        if limited {
            problems.push(format!("{var} が端末を限ったプロファイル（開発用・Ad Hoc・Enterprise）です。提出には拡張 {} の App Store 用のプロファイルを設定してください（値は出しません）", e.name));
        }
    }
    // run・build は未宣言でも続ける（`ios.rs` の `NO_ICON`）。アイコンの無い ipa はストアの検証で落ちるため、ここで止める。
    if app.ios_icon.is_none() {
        problems.push("fandhe-app.ios.icon がありません。提出にはアプリアイコンが要ります。`[package.metadata.fandhe-app.ios]` に `icon = \"<1024x1024・透過なしの PNG>\"` を書いてください".into());
    }
    for (k, what) in [
        (ASC_KEY_ID, "App Store Connect の API キーの ID"),
        (ASC_ISSUER_ID, "App Store Connect の API キーの Issuer ID"),
        (ASC_KEY_FILE, "API キーの秘密鍵（.p8）のパス"),
    ] {
        if !senv.set.contains(k) {
            problems.push(format!(
                "{k} がありません（{what}）。設定しないと送りません"
            ));
        }
    }
    if senv.set.contains(ASC_KEY_FILE) && !senv.key_file {
        problems.push(format!(
            "{ASC_KEY_FILE} の指すファイルがありません。.p8 のパスを確かめてください（値は出しません）"
        ));
    }
}

/// `.app` を ipa に包んで altool で送る手順。
fn ios_upload(app: &App) -> Vec<Op> {
    let ios = out_dir(app, Os::Ios);
    let (dir, within) = (ios.join("submit"), app.target_dir.clone());
    let payload = dir.join("Payload");
    let ipa = dir.join(format!("{}.ipa", app.name));
    let spawn = |stage, program: &str, args: Vec<String>| Step {
        stage,
        program: program.into(),
        args,
        env: Vec::new(),
    };
    let p = |p: &Path| p.display().to_string();
    vec![
        Op::Reset {
            dir: dir.clone(),
            within,
        },
        // ditto は署名（`_CodeSignature`）と symlink をそのまま写す。
        Op::Spawn(spawn(
            "ditto",
            "ditto",
            vec![
                p(&ios.join(format!("{}.app", app.name))),
                p(&payload.join(format!("{}.app", app.name))),
            ],
        )),
        Op::Spawn(spawn(
            "ipa",
            "ditto",
            ["-c", "-k", "--norsrc", "--noextattr", "--keepParent"]
                .map(String::from)
                .into_iter()
                .chain([p(&payload), p(&ipa)])
                .collect(),
        )),
        Op::Say(format!("TestFlight へ送ります: {}", ipa.display())),
        Op::EnvArgs {
            step: spawn(
                "altool",
                "xcrun",
                vec!["altool".into(), "--upload-package".into(), p(&ipa)],
            ),
            from_env: vec![
                ("--api-key", ASC_KEY_ID),
                ("--api-issuer", ASC_ISSUER_ID),
                ("--p8-file-path", ASC_KEY_FILE),
            ],
        },
        Op::Say(
            "送りました。App Store Connect の TestFlight で処理が終わるのを待ってください".into(),
        ),
    ]
}

/// `--dry-run` で出す 1 行。値を持つ段（[`Op::Sealed`]）は段の名前だけ、[`Op::EnvArgs`] は変数名のまま出す。
pub fn describe(op: &Op) -> String {
    let cmd = |s: &Step| {
        let prog = Path::new(&s.program)
            .file_name()
            .map_or_else(|| "?".into(), |n| n.to_string_lossy());
        format!("[{}] {prog} {}", s.stage, s.args.join(" "))
    };
    match op {
        Op::Spawn(s) => cmd(s),
        Op::EnvArgs { step, from_env } => {
            let vars: Vec<String> = from_env.iter().map(|(f, v)| format!("{f} ${v}")).collect();
            format!("{} {}", cmd(step), vars.join(" "))
        }
        Op::Sealed(inner) => match &**inner {
            Op::Spawn(s) => format!("[{}]（署名 ID・識別子を含むため引数は出しません）", s.stage),
            _ => "（プロファイルを写す。パスは出しません）".into(),
        },
        Op::Gen { dir, .. } => format!("gen: {}", dir.display()),
        Op::Reset { dir, .. } => format!("作り直す: {}", dir.display()),
        Op::Write { path, .. } | Op::WriteBytes { path, .. } => format!("書く: {}", path.display()),
        Op::Copy { from, to, .. } => format!("写す: {} → {}", from.display(), to.display()),
        Op::Say(m) => m.clone(),
        Op::Prune { dir, .. } | Op::Serve { dir } => format!("{}", dir.display()),
        Op::Overlay { to, .. } | Op::CopyDir { to, .. } => format!("写す: {}", to.display()),
    }
}

/// `cargo fandhe submit` の本体。
pub fn submit_cli(s: &SubmitOptions) -> Result<(), Vec<String>> {
    let opts = s.build_options();
    let os = check_os(&opts, Os::host())?;
    let senv = detect_submit_env();
    let env = detect_env(os, Action::Build, opts.device);
    let app = load_app(&opts, os)?;
    let ops = prepare(&app, s, &env, &senv)?;
    perform(&ops, s.dry_run).map_err(|e| vec![e])
}

/// `dry_run` なら手順を [`describe`] で出すだけで何も実行しない。そうでなければ実行する。
pub fn perform(ops: &[Op], dry_run: bool) -> Result<(), String> {
    if dry_run {
        for op in ops {
            println!("{}", describe(op));
        }
        return Ok(());
    }
    execute(ops)
}
