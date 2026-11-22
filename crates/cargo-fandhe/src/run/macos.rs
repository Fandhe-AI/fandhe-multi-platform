//! `cargo fandhe run|build --os macos` の手順（`run/mod.rs` の [`prepare`](super::prepare) から呼ばれる、Issue #1454）。
//!
//! 素の `cargo run` の実行体には gen の Info.plist が届かず、説明文を要する機能（マイク等）は `open` で起動すると
//! 許可を求めた時点で TCC に異常終了させられる。そのため iOS（`ios` モジュール）と同じく `.app` に包む。
//! 流れは gen（macOS の分だけ）→ `cargo build --bin <bin>` → `.app` の作り直し → `Contents/MacOS/<bin>` と
//! `Contents/Info.plist`（gen の出力そのまま）の配置 → `codesign --sign -`（ad-hoc）→（run は）中の実行体を直接起動。
//! run が `open` を使わないのは、標準出力と終了コードを残すため（`open` は子の出力も終了コードも返さない）。
//! 直接起動すると TCC はアプリではなく起動元のターミナルの許可で判定するため、その旨と `open <.app>` を案内する。
//! entitlements は署名に入れない（ad-hoc 署名では `$(TeamIdentifierPrefix)` を解決できない）。宣言があれば効かない旨を出す。
//! bundle-id は必須（無いと gen の Info.plist が Xcode の変数のまま）。`.app` と gen の出力は `<target_dir>/fandhe/<package>/macos/` に置く。
//! ホストが macOS かは `load_app` より前に `run::check_os` が見る。

use std::path::Path;

use super::ios::{extensions_note, info_plist_problems};
use super::{cargo_step, Action, App, Env, Op, Options, Step};
use crate::native::MACOS_TRIPLE;

/// gen の出力のうち本体の Info.plist と entitlements（`gen/` からの相対）。
const INFO_PLIST: &str = "macos/Info.plist";
const ENTITLEMENTS: &str = "macos/App.entitlements";
const EXTENSIONS: &str = "macos/extensions/";

/// この cargo-fandhe が動く CPU の macOS の triple。`load_app` の gen と cargo の `--target` が同じ依存集合を使うために使う
/// （`--target` を明示するのは、アプリの `build.target` で出力先が変わって古い実行体を写すのを防ぐため）。
pub fn host_triple() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x86_64-apple-darwin",
        _ => MACOS_TRIPLE,
    }
}

/// 前提を全件検査し、問題がなければ手順を返す。`dir` は `.app` と gen の出力の置き場。
pub(super) fn prepare(
    app: &App,
    opts: &Options,
    env: &Env,
    dir: &Path,
) -> Result<Vec<Op>, Vec<String>> {
    let mut problems = Vec::new();
    // 実行体はちょうど 1 つ（bundle-id があれば gen も同じ条件で止まる。ここは gen を通らない入力への備え）。
    let bin = match app.bins.as_slice() {
        [b] => Some(b.as_str()),
        _ => {
            problems.push("実行体（bin）がちょうど 1 つ要ります。src/main.rs か `[[bin]]` を 1 つにしてください".to_string());
            None
        }
    };
    let files = app.apple_gen.as_ref();
    if files.is_none() {
        problems.push(
            "macOS の gen 出力がありません（load_app を --os macos で呼んでください）".to_string(),
        );
    }
    // bundle-id が無いと gen の Info.plist は Xcode の変数のまま。直し方は bundle-id の 1 行だけにする。
    let plist = match (&app.bundle_id, files) {
        (None, _) => {
            problems.push("bundle id がありません。`[package.metadata.fandhe-app.macos]` に `bundle-id = \"com.example.app\"` を書いてください（.app の Info.plist に要ります）".to_string());
            None
        }
        (Some(_), Some(f)) => match f.get(INFO_PLIST) {
            Some(p) if p.contains("$(") => {
                problems.push("Info.plist に Xcode の変数（`$(…)`）が残っています。Xcode を通さないため解決されません。eject した `eject/macos/Info.plist` を確定値に直すか、消して生成へ戻してください".to_string());
                None
            }
            Some(p) => Some(p.clone()),
            None => {
                problems.push("macOS の gen 出力に Info.plist がありません".to_string());
                None
            }
        },
        (Some(_), None) => None,
    };
    if let (Some(p), Some(b), Some(n)) = (&plist, &app.bundle_id, bin) {
        problems.extend(info_plist_problems(
            p,
            "macos",
            &[
                ("CFBundleIdentifier", "Cargo.toml の bundle-id", b),
                ("CFBundleExecutable", "実行体（bin）の名前", n),
            ],
        ));
    }
    let (Some(plist), Some(bin), Some(files), true) = (plist, bin, files, problems.is_empty())
    else {
        return Err(problems);
    };

    let gen_dir = dir.join("gen");
    let bundle_dir = dir.join(format!("{}.app", app.name));
    let exe = bundle_dir.join("Contents/MacOS").join(bin);
    let within = app.target_dir.clone();
    let build = Options {
        action: Action::Build,
        ..opts.clone()
    };
    let profile = if opts.release { "release" } else { "debug" };
    let triple = host_triple();
    // `.app` の作り直しは cargo の段の後ろ（cargo が失敗したときは前回の `.app` を残す）。
    let mut ops = vec![
        Op::Gen {
            dir: gen_dir.clone(),
            within: within.clone(),
            files: files.clone(),
        },
        Op::Spawn(cargo_step(
            app,
            &build,
            env,
            &["--bin", bin, "--target", triple],
        )),
        Op::Reset {
            dir: bundle_dir.clone(),
            within: within.clone(),
        },
        Op::Copy {
            from: app.target_dir.join(triple).join(profile).join(bin),
            to: exe.clone(),
            within: within.clone(),
        },
        Op::Write {
            path: bundle_dir.join("Contents/Info.plist"),
            within: within.clone(),
            body: plist,
        },
        Op::Spawn(Step {
            stage: "codesign",
            program: "codesign".into(),
            args: ["--force", "--sign", "-", "--timestamp=none"]
                .map(String::from)
                .into_iter()
                .chain([bundle_dir.display().to_string()])
                .collect(),
            env: Vec::new(),
        }),
    ];
    if files.contains_key(ENTITLEMENTS) {
        ops.push(Op::Say(format!(
            "macOS: entitlements（{}）は署名に入れていません（ad-hoc 署名では `$(TeamIdentifierPrefix)` を解決できず、制限付きの entitlements も効きません）。entitlements を要る機能は、この .app では動きません",
            gen_dir.join(ENTITLEMENTS).display()
        )));
    }
    ops.extend(extensions_note("macOS", files, EXTENSIONS));
    ops.push(Op::Say(format!("macOS の成果物: {}", bundle_dir.display())));
    if opts.action == Action::Run {
        ops.push(Op::Say(format!(
            "ターミナルから直接起動します。この起動では、許可（マイク・カメラ・位置情報など）はアプリではなくターミナルの許可で判定されます。アプリ自身の名前で許可ダイアログを確かめるときは `open {}` で起動してください",
            bundle_dir.display()
        )));
        ops.push(Op::Spawn(Step {
            stage: "app",
            program: exe.into(),
            args: Vec::new(),
            env: Vec::new(),
        }));
    }
    Ok(ops)
}
