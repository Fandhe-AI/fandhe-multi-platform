//! パッケージ ID を宣言したアプリの `cargo fandhe build --os windows` の手順（`run/mod.rs` の [`prepare`](super::prepare) から呼ばれる）。
//!
//! `cargo build --bin <bin>` → パッケージに入れるファイル（実行体・`AppxManifest.xml`・画像）の配置 → `makeappx pack`。
//! できる `.msix` は未署名で、署名は利用者が自分の証明書で行う（証明書も秘密値も扱わない）。
//! run と宣言の無いアプリはここを通らず、cargo へ委譲する。ホストが Windows かは `run::check_os` が見る。

use std::path::Path;

use super::{cargo_step, App, Env, Op, Options, Step};
use crate::native::{overlay_files, windows_images_dir};

/// manifest が `Assets\` で指す画像（名前・一辺の px・仮の画像）。アプリが `eject/windows/Assets/` に置かなければ、
/// 無地の仮の画像を入れる（Android の殻の既定アイコンと同じ扱い）。
const IMAGES: [(&str, u32, &[u8]); 3] = [
    (
        "StoreLogo.png",
        50,
        include_bytes!("../../assets/windows/StoreLogo.png"),
    ),
    (
        "Square150x150Logo.png",
        150,
        include_bytes!("../../assets/windows/Square150x150Logo.png"),
    ),
    (
        "Square44x44Logo.png",
        44,
        include_bytes!("../../assets/windows/Square44x44Logo.png"),
    ),
];

/// アプリが `eject/windows/Assets/` に置いた画像の名前。知らない名前・大きさか PNG の形が違う画像はエラー（1 枚 1 行）。
pub(super) fn images(app_dir: &Path) -> Result<Vec<&'static str>, Vec<String>> {
    let root = windows_images_dir(app_dir);
    let (mut names, mut errs) = (Vec::new(), Vec::new());
    for (rel, ft) in overlay_files(&root, app_dir, 1)? {
        let at = format!("eject/windows/Assets/{rel}");
        let Some((name, px, _)) = IMAGES.into_iter().find(|(n, ..)| *n == rel) else {
            let known = IMAGES.map(|(n, ..)| n).join("、");
            errs.push(format!("{at}: 置ける画像は {known} だけです"));
            continue;
        };
        if !ft.is_file() {
            errs.push(format!(
                "{at}: 通常ファイルではありません（symlink は使えません）"
            ));
            continue;
        }
        match std::fs::read(root.join(name)).map(|b| png_size(&b)) {
            Ok(Some((w, h, _))) if (w, h) == (px, px) => names.push(name),
            Ok(Some((w, h, _))) => errs.push(format!(
                "{at}: {px}x{px} の PNG にしてください（今は {w}x{h}）"
            )),
            Ok(None) => errs.push(format!(
                "{at}: {px}x{px} の PNG にしてください（PNG ではないか、途中で切れています）"
            )),
            Err(e) => errs.push(format!("{at} を読めません: {e}")),
        }
    }
    if !errs.is_empty() {
        errs.sort();
        return Err(errs);
    }
    names.sort_unstable();
    Ok(names)
}

/// PNG の幅と高さと、透過を持つか（色の型が透過つき、または `tRNS` がある）。チャンクが IHDR から IEND まで揃い、
/// IDAT があることまで見る（CRC と圧縮データは見ない）。揃っていなければ `None`。
pub(super) fn png_size(png: &[u8]) -> Option<(u32, u32, bool)> {
    // 署名と、長さ 13 の IHDR の頭。続きは幅 4・高さ 4・ビット深度 1・色の型 1・残り 3・CRC 4。
    let ihdr = png.strip_prefix(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")?;
    let (w, rest) = ihdr.split_first_chunk()?;
    let (h, rest) = rest.split_first_chunk()?;
    let mut alpha = matches!(rest.get(1)?, 4 | 6);
    let mut rest = rest.get(9..)?;
    let mut has_idat = false;
    loop {
        let (len, body) = rest.split_first_chunk()?;
        let (kind, body) = body.split_first_chunk::<4>()?;
        let len = usize::try_from(u32::from_be_bytes(*len)).ok()?;
        rest = body.get(len.checked_add(4)?..)?;
        match kind {
            b"IDAT" => has_idat = true,
            b"tRNS" => alpha = true,
            b"IEND" => {
                return (has_idat && rest.is_empty())
                    .then(|| (u32::from_be_bytes(*w), u32::from_be_bytes(*h), alpha));
            }
            _ => {}
        }
    }
}

/// この cargo-fandhe が動く CPU の (triple, manifest の `ProcessorArchitecture`)。`--target` を明示するのは、
/// アプリの `build.target` で出力先や CPU が変わり、違う実行体を入れるのを防ぐため。
pub(super) fn host_target() -> (&'static str, &'static str) {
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
    ops.extend(IMAGES.map(|(name, _, body)| {
        let path = content.join("Assets").join(name);
        let within = within.clone();
        if app.windows_images.contains(&name) {
            Op::Copy {
                from: windows_images_dir(&app.dir).join(name),
                to: path,
                within,
            }
        } else {
            Op::WriteBytes { path, within, body }
        }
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
        "Windows の成果物: {}（未署名。このままでは入りません。subject が `fandhe-app.windows.publisher` と同じ証明書で署名してください{}）",
        msix.display(),
        if app.windows_images.len() < IMAGES.len() {
            "。仮の画像が入っています。`eject/windows/Assets/` に置くと差し替わります"
        } else {
            ""
        }
    )));
    Ok(ops)
}
