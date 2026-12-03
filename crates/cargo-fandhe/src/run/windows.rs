//! パッケージ ID を宣言したアプリの `cargo fandhe build --os windows` の手順（`run/mod.rs` の [`prepare`](super::prepare) から呼ばれる、#1208）。
//!
//! `cargo build --bin <bin>` → パッケージに入れるファイル（実行体・`AppxManifest.xml`・画像）の配置 → `makeappx pack`。
//! できる `.msix` は未署名で、署名は利用者が自分の証明書で行う（証明書も秘密値も扱わない）。
//! run と宣言の無いアプリはここを通らず、cargo へ委譲する。ホストが Windows かは `run::check_os` が見る。

use std::path::Path;

use super::{cargo_step, App, Env, Op, Options, Step};

/// manifest が `Assets\` で指す画像。アプリのアイコンを決めなくても組めるよう、無地の仮の画像を入れる（Android の殻の既定アイコンと同じ扱い）。
const IMAGES: [(&str, &[u8]); 3] = [
    (
        "StoreLogo.png",
        include_bytes!("../../assets/windows/StoreLogo.png"),
    ),
    (
        "Square150x150Logo.png",
        include_bytes!("../../assets/windows/Square150x150Logo.png"),
    ),
    (
        "Square44x44Logo.png",
        include_bytes!("../../assets/windows/Square44x44Logo.png"),
    ),
];

/// この cargo-fandhe が動く CPU の (triple, manifest の `ProcessorArchitecture`)。`--target` を明示するのは、
/// アプリの `build.target` で出力先や CPU が変わり、違う実行体を入れるのを防ぐため。
fn host_target() -> (&'static str, &'static str) {
    let gnu = cfg!(all(windows, target_env = "gnu"));
    match (std::env::consts::ARCH, gnu) {
        ("aarch64", _) => ("aarch64-pc-windows-msvc", "arm64"),
        (_, true) => ("x86_64-pc-windows-gnu", "x64"),
        (_, false) => ("x86_64-pc-windows-msvc", "x64"),
    }
}

/// 前提を検査し、問題がなければ手順を返す。`dir` は `.msix` とその中身の置き場、`manifest` は gen の `AppxManifest.xml`。
pub(super) fn prepare(
    app: &App,
    opts: &Options,
    env: &Env,
    dir: &Path,
    manifest: &str,
) -> Result<Vec<Op>, Vec<String>> {
    let [bin] = app.bins.as_slice() else {
        return Err(vec![
            "実行体（bin）がちょうど 1 つ要ります。src/main.rs か `[[bin]]` を 1 つにしてください"
                .into(),
        ]);
    };
    if !env.commands.contains("makeappx") {
        return Err(vec!["makeappx がありません。Windows SDK を入れ、`C:\\Program Files (x86)\\Windows Kits\\10\\bin\\<版>\\<CPU>` を PATH に足してください".into()]);
    }

    let (triple, arch) = host_target();
    let exe = format!("{bin}.exe");
    let profile = if opts.release { "release" } else { "debug" };
    let content = dir.join("package");
    let msix = dir.join(format!("{}.msix", app.name));
    let within = &app.target_dir;
    // 置き場の作り直しは cargo の段の後ろ（cargo が失敗したときは前回の `.msix` を残す）。
    let mut ops = vec![
        Op::Spawn(cargo_step(
            app,
            opts,
            env,
            &["--bin", bin, "--target", triple],
        )),
        Op::Reset {
            dir: dir.to_path_buf(),
            within: within.clone(),
        },
        Op::Copy {
            from: within.join(triple).join(profile).join(&exe),
            to: content.join(&exe),
            within: within.clone(),
        },
        Op::Write {
            path: content.join("AppxManifest.xml"),
            within: within.clone(),
            // 実行コードを含むパッケージでは必須。gen は CPU を知らないため出さない。
            body: manifest.replacen(
                "<Identity ",
                &format!("<Identity ProcessorArchitecture=\"{arch}\" "),
                1,
            ),
        },
    ];
    ops.extend(IMAGES.map(|(name, body)| Op::WriteBytes {
        path: content.join("Assets").join(name),
        within: within.clone(),
        body,
    }));
    ops.push(Op::Spawn(Step {
        stage: "makeappx",
        program: "makeappx".into(),
        // `/o` が無いと、同名のファイルがあるときに上書きの可否を聞いて止まる。
        args: vec![
            "pack".into(),
            "/o".into(),
            "/d".into(),
            content.display().to_string(),
            "/p".into(),
            msix.display().to_string(),
        ],
        env: Vec::new(),
    }));
    ops.push(Op::Say(format!(
        "Windows の成果物: {}（未署名。このままでは入りません。subject が `fandhe-app.windows.publisher` と同じ証明書で署名してください。アイコンは仮の画像です）",
        msix.display()
    )));
    Ok(ops)
}
