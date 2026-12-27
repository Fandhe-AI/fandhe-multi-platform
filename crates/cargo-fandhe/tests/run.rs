//! `cargo fandhe run|build` の手順の組み立てと前提検査のテスト。
//!
//! 入力は fandhe-gallery の実メタデータ（`load_app`）と、引数で与える環境のスナップショット。
//! 手順の組み立て（`prepare`）では実行せず、「何を書き、何を実行するか」と「何が足りないと止まるか」を固定する。
//! 実行器（`execute`）はファイル操作と子プロセスの失敗の報告だけを、一時ディレクトリで確かめる。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use cargo_fandhe::run::{
    check_os, choose_simulator, device_entitlements, device_extension_info_plist,
    device_info_plist, dt_xcode, execute, extension_profile_var, icon_info_plist, identity_matches,
    is_distribution, load_app, macos_host_triple, parse_adb_devices, parse_args,
    parse_booted_simulators, parse_devicectl_devices, parse_submit_args, prepare, run_cli,
    simulator_entitlements, simulator_extension_info_plist, simulator_info_plist, submit_describe,
    submit_perform, submit_prepare, xcode_build, xcode_info_plist, Action, AndroidEnv, App, Env,
    IntentsTools, IosEnv, Op, Options, Os, Profile, Signing, Simulator, Step, SubmitEnv,
    SubmitOptions, XcodeStamp, ASC_ISSUER_ID, ASC_KEY_FILE, ASC_KEY_ID, PLAY_CREDENTIALS,
};

const SECRET: &str = "/secret-cargo-path-7f3a";

fn gallery_manifest() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../fandhe-gallery/Cargo.toml")
}

fn opts(action: Action, os: Os, release: bool) -> Options {
    Options {
        action,
        os: Some(os),
        release,
        manifest: Some(gallery_manifest()),
        device: false,
        publish: false,
        version_code: None,
    }
}

fn gallery(os: Os) -> App {
    load_app(&opts(Action::Build, os, false), os).unwrap_or_else(|e| panic!("{e:?}"))
}

fn env(host: Os, cmds: &[&str], bindgen: &str) -> Env {
    Env {
        host: Some(host),
        commands: cmds.iter().map(|s| s.to_string()).collect(),
        installed_targets: Some(BTreeSet::from(["wasm32-unknown-unknown".to_string()])),
        wasm_bindgen_version: Some(bindgen.to_string()),
        android: AndroidEnv::default(),
        ios: IosEnv::default(),
        cargo: SECRET.into(),
    }
}

fn full_env(app: &App) -> Env {
    env(
        Os::Macos,
        &["rustup", "wasm-bindgen", "wasm-opt"],
        app.wasm_bindgen.as_deref().unwrap_or("0"),
    )
}

/// 実行するコマンド（`Op::Sealed` の中身も含む）。
/// simctl の手順だけ（拡張の swiftc・署名の数に左右されずに添字で読む）。
fn simctl(ops: &[Op]) -> Vec<&Step> {
    spawns(ops)
        .into_iter()
        .filter(|s| s.stage.starts_with("simctl"))
        .collect()
}

fn spawns(ops: &[Op]) -> Vec<&Step> {
    ops.iter()
        .filter_map(|o| match o {
            Op::Spawn(s) => Some(s),
            Op::Sealed(b) => match &**b {
                Op::Spawn(s) => Some(s),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// 拡張（swiftc・appintents・codesign-extension）を除いた段。
fn app_spawns(ops: &[Op]) -> Vec<&Step> {
    spawns(ops)
        .into_iter()
        .filter(|s| !matches!(s.stage, "swiftc" | "appintents" | "codesign-extension"))
        .collect()
}

fn errs(r: Result<Vec<Op>, Vec<String>>) -> Vec<String> {
    r.expect_err("前提の不足で止まるはず")
}

#[test]
fn parse_args_accepts_options_and_rejects_unknown() {
    let o = parse_args(&[
        "run",
        "--os",
        "web",
        "--release",
        "--manifest-path",
        "a/Cargo.toml",
    ])
    .expect("解釈できる");
    assert_eq!(o.action, Action::Run);
    assert_eq!(o.os, Some(Os::Web));
    assert!(o.release);
    assert_eq!(o.manifest, Some(PathBuf::from("a/Cargo.toml")));
    let o = parse_args(&["build"]).expect("既定");
    assert_eq!((o.os, o.release, o.manifest), (None, false, None));
    for bad in [
        &["build", "--release", "--release"][..],
        &["build", "--os", "web", "--os", "macos"],
        &["build", "--manifest-path", "a", "--manifest-path", "b"],
        &["build", "--manifest-path", "--release"],
        &["build", "--manifest-path", "-x"],
        &["build", "--os", "beos"],
        &["build", "--os"],
        &["build", "--manifest-path"],
        &["build", "--bogus"],
        &["gen"],
    ] {
        assert!(parse_args(bad).is_none(), "{bad:?}");
    }
}

#[test]
fn windows_and_linux_build_and_run_delegate_to_cargo() {
    let app = gallery(Os::Linux);
    let e = env(Os::Linux, &[], "0");
    let manifest = app.manifest.display().to_string();
    for (action, release, want) in [
        (Action::Build, false, vec!["build"]),
        (Action::Run, false, vec!["run"]),
        (Action::Build, true, vec!["build", "--release"]),
    ] {
        let ops = prepare(&app, &opts(action, Os::Linux, release), &e).expect("通る");
        let mut args: Vec<String> = want.iter().map(|s| s.to_string()).collect();
        args.extend(["--manifest-path".to_string(), manifest.clone()]);
        assert_eq!(
            ops,
            vec![Op::Spawn(Step {
                stage: "cargo",
                program: SECRET.into(),
                args,
                env: vec![]
            })]
        );
    }
}

// ---- Windows のパッケージ ----

const WINDOWS_ID: &str =
    "[package.metadata.fandhe-app.windows]\nidentity-name = \"Example.MyApp\"\n\
     publisher = \"CN=Example\"\npublisher-display-name = \"Example\"\n";

/// `build --os windows` の manifest にも、到達した機能の `windows.capabilities` が出る。
#[test]
fn windows_build_declares_device_capabilities_of_reached_features() {
    let m = standalone(
        "msix-devices",
        &format!("{WINDOWS_ID}\n[dependencies]\nfandhe-cap-cam = {{ path = \"cam\" }}\n"),
    );
    let cam = m.parent().expect("親").join("cam");
    std::fs::create_dir_all(cam.join("src")).expect("作成");
    std::fs::write(cam.join("src/lib.rs"), "").expect("書き込み");
    std::fs::write(
        cam.join("Cargo.toml"),
        "[package]\nname = \"fandhe-cap-cam\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n\
         [package.metadata.fandhe]\nid = \"cam\"\n\
         [package.metadata.fandhe.windows]\ncapabilities = [\"webcam\"]\n",
    )
    .expect("書き込み");
    let app = load(&m, Os::Windows).unwrap_or_else(|e| panic!("{e:?}"));
    let xml = app.appx_manifest.expect("宣言したので出る");
    assert!(
        xml.contains(
            "<rescap:Capability Name=\"runFullTrust\" />\n        <DeviceCapability Name=\"webcam\" />"
        ),
        "{xml}"
    );
}

/// makeappx は Windows でしか動かないため、実行せずに、入れるファイルと引数の全文を固定する。
#[test]
fn windows_build_packs_an_unsigned_msix_when_declared() {
    let app = load(&standalone("msix", WINDOWS_ID), Os::Windows).expect("読める");
    let e = env(Os::Windows, &["makeappx"], "0");
    let ops = prepare(&app, &opts(Action::Build, Os::Windows, true), &e).expect("通る");
    let dir = app.target_dir.join("fandhe").join("my-app").join("windows");
    let pkg = dir.join("package");
    let (triple, arch) = match (
        std::env::consts::ARCH,
        cfg!(all(windows, target_env = "gnu")),
    ) {
        ("aarch64", _) => ("aarch64-pc-windows-msvc", "arm64"),
        (_, true) => ("x86_64-pc-windows-gnu", "x64"),
        (_, false) => ("x86_64-pc-windows-msvc", "x64"),
    };

    let steps = spawns(&ops);
    assert_eq!(steps.len(), 2);
    let manifest = app.manifest.display().to_string();
    assert_eq!(
        steps[0].args,
        [
            "build",
            "--bin",
            "my-app-desktop",
            "--target",
            triple,
            "--release",
            "--manifest-path",
            &manifest
        ]
    );
    let (d, p) = (
        pkg.display().to_string(),
        dir.join("my-app.msix").display().to_string(),
    );
    assert_eq!(steps[1].program, "makeappx");
    assert_eq!(steps[1].args, ["pack", "/o", "/d", &d, "/p", &p]);

    // cargo が成功してから置き場を作り直す。
    assert!(matches!(&ops[0], Op::Spawn(_)));
    assert!(matches!(&ops[1], Op::Reset { dir: r, .. } if *r == dir));
    let exe = app
        .target_dir
        .join(triple)
        .join("release")
        .join("my-app-desktop.exe");
    assert!(matches!(&ops[2], Op::Copy { from, to, .. }
        if *from == exe && *to == pkg.join("my-app-desktop.exe")));
    let Op::Write { path, body, .. } = &ops[3] else {
        panic!("{:?}", ops[3]);
    };
    assert_eq!(*path, pkg.join("AppxManifest.xml"));
    assert!(body.contains(&format!(
        "<Identity ProcessorArchitecture=\"{arch}\" Name=\"Example.MyApp\" Publisher=\"CN=Example\" Version=\"0.1.0.0\" />"
    )), "{body}");
    // 画像は manifest が指す 3 枚で、名前どおりの大きさの PNG。
    let images: Vec<_> = ops
        .iter()
        .filter_map(|o| match o {
            Op::WriteBytes { path, body, .. } => Some((path, *body)),
            _ => None,
        })
        .collect();
    assert_eq!(images.len(), 3);
    for ((path, png), (name, px)) in images.into_iter().zip([
        ("StoreLogo.png", 50u32),
        ("Square150x150Logo.png", 150),
        ("Square44x44Logo.png", 44),
    ]) {
        assert_eq!(*path, pkg.join("Assets").join(name));
        assert!(body.contains(&format!("Assets\\{name}")));
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_eq!(png[16..24], [px.to_be_bytes(), px.to_be_bytes()].concat());
    }
    assert!(matches!(ops.last(), Some(Op::Say(s)) if s.contains("未署名")));

    let e = errs(prepare(
        &app,
        &opts(Action::Build, Os::Windows, false),
        &env(Os::Windows, &[], "0"),
    ));
    assert!(
        e.len() == 1 && e[0].contains("makeappx") && e[0].contains("Windows SDK"),
        "{e:?}"
    );
}

/// 宣言の無いアプリの build・run と、宣言したアプリの run は cargo への委譲だけ（makeappx も要らない）。
#[test]
fn windows_without_declaration_or_on_run_delegates_to_cargo() {
    let e = env(Os::Windows, &[], "0");
    for (tag, toml, action, word) in [
        ("win-plain-build", "", Action::Build, "build"),
        ("win-plain-run", "", Action::Run, "run"),
        ("win-id-run", WINDOWS_ID, Action::Run, "run"),
    ] {
        let mut o = opts(action, Os::Windows, false);
        o.manifest = Some(standalone(tag, toml));
        let app = load_app(&o, Os::Windows).expect("読める");
        assert_eq!(
            prepare(&app, &o, &e).expect("通る"),
            [Op::Spawn(Step {
                stage: "cargo",
                program: SECRET.into(),
                args: vec![
                    word.into(),
                    "--manifest-path".into(),
                    app.manifest.display().to_string()
                ],
                env: vec![]
            })]
        );
    }
}

/// `eject/windows/Assets/` の画像は、仮の画像の代わりに入る。置かない分は仮のまま。
#[test]
fn windows_build_takes_images_from_eject() {
    let ios = "[package.metadata.fandhe-app.ios]\nbundle-id = \"com.example.app\"\n";
    let m = standalone("msix-images", &format!("{WINDOWS_ID}{ios}"));
    let assets = m.parent().expect("親").join("eject/windows/Assets");
    std::fs::create_dir_all(&assets).expect("作成");
    let logo = assets.join("Square44x44Logo.png");
    std::fs::write(&logo, png(44, 44)).expect("書き込み");

    let app = load(&m, Os::Windows).expect("読める");
    let e = env(Os::Windows, &["makeappx"], "0");
    let ops = prepare(&app, &opts(Action::Build, Os::Windows, false), &e).expect("通る");
    let copied: Vec<_> = ops
        .iter()
        .filter_map(|o| match o {
            Op::Copy { from, to, .. } if to.ends_with("Assets/Square44x44Logo.png") => Some(from),
            _ => None,
        })
        .collect();
    assert_eq!(copied, [&logo]);
    let placeholders = ops.iter().filter(|o| matches!(o, Op::WriteBytes { .. }));
    assert_eq!(placeholders.count(), 2);

    // 全 OS の gen は、Windows の画像を理由に止まらない。
    cargo_fandhe::generate(Some(&m)).expect("生成できる");
}

/// 大きさ・PNG の形・名前が違う画像は、ビルドの前に 1 枚 1 行で止める。
#[test]
fn windows_build_refuses_wrong_images() {
    let m = standalone("msix-bad-images", WINDOWS_ID);
    let assets = m.parent().expect("親").join("eject/windows/Assets");
    std::fs::create_dir_all(&assets).expect("作成");
    for (name, body, want) in [
        (
            "StoreLogo.png",
            png(50, 51),
            "50x50 の PNG にしてください（今は 50x51）",
        ),
        (
            "Square44x44Logo.png",
            b"\xff\xd8\xff\xe0jpeg".to_vec(),
            "PNG ではない",
        ),
        ("Logo.png", png(50, 50), "置ける画像は"),
    ] {
        let p = assets.join(name);
        std::fs::write(&p, body).expect("書き込み");
        let e = load(&m, Os::Windows).expect_err("止まる");
        assert!(
            e.len() == 1
                && e[0].contains(&format!("eject/windows/Assets/{name}"))
                && e[0].contains(want),
            "{e:?}"
        );
        std::fs::remove_file(&p).expect("削除");
    }
}

/// チャンクの並びだけが本物の PNG（CRC と圧縮データは見ないので埋めるだけ）。
fn png(w: u32, h: u32) -> Vec<u8> {
    let mut v = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    v.extend(w.to_be_bytes());
    v.extend(h.to_be_bytes());
    v.extend([0; 9]);
    v.extend(b"\0\0\0\x01IDAT\0crc_");
    v.extend(b"\0\0\0\0IENDcrc_");
    v
}

/// 付属の仮の画像 3 枚は、アプリの画像として置いても通る。
#[test]
fn windows_build_accepts_bundled_images() {
    let m = standalone("msix-bundled-images", WINDOWS_ID);
    let assets = m.parent().expect("親").join("eject/windows/Assets");
    std::fs::create_dir_all(&assets).expect("作成");
    let bundled = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/windows");
    let names = [
        "Square150x150Logo.png",
        "Square44x44Logo.png",
        "StoreLogo.png",
    ];
    for name in names {
        std::fs::copy(bundled.join(name), assets.join(name)).expect("コピー");
    }
    assert_eq!(load(&m, Os::Windows).expect("読める").windows_images, names);
}

/// 途中で切れた PNG と IDAT の無い PNG は、大きさが合っていてもビルドの前に止める。
#[test]
fn windows_build_refuses_broken_png() {
    let m = standalone("msix-broken-png", WINDOWS_ID);
    let assets = m.parent().expect("親").join("eject/windows/Assets");
    std::fs::create_dir_all(&assets).expect("作成");
    let whole = png(50, 50);
    // 署名 8 + IHDR 25 = 33、IDAT 13 = 46。
    let no_idat = [&whole[..33], &whole[46..]].concat();
    let mut too_long = whole.clone();
    too_long[33..37].fill(0xff);
    // 大きさまで・IHDR まで・IDAT の途中・IDAT まで・最後の 1 バイト欠け。
    let mut cases = [24, 33, 42, 46, whole.len() - 1]
        .map(|n| whole[..n].to_vec())
        .to_vec();
    cases.extend([no_idat, too_long]);
    for body in cases {
        std::fs::write(assets.join("StoreLogo.png"), &body).expect("書き込み");
        let e = load(&m, Os::Windows).expect_err("止まる");
        assert!(
            e.len() == 1 && e[0].contains("PNG ではない"),
            "{body:?}: {e:?}"
        );
    }
}

/// 画像のほかは `eject/windows/` に置けない。黙って無視せず止める。
#[test]
fn windows_build_refuses_ejected_files() {
    let m = standalone("msix-eject", WINDOWS_ID);
    let dir = m.parent().expect("親").join("eject").join("windows");
    std::fs::create_dir_all(&dir).expect("作成");
    std::fs::write(dir.join("AppxManifest.xml"), "<Package/>").expect("書き込み");
    let e = load(&m, Os::Windows).expect_err("止まる");
    assert!(e[0].contains("eject/windows/AppxManifest.xml"), "{e:?}");
}

// ---- macOS ----

fn macos_bundle(app: &App) -> PathBuf {
    app.target_dir
        .join("fandhe")
        .join(&app.name)
        .join("macos")
        .join(format!("{}.app", app.name))
}

#[test]
fn macos_build_wraps_the_binary_in_an_app_with_the_gen_info_plist() {
    let app = gallery(Os::Macos);
    assert_eq!(
        app.bundle_id.as_deref(),
        Some("com.fandhe.egui-proxy-desktop")
    );
    let files = app.apple_gen.as_ref().expect("生成する");
    // gen は macOS の分だけ。
    assert!(files
        .keys()
        .all(|k| !k.starts_with("android/") && !k.starts_with("ios/")));
    let plist = &files["macos/Info.plist"];
    // 宣言した説明文が .app の Info.plist に入る。
    assert!(
        plist.contains("<key>NSMicrophoneUsageDescription</key>"),
        "{plist}"
    );
    let bundle = macos_bundle(&app);
    let dir = bundle.parent().expect("親").to_path_buf();
    let within = app.target_dir.clone();
    let e = env(Os::Macos, &[], "0");
    for (release, profile) in [(false, "debug"), (true, "release")] {
        let ops = prepare(&app, &opts(Action::Build, Os::Macos, release), &e).expect("通る");
        assert!(
            matches!(&ops[0], Op::Gen { dir: d, within: w, .. } if *d == dir.join("gen") && *w == within)
        );
        // ホストの triple を明示する（アプリの `build.target` で出力先がずれて古い実行体を写さない）。
        let triple = macos_host_triple();
        let mut args: Vec<String> = [
            "build",
            "--bin",
            "fandhe-gallery-desktop",
            "--target",
            triple,
        ]
        .map(String::from)
        .into();
        if release {
            args.push("--release".into());
        }
        args.extend(["--manifest-path".into(), app.manifest.display().to_string()]);
        assert_eq!(
            ops[1..6],
            [
                Op::Spawn(Step {
                    stage: "cargo",
                    program: SECRET.into(),
                    args,
                    env: vec![],
                }),
                Op::Reset {
                    dir: bundle.clone(),
                    within: within.clone()
                },
                Op::Copy {
                    from: app
                        .target_dir
                        .join(triple)
                        .join(profile)
                        .join("fandhe-gallery-desktop"),
                    to: bundle.join("Contents/MacOS/fandhe-gallery-desktop"),
                    within: within.clone(),
                },
                Op::Write {
                    path: bundle.join("Contents/Info.plist"),
                    within: within.clone(),
                    body: plist.clone(),
                },
                Op::Spawn(Step {
                    stage: "codesign",
                    program: "codesign".into(),
                    args: vec![
                        "--force".into(),
                        "--sign".into(),
                        "-".into(),
                        "--timestamp=none".into(),
                        bundle.display().to_string()
                    ],
                    env: vec![],
                }),
            ]
        );
        // gallery の macOS の拡張は .app に入れず、その旨を出す。
        assert!(
            ops.iter().any(
                |o| matches!(o, Op::Say(m) if m.starts_with("macOS: 拡張（FandheTextWidget）"))
            ),
            "{ops:?}"
        );
        // build は起動しない。
        assert_eq!(
            spawns(&ops).iter().map(|s| s.stage).collect::<Vec<_>>(),
            ["cargo", "codesign"]
        );
    }
}

#[test]
fn macos_run_launches_the_executable_inside_the_app_and_explains_tcc() {
    let app = gallery(Os::Macos);
    let ops = prepare(
        &app,
        &opts(Action::Run, Os::Macos, false),
        &env(Os::Macos, &[], "0"),
    )
    .expect("通る");
    let steps = spawns(&ops);
    assert_eq!(
        steps.iter().map(|s| s.stage).collect::<Vec<_>>(),
        ["cargo", "codesign", "app"]
    );
    // run でも cargo は build（.app に入れてから中の実行体を起動する）。
    assert_eq!(steps[0].args[0], "build");
    let bundle = macos_bundle(&app);
    assert_eq!(
        steps[2].program,
        bundle
            .join("Contents/MacOS/fandhe-gallery-desktop")
            .as_os_str()
    );
    let open = format!("open {}", bundle.display());
    assert!(
        ops.iter().any(
            |o| matches!(o, Op::Say(m) if m.contains("ターミナルの許可") && m.contains(&open))
        ),
        "{ops:?}"
    );
}

#[test]
fn macos_requires_bundle_id_one_bin_and_gen_output() {
    let mut app = gallery(Os::Macos);
    app.bundle_id = None;
    app.bins.push("second".into());
    let build = opts(Action::Build, Os::Macos, false);
    let e = env(Os::Macos, &[], "0");
    let p = errs(prepare(&app, &build, &e));
    assert_eq!(p.len(), 2, "{p:?}");
    assert!(p.iter().any(|l| l.contains("ちょうど 1 つ")), "{p:?}");
    // どこに何を書けばよいかを示す。
    assert!(
        p.iter().any(
            |l| l.contains("[package.metadata.fandhe-app.macos]") && l.contains("bundle-id = ")
        ),
        "{p:?}"
    );
    let mut app = gallery(Os::Macos);
    app.apple_gen = None;
    assert!(errs(prepare(&app, &build, &e))[0].contains("macOS の gen 出力がありません"));
    // bundle-id を書いていない単独アプリも、gen は通り、prepare が止める。
    let m = standalone("macos-nobid", "");
    let app = load(&m, Os::Macos).unwrap_or_else(|e| panic!("{e:?}"));
    let p = errs(prepare(&app, &build, &e));
    assert_eq!(p.len(), 1, "{p:?}");
    assert!(p[0].contains("bundle-id"), "{p:?}");
}

#[test]
fn macos_refuses_xcode_variables_and_mismatched_ejected_values() {
    let app = gallery(Os::Macos);
    let build = opts(Action::Build, Os::Macos, false);
    let e = env(Os::Macos, &[], "0");
    let edit = |from: &str, to: &str| {
        let mut a = app.clone();
        let p = a
            .apple_gen
            .as_mut()
            .expect("生成済み")
            .get_mut("macos/Info.plist")
            .expect("Info.plist");
        assert!(p.contains(from), "{from}");
        *p = p.replace(from, to);
        a
    };
    let p = errs(prepare(
        &edit(
            "<string>com.fandhe.egui-proxy-desktop</string>",
            "<string>$(PRODUCT_BUNDLE_IDENTIFIER)</string>",
        ),
        &build,
        &e,
    ));
    assert_eq!(p.len(), 1, "{p:?}");
    assert!(
        p[0].contains("Xcode の変数") && p[0].contains("eject/macos/Info.plist"),
        "{p:?}"
    );
    let p = errs(prepare(
        &edit(
            "<string>com.fandhe.egui-proxy-desktop</string>",
            "<string>com.other.app</string>",
        ),
        &build,
        &e,
    ));
    assert!(
        p.iter()
            .any(|l| l.contains("CFBundleIdentifier") && l.contains("eject/macos/Info.plist")),
        "{p:?}"
    );
    let p = errs(prepare(
        &edit(
            "<key>CFBundleExecutable</key>\n\t<string>fandhe-gallery-desktop</string>",
            "<key>CFBundleExecutable</key>\n\t<string>other</string>",
        ),
        &build,
        &e,
    ));
    assert_eq!(p.len(), 1, "{p:?}");
    assert!(
        p[0].contains("CFBundleExecutable") && p[0].contains("`other`"),
        "{p:?}"
    );
}

#[test]
fn macos_entitlements_are_not_signed_and_say_so() {
    let mut app = gallery(Os::Macos);
    let build = opts(Action::Build, Os::Macos, false);
    let e = env(Os::Macos, &[], "0");
    let note = |ops: &[Op]| {
        ops.iter()
            .any(|o| matches!(o, Op::Say(m) if m.contains("entitlements") && m.contains("ad-hoc")))
    };
    app.apple_gen
        .as_mut()
        .expect("生成済み")
        .remove("macos/App.entitlements");
    assert!(!note(&prepare(&app, &build, &e).expect("通る")));
    app.apple_gen.as_mut().expect("生成済み").insert(
        "macos/App.entitlements".into(),
        "<plist><dict/></plist>".into(),
    );
    let ops = prepare(&app, &build, &e).expect("通る");
    assert!(note(&ops), "{ops:?}");
    // 署名の引数は entitlements を含まない。
    let sign = spawns(&ops)
        .into_iter()
        .find(|s| s.stage == "codesign")
        .expect("署名する");
    assert!(
        sign.args.iter().all(|a| !a.contains("entitlements")),
        "{:?}",
        sign.args
    );
}

#[test]
fn desktop_os_defaults_to_host_and_cross_is_refused() {
    let app = gallery(Os::Macos);
    let e = env(Os::Macos, &[], "0");
    let mut o = opts(Action::Build, Os::Macos, false);
    o.os = None;
    assert!(prepare(&app, &o, &e).is_ok());
    for os in [Os::Windows, Os::Linux] {
        for action in [Action::Build, Action::Run] {
            let p = errs(prepare(&app, &opts(action, os, false), &e));
            assert_eq!(p.len(), 1);
            assert!(p[0].contains("クロスビルドの実行はできません"), "{p:?}");
        }
    }
    // ホストが対応外で --os も無ければ止まる。
    let mut e2 = e.clone();
    e2.host = None;
    assert!(errs(prepare(&app, &o, &e2))[0].contains("--os を指定"));
}

#[test]
fn desktop_without_bin_is_refused() {
    let mut app = gallery(Os::Linux);
    app.bins.clear();
    let p = errs(prepare(
        &app,
        &opts(Action::Build, Os::Linux, false),
        &env(Os::Linux, &[], "0"),
    ));
    assert!(p[0].contains("実行体（bin）がありません"), "{p:?}");
}

fn out(app: &App) -> PathBuf {
    app.target_dir.join("fandhe").join(&app.name).join("web")
}

#[test]
fn web_build_sequence_for_gallery() {
    let app = gallery(Os::Web);
    assert_eq!(app.name, "fandhe-gallery");
    assert_eq!(app.cdylib.as_deref(), Some("fandhe_gallery"));
    assert!(app.web_has_index);
    let e = full_env(&app);
    let ops = prepare(&app, &opts(Action::Build, Os::Web, false), &e).expect("通る");
    let web = out(&app);
    // 成果物の置き場の作り直しは cargo build の直後（失敗時に前回の成果物を消さない）、wasm-bindgen の前。
    assert!(matches!(&ops[0], Op::Spawn(s) if s.stage == "cargo"));
    assert_eq!(
        ops[1],
        Op::Reset {
            dir: web.clone(),
            within: app.target_dir.clone()
        }
    );
    assert!(matches!(&ops[2], Op::Spawn(s) if s.stage == "wasm-bindgen"));
    let steps = spawns(&ops);
    assert_eq!(
        steps.iter().map(|s| s.stage).collect::<Vec<_>>(),
        ["cargo", "wasm-bindgen"]
    );
    assert_eq!(
        steps[0].args,
        [
            "build",
            "--lib",
            "--target",
            "wasm32-unknown-unknown",
            "--manifest-path",
            &app.manifest.display().to_string()
        ]
    );
    let wasm = app
        .target_dir
        .join("wasm32-unknown-unknown/debug/fandhe_gallery.wasm");
    // glue は成果物の直下へ出す。
    assert_eq!(
        steps[1].args,
        [
            "--target",
            "web",
            "--out-dir",
            &web.display().to_string(),
            &wasm.display().to_string()
        ]
    );
    // gallery は web/ を持つので丸ごと写す。index.html もあるので既定ページは出さず、manifest も無い。
    assert!(ops.contains(&Op::CopyDir {
        from: app.dir.join("web"),
        to: web.clone()
    }));
    assert!(!ops.iter().any(|o| matches!(o, Op::Write { .. })));
    // gallery は background-download・background-task を通じて web.files（Service Worker）を持つ。機能のファイルとフォントを写す。
    assert_eq!(
        app.web_files.keys().collect::<Vec<_>>(),
        ["background-download-sw.js", "background-task-sw.js"]
    );
    let copies: Vec<_> = ops
        .iter()
        .filter_map(|o| match o {
            Op::Copy { to, .. } => Some(to),
            _ => None,
        })
        .collect();
    assert_eq!(
        copies,
        [
            &web.join("background-download-sw.js"),
            &web.join("background-task-sw.js"),
            &web.join("fonts/noto-sans-jp-regular.otf")
        ]
    );
    // build は配信しない。
    assert!(!ops.iter().any(|o| matches!(o, Op::Serve { .. })));
}

#[test]
fn web_release_adds_wasm_opt_and_run_serves() {
    let app = gallery(Os::Web);
    let e = full_env(&app);
    let ops = prepare(&app, &opts(Action::Run, Os::Web, true), &e).expect("通る");
    let steps = spawns(&ops);
    assert_eq!(
        steps.iter().map(|s| s.stage).collect::<Vec<_>>(),
        ["cargo", "wasm-bindgen", "wasm-opt"]
    );
    // run でも wasm は実行できないので build を使い、release は両方に伝わる。
    assert_eq!(steps[0].args[0], "build");
    assert!(steps[0].args.contains(&"--release".to_string()));
    let wasm = app
        .target_dir
        .join("wasm32-unknown-unknown/release/fandhe_gallery.wasm");
    assert!(Path::new(steps[1].args.last().expect("wasm"))
        .components()
        .eq(wasm.components()));
    assert_eq!(steps[2].args[0], "-Os");
    assert!(steps[2].args[1].ends_with("fandhe_gallery_bg.wasm"));
    // 最後が配信。
    assert_eq!(ops.last(), Some(&Op::Serve { dir: out(&app) }));
}

#[test]
fn web_without_app_index_writes_default_page_and_manifest() {
    let mut app = gallery(Os::Web);
    app.web_dir = None;
    app.web_has_index = false;
    app.font = None;
    app.web_files.clear();
    app.web_manifest = Some("{\"name\":\"x\"}".to_string());
    let e = full_env(&app);
    let ops = prepare(&app, &opts(Action::Build, Os::Web, false), &e).expect("通る");
    let web = out(&app);
    let index = ops
        .iter()
        .find_map(|o| match o {
            Op::Write { path, body, .. } if *path == web.join("index.html") => Some(body),
            _ => None,
        })
        .expect("既定の index.html");
    assert!(index.contains("id=\"fandhe-proxy-canvas\""));
    assert!(index.contains("style=\"width: 100vw; height: 100vh\""));
    assert!(index.contains("./fandhe_gallery.js"));
    assert!(index.contains("rel=\"manifest\""));
    assert!(ops.contains(&Op::Write {
        path: web.join("manifest.webmanifest"),
        within: app.target_dir.clone(),
        body: "{\"name\":\"x\"}".to_string()
    }));
    assert!(!ops
        .iter()
        .any(|o| matches!(o, Op::Copy { .. } | Op::CopyDir { .. })));
    // web/ があっても index.html が無ければ、web/ を写したうえで既定ページを足す。
    app.web_dir = Some(app.dir.join("web"));
    let ops = prepare(&app, &opts(Action::Build, Os::Web, false), &e).expect("通る");
    let copy = ops
        .iter()
        .position(|o| matches!(o, Op::CopyDir { .. }))
        .expect("写す");
    let manifest = ops
        .iter()
        .position(|o| matches!(o, Op::Write { path, .. } if path.ends_with("manifest.webmanifest")))
        .expect("manifest");
    assert!(copy < manifest, "manifest は web/ の写しより後");
}

#[test]
fn web_prerequisites_are_all_collected_one_line_each() {
    let app = gallery(Os::Web);
    let mut e = env(Os::Macos, &["rustup"], "0.2.1");
    e.installed_targets = Some(BTreeSet::new());
    let p = errs(prepare(&app, &opts(Action::Run, Os::Web, true), &e));
    // target・wasm-bindgen（無い）・wasm-opt の 3 件。配信は内蔵なので外部コマンドは要らない。
    assert_eq!(p.len(), 3, "{p:?}");
    assert!(p.iter().all(|l| !l.contains('\n')));
    assert!(p[0].contains("rustup target add wasm32-unknown-unknown"));
    assert!(p[1].contains("wasm-bindgen CLI がありません") && p[1].contains("--locked"));
    assert!(p[2].contains("wasm-opt"));
}

#[test]
fn web_prerequisite_branches() {
    let app = gallery(Os::Web);
    let lock = app
        .wasm_bindgen
        .clone()
        .expect("gallery は wasm-bindgen に依存");
    let build = opts(Action::Build, Os::Web, false);

    // 版の不一致。
    let e = env(Os::Macos, &["wasm-bindgen"], "0.0.1");
    let p = errs(prepare(&app, &build, &e));
    assert_eq!(p.len(), 1);
    assert!(p[0].contains("0.0.1") && p[0].contains(&lock) && p[0].contains("一致しません"));
    // 版を取得できない。
    let mut e = env(Os::Macos, &["wasm-bindgen"], &lock);
    e.wasm_bindgen_version = None;
    assert!(errs(prepare(&app, &build, &e))[0].contains("版を取得できません"));
    // rustup が無ければ target の検査は飛ばす。
    let mut e = env(Os::Macos, &["wasm-bindgen"], &lock);
    e.installed_targets = None;
    assert!(prepare(&app, &build, &e).is_ok());
    // build は wasm-opt を要求しない。
    let e = env(Os::Macos, &["wasm-bindgen"], &lock);
    assert!(prepare(&app, &build, &e).is_ok());
    // cdylib が無い。
    let mut no_lib = app.clone();
    no_lib.cdylib = None;
    let e = env(Os::Macos, &["wasm-bindgen"], &lock);
    assert!(errs(prepare(&no_lib, &build, &e))[0].contains("cdylib"));
}

#[test]
fn errors_do_not_leak_environment_values() {
    let app = gallery(Os::Web);
    let mut e = env(Os::Macos, &[], "0.0.1");
    e.installed_targets = Some(BTreeSet::new());
    let mut all = errs(prepare(&app, &opts(Action::Run, Os::Web, true), &e));
    let mut d = env(Os::Macos, &[], "0");
    d.host = Some(Os::Macos);
    all.extend(errs(prepare(
        &app,
        &opts(Action::Build, Os::Linux, false),
        &d,
    )));
    assert!(!all.is_empty());
    assert!(all.iter().all(|l| !l.contains(SECRET)), "{all:?}");
}

#[test]
fn execute_reports_only_the_failed_stage() {
    let op = |program: &str| {
        vec![Op::Spawn(Step {
            stage: "cargo",
            program: program.into(),
            args: vec!["--secret-arg-9c1".to_string()],
            env: vec![],
        })]
    };
    let e = execute(&op("false")).expect_err("失敗");
    assert!(e.contains("cargo の段が失敗しました"), "{e}");
    assert!(!e.contains("secret-arg"));
    let e = execute(&op("/nonexistent-fandhe-cmd")).expect_err("起動できない");
    assert!(
        e.contains("cargo の段を起動できません") && !e.contains("secret-arg"),
        "{e}"
    );
    assert!(execute(&op("true")).is_ok());
}

// ---- load_app（実 cargo を通す。workspace 外の単独アプリ）----

/// 依存なしの単独アプリ（`[workspace]` を自分で持つ）を作り、その Cargo.toml を返す。
fn standalone(tag: &str, extra_toml: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("run-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src")).expect("作成");
    std::fs::write(
        root.join("Cargo.toml"),
        format!(
            "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
             [lib]\ncrate-type = [\"cdylib\", \"rlib\"]\n\n\
             [[bin]]\nname = \"my-app-desktop\"\npath = \"src/main.rs\"\n\n[workspace]\n\n{extra_toml}"
        ),
    )
    .expect("書き込み");
    std::fs::write(root.join("src/lib.rs"), "").expect("書き込み");
    std::fs::write(root.join("src/main.rs"), "fn main() {}\n").expect("書き込み");
    root.join("Cargo.toml")
}

fn load(m: &Path, os: Os) -> Result<App, Vec<String>> {
    let o = Options {
        action: Action::Build,
        os: Some(os),
        release: false,
        manifest: Some(m.to_path_buf()),
        device: false,
        publish: false,
        version_code: None,
    };
    load_app(&o, os)
}

#[test]
fn load_app_reads_a_standalone_app() {
    let m = standalone("plain", "");
    for os in [Os::Macos, Os::Web] {
        let app = load(&m, os).unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(app.name, "my-app");
        assert_eq!(app.cdylib.as_deref(), Some("my_app"));
        assert_eq!(app.bins, ["my-app-desktop"]);
        // 依存が無いので wasm-bindgen もフォントも web/ も manifest も無い。
        assert_eq!(app.wasm_bindgen, None);
        assert!(app.font.is_none() && app.web_dir.is_none() && app.web_manifest.is_none());
        assert!(!app.web_has_index);
        assert!(app
            .manifest
            .components()
            .eq(m.canonicalize().expect("実在").components()));
        assert!(app.target_dir.is_absolute());
    }
}

#[test]
fn load_app_finds_web_dir_and_generates_manifest_only_when_declared() {
    let m = standalone(
        "webcfg",
        "[package.metadata.fandhe-app.web]\nmanifest = \"web.json\"\n",
    );
    let root = m.parent().expect("親");
    std::fs::write(root.join("web.json"), "{\"name\": \"My App\"}").expect("書き込み");
    std::fs::create_dir_all(root.join("web")).expect("作成");
    std::fs::write(root.join("web/index.html"), "<html></html>").expect("書き込み");
    let app = load(&m, Os::Web).unwrap_or_else(|e| panic!("{e:?}"));
    assert!(app.web_has_index);
    assert!(app
        .web_dir
        .as_deref()
        .is_some_and(|d| d.components().eq(root
            .canonicalize()
            .expect("実在")
            .join("web")
            .components())));
    let body = app.web_manifest.expect("fandhe-app.web があるので出す");
    assert!(body.contains("My App"), "{body}");
    // デスクトップでは調べない。
    assert!(load(&m, Os::Macos).expect("通る").web_manifest.is_none());
    // テーブル以外は gen と同じくエラー。
    let bad = standalone(
        "webbad",
        "[package.metadata.fandhe-app]\nweb = \"web.json\"\n",
    );
    let e = load(&bad, Os::Web).expect_err("拒否").join("\n");
    assert!(e.contains("web"), "{e}");
}

#[cfg(unix)]
#[test]
fn symlinked_index_html_counts_as_missing() {
    let m = standalone("indexlink", "");
    let root = m.parent().expect("親");
    std::fs::create_dir_all(root.join("web")).expect("作成");
    std::fs::write(root.join("real.html"), "x").expect("書き込み");
    std::os::unix::fs::symlink(root.join("real.html"), root.join("web/index.html")).expect("link");
    let app = load(&m, Os::Web).unwrap_or_else(|e| panic!("{e:?}"));
    assert!(app.web_dir.is_some());
    assert!(
        !app.web_has_index,
        "symlink は写されないので既定ページへ倒す"
    );
}

/// 作り物の `fandhe-fonts`（フォントの置き場だけ持つ）に path で依存する単独アプリ。
fn app_with_font(tag: &str) -> PathBuf {
    let fonts = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("run-{tag}-fonts"));
    let _ = std::fs::remove_dir_all(&fonts);
    std::fs::create_dir_all(fonts.join("src")).expect("作成");
    std::fs::create_dir_all(fonts.join("assets")).expect("作成");
    std::fs::write(fonts.join("src/lib.rs"), "").expect("書き込み");
    std::fs::write(fonts.join("assets/NotoSansJP-Regular.otf"), "font").expect("書き込み");
    std::fs::write(
        fonts.join("Cargo.toml"),
        "[package]\nname = \"fandhe-fonts\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n[workspace]\n",
    )
    .expect("書き込み");
    standalone(
        tag,
        &format!(
            "[dependencies]\nfandhe-fonts = {{ path = {:?} }}\n",
            fonts.display().to_string()
        ),
    )
}

#[test]
fn font_colliding_with_the_app_web_dir_is_refused() {
    let m = app_with_font("fontclash");
    let web = m.parent().expect("親").join("web");
    std::fs::create_dir_all(web.join("fonts")).expect("作成");
    // fonts/ があっても同名が無ければ通る。
    assert!(load(&m, Os::Web)
        .unwrap_or_else(|e| panic!("{e:?}"))
        .font
        .is_some());
    std::fs::write(web.join("fonts/noto-sans-jp-regular.otf"), "app").expect("書き込み");
    let p = load(&m, Os::Web).expect_err("拒否");
    assert_eq!(p.len(), 1, "{p:?}");
    assert!(
        p[0].contains("fandhe-fonts とアプリの web/fonts/noto-sans-jp-regular.otf の両方"),
        "{p:?}"
    );
}

/// `copy_dir` は symlink を写さないので、末尾・途中のどちらが symlink でも成果物では衝突しない。
#[cfg(unix)]
#[test]
fn symlinked_font_path_in_the_app_web_dir_is_not_a_collision() {
    let m = app_with_font("fontlink");
    let passes = |m: &Path| {
        let app = load(m, Os::Web).unwrap_or_else(|e| panic!("{e:?}"));
        assert!(app.font.is_some());
        prepare(&app, &opts(Action::Build, Os::Web, false), &full_env(&app)).expect("通る");
    };
    let root = m.parent().expect("親");
    let web = root.join("web");
    let real = root.join("real-fonts");
    std::fs::create_dir_all(&real).expect("作成");
    std::fs::write(real.join("noto-sans-jp-regular.otf"), "x").expect("書き込み");
    // 末尾が symlink。
    std::fs::create_dir_all(web.join("fonts")).expect("作成");
    std::os::unix::fs::symlink(
        real.join("noto-sans-jp-regular.otf"),
        web.join("fonts/noto-sans-jp-regular.otf"),
    )
    .expect("link");
    passes(&m);
    // 途中の fonts/ が symlink。
    std::fs::remove_dir_all(web.join("fonts")).expect("削除");
    std::os::unix::fs::symlink(&real, web.join("fonts")).expect("link");
    passes(&m);
}

/// `web.files` を宣言する機能 crate `fandhe-cap-<id>` を `caps/cap-<id>` に作り、写すファイルを置く。
fn web_cap(caps: &Path, id: &str, files: &[&str]) -> PathBuf {
    let d = caps.join(format!("cap-{id}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("src")).expect("作成");
    std::fs::write(d.join("src/lib.rs"), "").expect("書き込み");
    let list: Vec<String> = files.iter().map(|f| format!("\"{f}\"")).collect();
    std::fs::write(
        d.join("Cargo.toml"),
        format!(
            "[package]\nname = \"fandhe-cap-{id}\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n[workspace]\n\n\
             [package.metadata.fandhe]\nid = \"{id}\"\n[package.metadata.fandhe.web]\nfiles = [{}]\n",
            list.join(", ")
        ),
    )
    .expect("書き込み");
    for f in files {
        let p = d.join(f);
        std::fs::create_dir_all(p.parent().expect("親")).expect("作成");
        std::fs::write(&p, format!("// {id}")).expect("書き込み");
    }
    d
}

/// 機能 crate（`run-<tag>-caps/cap-<id>`）への path 依存を持つ単独アプリ。戻りは (アプリの Cargo.toml, 機能 crate の置き場)。
fn app_with_caps(tag: &str, ids: &[&str]) -> (PathBuf, PathBuf) {
    let deps: String = ids
        .iter()
        .map(|id| format!("fandhe-cap-{id} = {{ path = \"../run-{tag}-caps/cap-{id}\" }}\n"))
        .collect();
    let m = standalone(tag, &format!("[dependencies]\n{deps}"));
    let caps = m
        .parent()
        .and_then(Path::parent)
        .expect("親")
        .join(format!("run-{tag}-caps"));
    let _ = std::fs::remove_dir_all(&caps);
    (m, caps)
}

#[test]
fn web_files_of_reached_features_are_copied_to_the_output_root() {
    let (m, caps) = app_with_caps("webfiles", &["sw"]);
    let toml = std::fs::read_to_string(&m).expect("読む");
    // dev-dependency の機能は cargo metadata の packages に出るが、成果物には届かないので写さない。
    std::fs::write(
        &m,
        format!(
            "{toml}\n[dev-dependencies]\nfandhe-cap-unused = {{ path = \"../run-webfiles-caps/cap-unused\" }}\n"
        ),
    )
    .expect("書き込み");
    let d = web_cap(&caps, "sw", &["web/sw-worker.js"]);
    web_cap(&caps, "unused", &["web/unused-worker.js"]);
    let app = load(&m, Os::Web).unwrap_or_else(|e| panic!("{e:?}"));
    let src = d.join("web/sw-worker.js").canonicalize().expect("実在");
    assert_eq!(
        app.web_files.iter().collect::<Vec<_>>(),
        [(&"sw-worker.js".to_string(), &src)]
    );
    // デスクトップでは調べない。
    assert!(load(&m, Os::Macos).expect("通る").web_files.is_empty());
    let e = full_env(&app);
    let ops = prepare(&app, &opts(Action::Build, Os::Web, false), &e).expect("通る");
    let web = out(&app);
    assert!(ops.contains(&Op::Copy {
        from: src,
        to: web.join("sw-worker.js"),
        within: app.target_dir.clone()
    }));
}

#[test]
fn web_files_colliding_with_the_app_or_another_feature_are_refused() {
    let (m, caps) = app_with_caps("webclash", &["sw", "sw-x"]);
    web_cap(&caps, "sw", &["web/sw-x-worker.js", "web/sw-page.js"]);
    // `sw-x-` で始まる名前は `sw-` でも始まるので、機能どうしでも重なりうる。
    web_cap(&caps, "sw-x", &["web/sw-x-worker.js"]);
    let root = m.parent().expect("親");
    std::fs::create_dir_all(root.join("web")).expect("作成");
    std::fs::write(root.join("web/sw-page.js"), "app").expect("書き込み");
    let e = load(&m, Os::Web).expect_err("衝突で止まる");
    assert_eq!(e.len(), 2, "{e:?}");
    let all = e.join("\n");
    assert!(
        all.contains("`sw-x-worker.js` が機能 sw と機能 sw-x の両方"),
        "{all}"
    );
    assert!(
        all.contains("`sw-page.js` が機能 sw とアプリの web/sw-page.js の両方"),
        "{all}"
    );
    // アプリのファイルは書き換えない（load_app は読むだけ）。
    assert_eq!(
        std::fs::read_to_string(root.join("web/sw-page.js")).expect("読む"),
        "app"
    );
}

#[cfg(unix)]
#[test]
fn web_files_escaping_the_crate_through_symlinks_are_refused() {
    let (m, caps) = app_with_caps("webescape", &["sw"]);
    let d = web_cap(&caps, "sw", &[]);
    let outside = caps.join("secret.js");
    std::fs::write(&outside, "secret").expect("書き込み");
    std::fs::create_dir_all(d.join("web")).expect("作成");
    std::os::unix::fs::symlink(&outside, d.join("web/sw-worker.js")).expect("link");
    let toml = std::fs::read_to_string(d.join("Cargo.toml")).expect("読む");
    std::fs::write(
        d.join("Cargo.toml"),
        toml.replace("files = []", "files = [\"web/sw-worker.js\"]"),
    )
    .expect("書き込み");
    let e = load(&m, Os::Web)
        .expect_err("外を指すので止まる")
        .join("\n");
    assert!(
        e.contains("web.files[0]") && e.contains("crate の外"),
        "{e}"
    );
}

// ---- execute のファイル操作 ----

fn scratch(tag: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("run-exec-{tag}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("作成");
    d
}

#[test]
fn execute_writes_copies_and_recreates_directories() {
    let t = scratch("ops");
    let src = t.join("src");
    std::fs::create_dir_all(src.join("sub")).expect("作成");
    std::fs::write(src.join("a.txt"), "a").expect("書き込み");
    std::fs::write(src.join("sub/b.txt"), "b").expect("書き込み");
    let out = t.join("target/fandhe/app/web");
    std::fs::create_dir_all(&out).expect("作成");
    std::fs::write(out.join("stale.txt"), "old").expect("書き込み");
    execute(&[
        Op::Reset {
            dir: out.clone(),
            within: t.join("target"),
        },
        Op::CopyDir {
            from: src.clone(),
            to: out.clone(),
        },
        Op::Write {
            path: out.join("deep/w.txt"),
            within: t.join("target"),
            body: "w".into(),
        },
        Op::Copy {
            from: src.join("a.txt"),
            to: out.join("c/a2.txt"),
            within: t.join("target"),
        },
    ])
    .expect("通る");
    let read = |p: &str| std::fs::read_to_string(out.join(p)).expect(p);
    assert_eq!(read("a.txt"), "a");
    assert_eq!(read("sub/b.txt"), "b");
    assert_eq!(read("deep/w.txt"), "w");
    assert_eq!(read("c/a2.txt"), "a");
    assert!(
        !out.join("stale.txt").exists(),
        "作り直しで古いファイルは消える"
    );
}

#[test]
fn reset_refuses_paths_outside_or_through_symlinks() {
    let t = scratch("reset");
    let within = t.join("target");
    std::fs::create_dir_all(&within).expect("作成");
    // 配下ではない・within そのもの。
    for dir in [t.join("other"), within.clone()] {
        let e = execute(&[Op::Reset {
            dir: dir.clone(),
            within: within.clone(),
        }])
        .expect_err("拒否");
        assert!(e.contains("配下ではない"), "{e}");
    }
    // `..` を含み字句上だけ配下に見える形は、外のディレクトリを消さずに拒否する。
    let victim = t.join("victim");
    std::fs::create_dir_all(&victim).expect("作成");
    std::fs::write(victim.join("keep.txt"), "k").expect("書き込み");
    let e = execute(&[Op::Reset {
        dir: within.join("../victim"),
        within: within.clone(),
    }])
    .expect_err("`..` は拒否");
    assert!(e.contains("配下ではない"), "{e}");
    assert!(victim.join("keep.txt").exists());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&victim, within.join("fandhe")).expect("link");
        let e = execute(&[Op::Reset {
            dir: within.join("fandhe/app/web"),
            within: within.clone(),
        }])
        .expect_err("symlink は拒否");
        assert!(e.contains("symlink"), "{e}");
        assert!(victim.join("keep.txt").exists());
    }
}

#[test]
fn copy_dir_skips_symlinks() {
    let t = scratch("copy-link");
    let src = t.join("src");
    std::fs::create_dir_all(&src).expect("作成");
    std::fs::write(src.join("real.txt"), "r").expect("書き込み");
    #[cfg(unix)]
    {
        std::fs::write(t.join("secret.txt"), "s").expect("書き込み");
        std::os::unix::fs::symlink(t.join("secret.txt"), src.join("link.txt")).expect("link");
    }
    execute(&[Op::CopyDir {
        from: src,
        to: t.join("dst"),
    }])
    .expect("通る");
    assert!(t.join("dst/real.txt").is_file());
    assert!(!t.join("dst/link.txt").exists());
}

#[test]
fn web_finds_font_even_when_fonts_crate_is_not_a_wasm_dependency() {
    // 描画層と同じく wasm32 以外でだけ依存する形（利用者のアプリが描画層経由で持つ形）。
    let fonts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fandhe-fonts");
    let m = standalone(
        "fontdep",
        &format!(
            "[target.'cfg(not(target_arch = \"wasm32\"))'.dependencies]\n\
             fandhe-fonts = {{ path = {:?} }}\n",
            fonts.canonicalize().expect("実在")
        ),
    );
    let app = load(&m, Os::Web).unwrap_or_else(|e| panic!("{e:?}"));
    assert!(
        app.font.as_deref().is_some_and(Path::is_file),
        "{:?}",
        app.font
    );
}

#[cfg(unix)]
#[test]
fn symlinked_web_dir_is_ignored_and_not_copied() {
    let m = standalone("weblink", "");
    let root = m.parent().expect("親");
    let outside = root.join("private");
    std::fs::create_dir_all(&outside).expect("作成");
    std::fs::write(outside.join("secret.txt"), "s").expect("書き込み");
    std::fs::write(outside.join("index.html"), "x").expect("書き込み");
    std::os::unix::fs::symlink(&outside, root.join("web")).expect("link");
    let app = load(&m, Os::Web).unwrap_or_else(|e| panic!("{e:?}"));
    assert!(app.web_dir.is_none(), "symlink の web/ は採らない");
    assert!(
        !app.web_has_index,
        "採らない web/ の index.html は数えず、既定ページを出す"
    );
    // 実行器も入口で拒否する。
    let t = scratch("copy-root-link");
    let e = execute(&[Op::CopyDir {
        from: root.join("web"),
        to: t.join("dst"),
    }])
    .expect_err("拒否");
    assert!(e.contains("symlink"), "{e}");
    assert!(!t.join("dst/secret.txt").exists());
}

// ---- Android ----

const KEYSTORE: &str = "/ks/secret-keystore-4d1.jks";
const ALL_TRIPLES: [&str; 4] = [
    "aarch64-linux-android",
    "armv7-linux-androideabi",
    "x86_64-linux-android",
    "i686-linux-android",
];

fn android_opts(action: Action, release: bool) -> Options {
    opts(action, Os::Android, release)
}

/// すべてそろった Android 環境。端末は 1 台（x86_64）。署名の変数は release のテストだけ足す。
fn aenv(signed: bool) -> Env {
    let mut e = env(Os::Macos, &["cargo-ndk", "gradle", "adb"], "0");
    e.installed_targets = Some(ALL_TRIPLES.iter().map(|s| s.to_string()).collect());
    e.android = AndroidEnv {
        sdk: true,
        ndk: true,
        jdk: true,
        devices: vec!["emulator-5554".into()],
        serial_env: None,
        device_abi: Some("x86_64".into()),
        signing: if signed {
            [
                "FANDHE_ANDROID_KEYSTORE",
                "FANDHE_ANDROID_KEYSTORE_PASSWORD",
                "FANDHE_ANDROID_KEY_ALIAS",
            ]
            .map(String::from)
            .into()
        } else {
            BTreeSet::new()
        },
        keystore: signed.then(|| PathBuf::from(KEYSTORE)),
        keystore_file: signed,
        play_credentials: None,
        play_credentials_file: false,
    };
    e
}

fn shell(app: &App) -> PathBuf {
    app.target_dir
        .join("fandhe")
        .join(&app.name)
        .join("android")
}

fn written<'a>(ops: &'a [Op], rel: &str, shell: &Path) -> &'a str {
    ops.iter()
        .find_map(|o| match o {
            Op::Write { path, body, .. } if *path == shell.join(rel) => Some(body.as_str()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{rel} を書く手順がありません"))
}

#[test]
fn android_build_sequence_for_gallery() {
    let app = gallery(Os::Android);
    assert_eq!(app.application_id.as_deref(), Some("com.fandhe.androidapp"));
    let ops = prepare(&app, &android_opts(Action::Build, false), &aenv(false)).expect("通る");
    let sh = shell(&app);
    let jni = sh.join("app/src/main/jniLibs");
    // 前回の重ね置きの削除（app/src の外のファイルは Reset で消えない。控えが gen/ を指しても後の Gen が書き直すよう先頭）
    // → gen（Android の分だけ。出力先は殻の下で、アプリの gen/ ではない）→ app/src の作り直し → 殻の書き出し → cargo-ndk → gradle。
    assert_eq!(
        ops[0],
        Op::Prune {
            dir: sh.clone(),
            within: app.target_dir.clone()
        }
    );
    assert!(
        matches!(&ops[1], Op::Gen { dir, within, files } if *dir == sh.join("gen") && *within == app.target_dir && files.contains_key("android/fandhe.gradle") && !files.keys().any(|k| k.starts_with("ios/")))
    );
    assert_ne!(sh.join("gen"), app.dir.join("gen"));
    assert_eq!(
        ops[2],
        Op::Reset {
            dir: sh.join("app/src"),
            within: app.target_dir.clone()
        }
    );
    assert!(ops[3..ops.len() - 3]
        .iter()
        .all(|o| matches!(o, Op::Write { path, within, .. } if path.starts_with(&sh) && *within == app.target_dir)));
    let steps = spawns(&ops);
    assert_eq!(
        steps.iter().map(|s| s.stage).collect::<Vec<_>>(),
        ["cargo-ndk", "gradle"]
    );
    assert_eq!(
        steps[0].args,
        [
            "ndk",
            "-t",
            "arm64-v8a",
            "-t",
            "armeabi-v7a",
            "-t",
            "x86_64",
            "--platform",
            "24",
            "-o",
            &jni.display().to_string(),
            "build",
            "--lib",
            "--manifest-path",
            &app.manifest.display().to_string()
        ]
    );
    assert_eq!(
        steps[1].args,
        [
            "-p",
            &sh.display().to_string(),
            ":app:assembleDebug",
            "--console=plain"
        ]
    );
    assert!(steps[1].env.is_empty());
    // 殻の中身の要点。
    let app_gradle = written(&ops, "app/build.gradle.kts", &sh);
    assert!(app_gradle.contains("applicationId = \"com.fandhe.androidapp\""));
    // gen の出力は殻のルートからの相対パスで参照する（絶対パスだと eject で持ち出した殻が target の場所に縛られる）。
    assert!(app_gradle.contains("apply(from = \"../gen/android/fandhe.gradle\")"));
    assert!(!app_gradle.contains(&app.target_dir.display().to_string()));
    let main = written(
        &ops,
        "app/src/main/java/com/fandhe/platform/MainActivity.java",
        &sh,
    );
    assert!(
        main.contains("extends GameActivity")
            && main.contains("System.loadLibrary(FandheLibrary.NAME)")
    );
    assert!(
        written(&ops, "app/src/main/AndroidManifest.xml", &sh).contains("@style/FandheAppTheme")
    );
}

#[test]
fn android_run_uses_the_device_abi_and_starts_the_activity() {
    let app = gallery(Os::Android);
    let ops = prepare(&app, &android_opts(Action::Run, false), &aenv(false)).expect("通る");
    let steps = spawns(&ops);
    assert_eq!(
        steps.iter().map(|s| s.stage).collect::<Vec<_>>(),
        [
            "cargo-ndk",
            "gradle",
            "adb-install",
            "adb-start",
            "adb-check"
        ]
    );
    let ndk = &steps[0].args;
    assert_eq!(ndk.iter().filter(|a| *a == "-t").count(), 1);
    assert!(ndk.windows(2).any(|w| w == ["-t", "x86_64"]));
    let apk = shell(&app).join("app/build/outputs/apk/debug/app-debug.apk");
    assert_eq!(
        steps[2].args,
        [
            "-s",
            "emulator-5554",
            "install",
            "-r",
            &apk.display().to_string()
        ]
    );
    assert_eq!(
        steps[3].args,
        [
            "-s",
            "emulator-5554",
            "shell",
            "am",
            "start",
            "-W",
            "-n",
            "com.fandhe.androidapp/com.fandhe.platform.MainActivity"
        ]
    );
    assert_eq!(
        steps[4].args,
        [
            "-s",
            "emulator-5554",
            "shell",
            "pidof",
            "com.fandhe.androidapp"
        ]
    );
    // ANDROID_SERIAL があればそれを使う（複数台でも通る）。
    let mut e = aenv(false);
    e.android.devices = vec!["a1".into(), "b2".into()];
    e.android.serial_env = Some("b2".into());
    let ops = prepare(&app, &android_opts(Action::Run, false), &e).expect("通る");
    assert!(spawns(&ops)[2]
        .args
        .starts_with(&["-s".to_string(), "b2".to_string()]));
}

#[test]
fn android_release_requires_signing_and_passes_only_the_keystore_path() {
    let app = gallery(Os::Android);
    // build --release は .aab、run --release は .apk。パスワードは載せず keystore だけ絶対パスで上書きする。
    let ops = prepare(&app, &android_opts(Action::Build, true), &aenv(true)).expect("通る");
    let steps = spawns(&ops);
    assert!(steps[0].args.contains(&"--release".to_string()));
    assert_eq!(steps[1].args[2], ":app:bundleRelease");
    assert_eq!(
        steps[1].env,
        [("FANDHE_ANDROID_KEYSTORE".to_string(), KEYSTORE.into())]
    );
    let ops = prepare(&app, &android_opts(Action::Run, true), &aenv(true)).expect("通る");
    assert_eq!(spawns(&ops)[1].args[2], ":app:assembleRelease");
    // 署名の殻は環境変数だけを読み、値を持たない。
    let g = written(&ops, "app/build.gradle.kts", &shell(&app));
    assert!(
        g.contains("System.getenv(\"FANDHE_ANDROID_KEYSTORE_PASSWORD\")") && !g.contains(KEYSTORE)
    );
    // 1 つでも欠ければ、欠けた名前だけを挙げて止まる（値は出さない）。
    for missing in [
        "FANDHE_ANDROID_KEYSTORE",
        "FANDHE_ANDROID_KEYSTORE_PASSWORD",
        "FANDHE_ANDROID_KEY_ALIAS",
    ] {
        let mut e = aenv(true);
        e.android.signing.remove(missing);
        let p = errs(prepare(&app, &android_opts(Action::Build, true), &e));
        assert_eq!(p.len(), 1, "{p:?}");
        assert!(p[0].contains(missing) && !p[0].contains(KEYSTORE), "{p:?}");
    }
    // debug は署名なしで通る。
    assert!(prepare(&app, &android_opts(Action::Build, false), &aenv(false)).is_ok());
}

#[test]
fn android_prerequisites_are_all_collected_one_line_each() {
    let mut app = gallery(Os::Android);
    app.cdylib = None;
    app.application_id = None;
    let mut e = env(Os::Macos, &[], "0");
    e.installed_targets = Some(BTreeSet::new());
    let p = errs(prepare(&app, &android_opts(Action::Build, true), &e));
    // cdylib・application-id・SDK・NDK・cargo-ndk・gradle・JDK・target 3 つ・署名。
    assert_eq!(p.len(), 11, "{p:?}");
    for want in [
        "cdylib",
        "applicationId",
        "ANDROID_HOME",
        "ANDROID_NDK_HOME",
        "cargo-ndk",
        "gradle",
        "JDK",
        "--release",
    ] {
        assert!(p.iter().any(|l| l.contains(want)), "{want}: {p:?}");
    }
    assert_eq!(
        p.iter().filter(|l| l.contains("rustup target add")).count(),
        3
    );
    // run は adb と端末も要る。
    let p = errs(prepare(&app, &android_opts(Action::Run, false), &e));
    assert!(p.iter().any(|l| l.starts_with("adb がありません")), "{p:?}");
    assert!(p.iter().any(|l| l.contains("端末がありません")), "{p:?}");
}

/// JDK の有無は、偽の `gradle`・`java` を PATH の先頭に置いて差し替える。
#[cfg(unix)]
#[test]
fn android_missing_jdk_stops_before_the_build() {
    use std::os::unix::fs::PermissionsExt;
    let d = scratch("jdk");
    let script = |rel: &str, body: &str| {
        let p = d.join(rel);
        std::fs::create_dir_all(p.parent().expect("親")).expect("作成");
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).expect("書き込み");
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).expect("権限");
    };
    // macOS の `/usr/bin/java` と同じく、あるが失敗する。
    script("stub/java", "exit 1");
    script("jdk/bin/java", "exit 0");
    // Gradle の起動スクリプトと同じく `JAVA_HOME` を先に使う。
    script(
        "gradle/gradle",
        r#"exec "${JAVA_HOME:+$JAVA_HOME/bin/}java" -version"#,
    );
    // Homebrew の gradle と同じく、自分の JDK で動く。
    script("brew/gradle", "exit 0");
    let jdk_missing = |dirs: &[&str], java_home: Option<&str>| {
        let path = std::env::var_os("PATH").unwrap_or_default();
        // 手元の Gradle は外し、`dirs` に置いたものだけを見せる。
        let rest = std::env::split_paths(&path).filter(|p| !p.join("gradle").is_file());
        let path = std::env::join_paths(dirs.iter().map(|p| d.join(p)).chain(rest)).expect("PATH");
        let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_cargo-fandhe"));
        c.args(["build", "--os", "android", "--manifest-path"])
            .arg(gallery_manifest())
            .env("PATH", path)
            // SDK の不足で必ず止め、ビルドを始めさせない。
            .env_remove("ANDROID_HOME")
            .env_remove("ANDROID_SDK_ROOT")
            .env_remove("JAVA_HOME");
        if let Some(h) = java_home {
            c.env("JAVA_HOME", d.join(h));
        }
        let o = c.output().expect("起動");
        let err = String::from_utf8_lossy(&o.stderr).into_owned();
        assert_eq!(o.status.code(), Some(1), "{err}");
        assert!(err.contains("Android SDK が見つかりません"), "{err}");
        err.lines()
            .filter(|l| l.contains("JDK がありません"))
            .count()
    };
    assert_eq!(jdk_missing(&["gradle", "stub"], None), 1);
    assert_eq!(jdk_missing(&["gradle", "stub"], Some("jdk")), 0);
    assert_eq!(jdk_missing(&["gradle", "jdk/bin"], None), 0);
    assert_eq!(jdk_missing(&["brew", "stub"], None), 0);
    // Gradle も無いとき。
    assert_eq!(jdk_missing(&["stub"], None), 1);
    assert_eq!(jdk_missing(&["stub"], Some("jdk")), 0);
    assert_eq!(jdk_missing(&["jdk/bin"], None), 0);
}

#[test]
fn android_device_selection_branches() {
    let app = gallery(Os::Android);
    let run = android_opts(Action::Run, false);
    let with = |f: &dyn Fn(&mut AndroidEnv)| {
        let mut e = aenv(false);
        f(&mut e.android);
        errs(prepare(&app, &run, &e))
    };
    let p = with(&|a| a.devices.clear());
    assert!(p.len() == 1 && p[0].contains("端末がありません"), "{p:?}");
    let p = with(&|a| a.devices = vec!["a".into(), "b".into()]);
    assert!(p.len() == 1 && p[0].contains("ANDROID_SERIAL"), "{p:?}");
    let p = with(&|a| a.serial_env = Some("zzz".into()));
    assert!(
        p.len() == 1 && p[0].contains("見つかりません") && !p[0].contains("zzz"),
        "{p:?}"
    );
    let p = with(&|a| a.device_abi = None);
    assert!(p.len() == 1 && p[0].contains("ABI"), "{p:?}");
    let p = with(&|a| a.device_abi = Some("mips".into()));
    assert!(p.len() == 1 && p[0].contains("対応していません"), "{p:?}");
    // 端末の ABI の target だけが要る。
    let mut e = aenv(false);
    e.installed_targets = Some(BTreeSet::from(["aarch64-linux-android".to_string()]));
    let p = errs(prepare(&app, &run, &e));
    assert!(
        p.len() == 1 && p[0].contains("x86_64-linux-android"),
        "{p:?}"
    );
    // rustup が無ければ target は検査しない。
    e.installed_targets = None;
    assert!(prepare(&app, &run, &e).is_ok());
    // build は端末を見ない。
    let mut e = aenv(false);
    e.android.devices.clear();
    e.commands.remove("adb");
    assert!(prepare(&app, &android_opts(Action::Build, false), &e).is_ok());
}

#[test]
fn android_errors_do_not_leak_environment_values() {
    let app = gallery(Os::Android);
    let mut e = aenv(true);
    e.android.signing.remove("FANDHE_ANDROID_KEY_ALIAS");
    e.android.devices.clear();
    e.android.serial_env = Some("serial-secret-77".into());
    e.commands.clear();
    let all = errs(prepare(&app, &android_opts(Action::Run, true), &e));
    assert!(all.len() > 3);
    assert!(
        all.iter().all(|l| !l.contains(SECRET)
            && !l.contains(KEYSTORE)
            && !l.contains("serial-secret-77")),
        "{all:?}"
    );
}

#[test]
fn android_shell_versions_match_versions_env_and_platforms_android() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let read =
        |p: &str| std::fs::read_to_string(root.join(p)).unwrap_or_else(|e| panic!("{p}: {e}"));
    let versions = read("scripts/android/versions.env");
    let var = |k: &str| {
        versions
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{k}=")))
            .map(|v| v.trim_matches('"').to_string())
            .unwrap_or_else(|| panic!("{k} がありません"))
    };
    let app = gallery(Os::Android);
    let ops = prepare(&app, &android_opts(Action::Build, false), &aenv(false)).expect("通る");
    let sh = shell(&app);
    let app_gradle = written(&ops, "app/build.gradle.kts", &sh);
    let root_gradle = written(&ops, "build.gradle.kts", &sh);
    let sdk = var("PLATFORM_PACKAGE")
        .trim_start_matches("platforms;android-")
        .to_string();
    let tools = var("BUILD_TOOLS_PACKAGE")
        .trim_start_matches("build-tools;")
        .to_string();
    let min = var("ANDROID_MIN_API");
    let agp = var("AGP_VERSION");
    // Google Play が受け付ける targetSdk の下限。下回る .aab は内部テストにも上げられない。
    assert!(
        sdk.parse::<u32>().expect("API レベル") >= 36,
        "targetSdk {sdk}"
    );
    assert!(app_gradle.contains(&format!("compileSdk = {sdk}\n")));
    assert!(app_gradle.contains(&format!("targetSdk = {sdk}\n")));
    assert!(app_gradle.contains(&format!("buildToolsVersion = \"{tools}\"")));
    assert!(app_gradle.contains(&format!("minSdk = {min}\n")));
    assert!(root_gradle.contains(&format!("version \"{agp}\"")));
    assert!(spawns(&ops)[0]
        .args
        .windows(2)
        .any(|w| w == ["--platform", min.as_str()]));
    // platforms/android の殻と同じ値。
    let pa = read("platforms/android/app/build.gradle.kts");
    for want in [
        format!("compileSdk = {sdk}\n"),
        format!("targetSdk = {sdk}\n"),
        format!("buildToolsVersion = \"{tools}\""),
        format!("minSdk = {min}\n"),
        "applicationId = \"com.fandhe.androidapp\"".to_string(),
        "JavaVersion.VERSION_17".to_string(),
    ] {
        assert!(pa.contains(&want), "platforms/android: {want}");
        assert!(app_gradle.contains(&want), "殻: {want}");
    }
    assert!(read("platforms/android/build.gradle.kts").contains(&format!("version \"{agp}\"")));
    // abiFilters と同じ 3 ABI。
    assert!(pa.contains("arm64-v8a,armeabi-v7a,x86_64"));
}

/// release は R8 で縮小し、Log.d・Log.v を消す（GameTextInput が入力欄の文字列を出すため、#2003）。
/// 生成する殻とカタログの殻が同じ規則を使う。
#[test]
fn release_strips_debug_logs_in_both_shells() {
    let app = gallery(Os::Android);
    let ops = prepare(&app, &android_opts(Action::Build, true), &aenv(true)).expect("通る");
    let sh = shell(&app);
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let read =
        |p: &str| std::fs::read_to_string(root.join(p)).unwrap_or_else(|e| panic!("{p}: {e}"));
    let rules = written(&ops, "app/proguard-rules.pro", &sh);
    assert_eq!(rules, read("platforms/android/app/proguard-rules.pro"));
    let strip = "-assumenosideeffects class android.util.Log {\n    public static int d(...);\n    public static int v(...);\n}";
    assert!(rules.contains(strip), "{rules}");
    // JNI が名前で引く先は消さず、名前も変えない。ほかは縮小する（全部を残す規則に戻さない）。
    for keep in [
        "-keep class com.fandhe.platform.** { *; }\n",
        "-keep class com.google.androidgamesdk.** { *; }\n",
        "-dontobfuscate\n",
    ] {
        assert!(rules.contains(keep), "{keep}");
    }
    assert!(!rules.contains("-keep class ** "), "{rules}");
    // full モードは依存が反射で作るクラスの引数なしコンストラクタを消すため、互換モードで動かす。
    for props in [
        written(&ops, "gradle.properties", &sh).to_string(),
        read("platforms/android/gradle.properties"),
    ] {
        assert!(
            props.contains("android.enableR8.fullMode=false\n"),
            "{props}"
        );
    }
    for gradle in [
        written(&ops, "app/build.gradle.kts", &sh).to_string(),
        read("platforms/android/app/build.gradle.kts"),
    ] {
        let release = &gradle[gradle.find("release {").expect("release")..];
        assert!(release.contains("isMinifyEnabled = true\n"), "{release}");
        assert!(
            release.contains("proguardFiles(\"proguard-rules.pro\")"),
            "{release}"
        );
    }
}

/// 破棄のとき、GameActivity が UI スレッドを止める（`super.onDestroy()`）より前に共通層の終了の入口を呼ぶ。
/// 生成する殻とカタログの殻の両方を見る。
#[test]
fn main_activity_calls_the_exit_entry_before_game_activity_destroy() {
    let app = gallery(Os::Android);
    let ops = prepare(&app, &android_opts(Action::Build, false), &aenv(false)).expect("通る");
    let sh = shell(&app);
    let generated = written(
        &ops,
        "app/src/main/java/com/fandhe/platform/MainActivity.java",
        &sh,
    );
    let catalog = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("platforms/android/app/src/main/java/com/fandhe/platform/MainActivity.java"),
    )
    .expect("カタログの MainActivity");
    for (name, src) in [("殻", generated), ("platforms/android", catalog.as_str())] {
        // onDestroy の本文は、終了の入口を呼んでから super へ進む 2 文だけ（条件で包まない）。
        let body: Vec<&str> = src
            .split("protected void onDestroy() {")
            .nth(1)
            .unwrap_or_else(|| panic!("{name}: onDestroy が無い"))
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .take(3)
            .collect();
        assert_eq!(
            body,
            [
                "FeatureLifecycleProvider.endHostProcess(this);",
                "super.onDestroy();",
                "}"
            ],
            "{name}"
        );
    }
}

/// 殻とカタログの MainActivity は、`super.onCreate` の直後に入力欄の状態を空で 1 回流す。流さないと GameTextInput の
/// 文字列が IME の状態が届くまで NULL のままで、`poll_soft_keyboard` の読み出しが UB になる（#1999）。
#[test]
fn main_activity_seeds_an_empty_text_input_state_right_after_super_on_create() {
    let app = gallery(Os::Android);
    let ops = prepare(&app, &android_opts(Action::Build, false), &aenv(false)).expect("通る");
    let sh = shell(&app);
    let generated = written(
        &ops,
        "app/src/main/java/com/fandhe/platform/MainActivity.java",
        &sh,
    );
    let catalog = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("platforms/android/app/src/main/java/com/fandhe/platform/MainActivity.java"),
    )
    .expect("カタログの MainActivity");
    for (name, src) in [("殻", generated), ("platforms/android", catalog.as_str())] {
        let body: Vec<&str> = src
            .split("protected void onCreate(")
            .nth(1)
            .unwrap_or_else(|| panic!("{name}: onCreate が無い"))
            .lines()
            .skip(1)
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .take(2)
            .collect();
        assert_eq!(
            body,
            [
                "super.onCreate(savedInstanceState);",
                "stateChanged(new com.google.androidgamesdk.gametextinput.State(\"\", 0, 0, -1, -1), false);"
            ],
            "{name}"
        );
    }
}

/// 殻とカタログの MainActivity は、描画面の既定のフォーカス強調を `onCreate` で切る。残すと、キー操作の後に起動して
/// 入力欄をタップしたとき、OS が画面全体へ白の半透明を重ねる（#2213）。API 26 未満には無い API なので版で分ける。
#[test]
fn main_activity_disables_the_default_focus_highlight_of_the_surface() {
    let app = gallery(Os::Android);
    let ops = prepare(&app, &android_opts(Action::Build, false), &aenv(false)).expect("通る");
    let sh = shell(&app);
    let generated = written(
        &ops,
        "app/src/main/java/com/fandhe/platform/MainActivity.java",
        &sh,
    );
    let catalog = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("platforms/android/app/src/main/java/com/fandhe/platform/MainActivity.java"),
    )
    .expect("カタログの MainActivity");
    for (name, src) in [("殻", generated), ("platforms/android", catalog.as_str())] {
        let on_create = src
            .split("protected void onCreate(")
            .nth(1)
            .and_then(|s| s.split("\n    }").next())
            .unwrap_or_else(|| panic!("{name}: onCreate が無い"));
        assert!(on_create.contains("disableFocusHighlight();"), "{name}");
        let body = src
            .split("private void disableFocusHighlight() {")
            .nth(1)
            .and_then(|s| s.split("\n    }").next())
            .unwrap_or_else(|| panic!("{name}: disableFocusHighlight が無い"));
        assert!(body.contains("Build.VERSION_CODES.O"), "{name}");
        assert!(
            body.contains("mSurfaceView.setDefaultFocusHighlightEnabled(false);"),
            "{name}"
        );
    }
}

/// 終了の入口は「全 provider の破棄通知 → 作り直しなら起動の依頼 → プロセスの終了」の順に進み、
/// 通知・依頼が投げても残りの通知と終了へ進む（docs/architecture/android-process-lifecycle.md 2.1・2.2）。
/// Java の単体試験の基盤が無いため、入口の本文の形を読む。実際の動きはエミュレータで確かめる（同文書 4 節）。
#[test]
fn exit_entry_notifies_then_restarts_then_always_kills() {
    let src = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(
        "crates/fandhe-platform-android/android/java/com/fandhe/platform/FeatureLifecycleProvider.java",
    ))
    .expect("FeatureLifecycleProvider");
    // 表へ足すのは provider の onCreate（コールバックの登録と同じ所）。
    let on_create = src
        .split("public boolean onCreate() {")
        .nth(1)
        .expect("onCreate");
    let order = (
        on_create.find("PROVIDERS.add(this);"),
        on_create.find("return true;"),
    );
    assert!(matches!(order, (Some(a), Some(r)) if a < r), "{order:?}");
    let body = src
        .split("public static void endHostProcess(ComponentActivity host) {")
        .nth(1)
        .expect("endHostProcess が無い");
    let body = &body[..body.find("\n    }\n").expect("本文の終わり")];
    let steps = [
        "try {",
        "for (FeatureLifecycleProvider provider : PROVIDERS) {",
        "try {",
        "provider.onHostDestroyed(host);",
        "} catch (Throwable t) {",
        "if (host.isChangingConfigurations()) {",
        "host.startActivity(Intent.makeRestartActivityTask(host.getComponentName()));",
        "} catch (Throwable t) {",
        "} finally {",
        "Process.killProcess(Process.myPid());",
    ];
    let mut at = 0;
    for step in steps {
        let found = body[at..]
            .find(step)
            .unwrap_or_else(|| panic!("順に無い: {step}\n{body}"));
        at += found + step.len();
    }
    // 終了の後に何も置かない（戻らない）。
    assert_eq!(body[at..].trim(), "}", "{body}");
}

#[test]
fn parses_adb_devices_output() {
    let out =
        "List of devices attached\nemulator-5554\tdevice\nR58\tunauthorized\nabc\toffline\n\n";
    assert_eq!(parse_adb_devices(out), ["emulator-5554"]);
    assert!(parse_adb_devices("List of devices attached\n\n").is_empty());
    // デーモン起動の案内行が前に付いても拾う。
    let out = "* daemon started successfully\nList of devices attached\n1234\tdevice usb:1\n";
    assert_eq!(parse_adb_devices(out), ["1234"]);
}

/// bin も iOS の設定も持たない Android 専用アプリ。
fn android_only(tag: &str, android_toml: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("run-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src")).expect("作成");
    std::fs::write(
        root.join("Cargo.toml"),
        format!(
            "[package]\nname = \"droid-app\"\nversion = \"0.3.0\"\nedition = \"2021\"\n\n\
             [lib]\ncrate-type = [\"cdylib\"]\n\n[workspace]\n\n{android_toml}"
        ),
    )
    .expect("書き込み");
    std::fs::write(root.join("src/lib.rs"), "").expect("書き込み");
    root.join("Cargo.toml")
}

#[test]
fn android_generation_is_limited_to_android() {
    let m = android_only(
        "droid",
        "[package.metadata.fandhe-app.android]\napplication-id = \"com.example.droid\"\n",
    );
    // 通常の gen は iOS の必須条件（bin・bundle-id）で止まるが、run / build は Android の分だけ生成する。
    assert!(cargo_fandhe::generate(Some(&m)).is_err());
    let app = load(&m, Os::Android).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(app.application_id.as_deref(), Some("com.example.droid"));
    let files = app.android_gen.as_ref().expect("生成する");
    assert!(files.contains_key("android/fandhe.gradle"));
    assert!(files["android/java/com/fandhe/platform/FandheLibrary.java"].contains("\"droid_app\""));
    assert!(files
        .keys()
        .all(|k| !k.starts_with("ios/") && !k.starts_with("macos/")));
    let mut e = aenv(false);
    e.installed_targets = None;
    let ops = prepare(&app, &android_opts(Action::Build, false), &e).expect("通る");
    let gradle = written(&ops, "app/build.gradle.kts", &shell(&app));
    assert!(gradle.contains("versionName = \"0.3.0\""), "{gradle}");
    // version-code も --version-code も無ければ 1。
    assert!(gradle.contains("versionCode = 1\n"), "{gradle}");
}

/// 殻の versionCode は `--version-code`、`fandhe-app.android.version-code`、1 の順に採る（#2128）。
#[test]
fn android_version_code_comes_from_cli_then_metadata() {
    let m = android_only(
        "droid-vc",
        "[package.metadata.fandhe-app.android]\napplication-id = \"com.example.droid\"\nversion-code = 5\n",
    );
    let app = load(&m, Os::Android).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(app.version_code, Some(5));
    let mut e = aenv(false);
    e.installed_targets = None;
    let code = |o: &Options| {
        let ops = prepare(&app, o, &e).expect("通る");
        let g = written(&ops, "app/build.gradle.kts", &shell(&app));
        g.lines()
            .find_map(|l| l.trim().strip_prefix("versionCode = ").map(String::from))
            .unwrap_or_else(|| panic!("{g}"))
    };
    assert_eq!(code(&android_opts(Action::Build, false)), "5");
    let o = Options {
        version_code: Some(9),
        ..android_opts(Action::Build, false)
    };
    assert_eq!(code(&o), "9");
    // 範囲外の値は gen と同じ検査で止める。
    let bad = android_only(
        "droid-vc-bad",
        "[package.metadata.fandhe-app.android]\napplication-id = \"com.example.droid\"\nversion-code = 0\n",
    );
    let p = load(&bad, Os::Android).expect_err("止まる");
    assert!(p.iter().any(|l| l.contains("version-code")), "{p:?}");
}

#[test]
fn version_code_flag_is_parsed_in_range_and_only_for_android() {
    let o =
        parse_args(&["build", "--os", "android", "--version-code", "2100000000"]).expect("通る");
    assert_eq!(o.version_code, Some(2_100_000_000));
    assert_eq!(parse_args(&["build"]).expect("既定").version_code, None);
    for bad in [
        &["build", "--version-code"][..],
        &["build", "--version-code", "0"],
        &["build", "--version-code", "2100000001"],
        &["build", "--version-code", "-1"],
        &["build", "--version-code", "x"],
        &["build", "--version-code", "2", "--version-code", "3"],
    ] {
        assert!(parse_args(bad).is_none(), "{bad:?}");
    }
    let o = |os: Os| Options {
        version_code: Some(2),
        ..opts(Action::Build, os, false)
    };
    assert_eq!(check_os(&o(Os::Android), Some(Os::Macos)), Ok(Os::Android));
    for os in [Os::Web, Os::Ios, Os::Macos] {
        let p = check_os(&o(os), Some(Os::Macos)).expect_err("止まる");
        assert!(
            p.len() == 1 && p[0].contains("--version-code は --os android"),
            "{os:?}: {p:?}"
        );
    }
}

/// CLI の契約: 範囲外の `--version-code` は使い方で終了コード 2、Android 以外への指定はアプリを読む前に終了コード 1。
#[test]
fn version_code_flag_exit_codes() {
    let run = |args: &[&str]| {
        let o = std::process::Command::new(env!("CARGO_BIN_EXE_cargo-fandhe"))
            .args(args)
            .arg("--manifest-path")
            .arg(gallery_manifest())
            .output()
            .expect("起動");
        (
            o.status.code(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        )
    };
    let (code, err) = run(&["build", "--os", "android", "--version-code", "0"]);
    assert_eq!(code, Some(2), "{err}");
    assert!(err.contains("--version-code <N>"), "{err}");
    let (code, err) = run(&["build", "--os", "web", "--version-code", "3"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(
        err.contains("--version-code は --os android でだけ使えます"),
        "{err}"
    );
}

#[test]
fn android_application_id_is_optional_in_gen_but_validated_and_required_to_build() {
    let m = android_only("droid-noid", "");
    let app = load(&m, Os::Android).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(app.application_id, None);
    let p = errs(prepare(
        &app,
        &android_opts(Action::Build, false),
        &aenv(false),
    ));
    assert!(p.len() == 1 && p[0].contains("application-id"), "{p:?}");
    for bad in [
        "com",
        "com.1x",
        "com.ex-ample.app",
        "com..app",
        "com.a\\\"b",
        "com.a$b",
    ] {
        let m = android_only(
            "droid-bad",
            &format!("[package.metadata.fandhe-app.android]\napplication-id = \"{bad}\"\n"),
        );
        let e = load(&m, Os::Android).expect_err(bad);
        assert!(e[0].contains("application-id"), "{bad}: {e:?}");
    }
}

#[test]
fn android_keystore_file_must_exist() {
    let app = gallery(Os::Android);
    let mut e = aenv(true);
    e.android.keystore_file = false;
    let p = errs(prepare(&app, &android_opts(Action::Build, true), &e));
    assert_eq!(p.len(), 1, "{p:?}");
    assert!(
        p[0].contains("FANDHE_ANDROID_KEYSTORE") && !p[0].contains(KEYSTORE),
        "{p:?}"
    );
    // debug では見ない。
    assert!(prepare(&app, &android_opts(Action::Build, false), &e).is_ok());
}

#[test]
fn android_uses_gradle_bat_on_windows_hosts() {
    let app = gallery(Os::Android);
    let opts = android_opts(Action::Build, false);
    let mut e = aenv(false);
    e.host = Some(Os::Windows);
    let p = errs(prepare(&app, &opts, &e));
    assert!(
        p.len() == 1 && p[0].starts_with("gradle.bat がありません"),
        "{p:?}"
    );
    e.commands.insert("gradle.bat".into());
    e.commands.remove("gradle");
    let ops = prepare(&app, &opts, &e).expect("通る");
    assert_eq!(spawns(&ops)[1].program, "gradle.bat");
    // Windows 以外は gradle。
    let ops = prepare(&app, &opts, &aenv(false)).expect("通る");
    assert_eq!(spawns(&ops)[1].program, "gradle");
}

#[test]
fn android_requires_the_gen_output() {
    let mut app = gallery(Os::Android);
    app.android_gen = None;
    let p = errs(prepare(
        &app,
        &android_opts(Action::Build, false),
        &aenv(false),
    ));
    assert!(p.len() == 1 && p[0].contains("gen 出力"), "{p:?}");
}

#[test]
fn android_app_name_is_xml_escaped() {
    let mut app = gallery(Os::Android);
    app.name = "a&b<c>\"d'".into();
    let ops = prepare(&app, &android_opts(Action::Build, false), &aenv(false)).expect("通る");
    let x = written(&ops, "app/src/main/res/values/strings.xml", &shell(&app));
    assert!(x.contains("a&amp;b&lt;c&gt;&quot;d&apos;"), "{x}");
}

#[test]
fn step_env_reaches_the_child_process() {
    #[cfg(unix)]
    {
        let sh = |want: &str| {
            vec![Op::Spawn(Step {
                stage: "sh",
                program: "sh".into(),
                args: vec!["-c".into(), "test \"$FANDHE_TEST_X\" = v".into()],
                env: vec![("FANDHE_TEST_X".into(), want.into())],
            })]
        };
        assert!(execute(&sh("v")).is_ok());
        assert!(execute(&sh("w")).is_err());
    }
}

#[test]
fn detect_env_reads_rust_targets_for_web_android_and_ios_only() {
    use cargo_fandhe::run::detect_env;
    if std::process::Command::new("rustup")
        .arg("--version")
        .output()
        .is_err()
    {
        return; // rustup が無い環境では観測されない（検査は飛ばす仕様）
    }
    for os in [Os::Web, Os::Android, Os::Ios] {
        let e = detect_env(os, Action::Build, false);
        assert!(e.installed_targets.is_some(), "{os:?}");
    }
    assert!(detect_env(Os::Macos, Action::Build, false)
        .installed_targets
        .is_none());
}

#[test]
fn android_run_leaves_the_apps_own_gen_alone() {
    // 印の無い利用者の gen/ があっても、run / build は触れず、出力は殻の下の gen/ へ出る。
    let m = android_only(
        "droid-ownedgen",
        "[package.metadata.fandhe-app.android]\napplication-id = \"com.example.droid\"\n",
    );
    let own = m.parent().expect("dir").join("gen");
    std::fs::create_dir_all(&own).expect("作成");
    std::fs::write(own.join("keep.txt"), "mine").expect("書き込み");
    let app = load(&m, Os::Android).unwrap_or_else(|e| panic!("{e:?}"));
    let mut e = aenv(false);
    e.installed_targets = None;
    let ops = prepare(&app, &android_opts(Action::Build, false), &e).expect("通る");
    let sh = shell(&app);
    // gen・殻の書き出しまでを実行する（cargo-ndk 以降は外す）。
    let upto = ops
        .iter()
        .position(|o| matches!(o, Op::Spawn(_)))
        .expect("spawn");
    execute(&ops[..upto]).expect("通る");
    assert_eq!(
        std::fs::read_to_string(own.join("keep.txt")).expect("読む"),
        "mine"
    );
    assert_eq!(std::fs::read_dir(&own).expect("読む").count(), 1);
    let gradle = std::fs::read_to_string(sh.join("gen/android/fandhe.gradle")).expect("gen の出力");
    assert!(
        gradle.contains(&sh.join("gen").display().to_string()),
        "{gradle}"
    );
    assert!(sh
        .join("app/src/main/java/com/fandhe/platform/MainActivity.java")
        .is_file());
    // 実行し直しても通る（印のある殻の gen/ は置き換わる）。
    execute(&ops[..upto]).expect("2 回目も通る");
}

#[test]
fn write_refuses_paths_outside_or_through_symlinks() {
    let t = scratch("write");
    let within = t.join("target");
    std::fs::create_dir_all(&within).expect("作成");
    let w = |path: PathBuf| {
        execute(&[Op::Write {
            path,
            within: within.clone(),
            body: "x".into(),
        }])
    };
    let e = w(t.join("other/a.txt")).expect_err("配下の外は拒否");
    assert!(e.contains("配下ではない"), "{e}");
    assert!(!t.join("other").exists());
    #[cfg(unix)]
    {
        let victim = t.join("victim");
        std::fs::create_dir_all(&victim).expect("作成");
        std::os::unix::fs::symlink(&victim, within.join("fandhe")).expect("link");
        let e = w(within.join("fandhe/a.txt")).expect_err("経路の symlink は拒否");
        assert!(e.contains("symlink"), "{e}");
        assert!(!victim.join("a.txt").exists());
        // 書き込み先のファイル自身が symlink でも拒否する。
        let target = t.join("victim/orig.txt");
        std::fs::write(&target, "orig").expect("書き込み");
        std::fs::create_dir_all(within.join("ok")).expect("作成");
        std::os::unix::fs::symlink(&target, within.join("ok/f.txt")).expect("link");
        assert!(w(within.join("ok/f.txt")).is_err());
        assert_eq!(std::fs::read_to_string(&target).expect("読む"), "orig");
    }
    assert!(w(within.join("ok2/b.txt")).is_ok());
}

/// `application-attributes` は殻の `<application>` の既定をキー単位で置き換え、足す。gen の overlay には出ない。
#[test]
fn android_application_attributes_override_shell_defaults_and_stay_out_of_overlay() {
    let m = android_only(
        "droid-attrs",
        "[package.metadata.fandhe-app.android]\napplication-id = \"com.example.droid\"\n\
         application-attributes = { localeConfig = \"@xml/locale_config\", icon = \"@mipmap/ic_launcher\", label = \"A&B\" }\n\
         res = [\"android/res\"]\n",
    );
    std::fs::create_dir_all(m.parent().unwrap().join("android/res")).expect("作成");
    let app = load(&m, Os::Android).unwrap_or_else(|e| panic!("{e:?}"));
    let ops = prepare(&app, &android_opts(Action::Build, false), &aenv(false)).expect("通る");
    let man = written(&ops, "app/src/main/AndroidManifest.xml", &shell(&app));
    assert!(
        man.contains("android:localeConfig=\"@xml/locale_config\""),
        "{man}"
    );
    assert!(
        man.contains("android:icon=\"@mipmap/ic_launcher\""),
        "{man}"
    );
    assert!(!man.contains("sym_def_app_icon"), "{man}");
    assert!(man.contains("android:label=\"A&amp;B\""), "{man}");
    // 置き換えなかった既定は残る。
    assert!(
        man.contains("android:allowBackup=\"false\"")
            && man.contains("android:theme=\"@style/FandheAppTheme\""),
        "{man}"
    );
    // gen の overlay には出ない。アプリの res は Gradle の srcDirs に入る。
    let Some(Op::Gen { files, .. }) = ops.iter().find(|o| matches!(o, Op::Gen { .. })) else {
        panic!("Gen があるはず")
    };
    assert!(!files["android/AndroidManifest.xml"].contains("localeConfig"));
    assert!(files["android/fandhe.gradle"].contains("/android/res"));
}

/// 属性を書かなければ殻の Manifest は殻の既定のまま。予約キー（overlay・ビルド種別の持ち分）は拒否する。
#[test]
fn android_application_attributes_default_and_reserved_keys() {
    let m = android_only(
        "droid-attrs-none",
        "[package.metadata.fandhe-app.android]\napplication-id = \"com.example.droid\"\n",
    );
    let app = load(&m, Os::Android).unwrap_or_else(|e| panic!("{e:?}"));
    assert!(app.application_attributes.is_empty());
    let ops = prepare(&app, &android_opts(Action::Build, false), &aenv(false)).expect("通る");
    let man = written(&ops, "app/src/main/AndroidManifest.xml", &shell(&app));
    assert!(
        man.contains("android:icon=\"@android:drawable/sym_def_app_icon\""),
        "{man}"
    );
    for (k, hint) in [
        ("dataExtractionRules", "backup-exclusions"),
        ("fullBackupContent", "backup-exclusions"),
        ("debuggable", "ビルド種別"),
    ] {
        let m = android_only(
            "droid-attrs-bad",
            &format!(
                "[package.metadata.fandhe-app.android]\napplication-id = \"com.example.droid\"\n\
                 application-attributes = {{ {k} = \"x\" }}\n"
            ),
        );
        let e = load(&m, Os::Android).expect_err(k).join("\n");
        assert!(e.contains(k) && e.contains(hint), "{k}: {e}");
    }
}

// ---- iOS シミュレータ ----

const UDID: &str = "00000000-0000-0000-0000-000000000001";

fn sim(name: &str, version: (u32, u32)) -> Simulator {
    Simulator {
        udid: UDID.into(),
        name: name.into(),
        version,
    }
}

/// すべてそろった iOS 環境（Apple silicon・起動中のシミュレータ 1 台）。
fn ienv() -> Env {
    let mut e = env(Os::Macos, &["rustup", "xcrun"], "0");
    e.installed_targets = Some(BTreeSet::from(["aarch64-apple-ios-sim".to_string()]));
    e.ios = IosEnv {
        arch: "aarch64".into(),
        sdk: true,
        simctl: true,
        booted: vec![sim("iPhone 17 Pro", (26, 5))],
        intents: Some(intents_tools()),
        xcode: Some(stamp()),
        ..IosEnv::default()
    };
    e
}

/// Info.plist に記す Xcode・SDK の版（値は偽物）。
fn stamp() -> XcodeStamp {
    XcodeStamp {
        platform_version: "27.1".into(),
        platform_build: "24P1".into(),
        sdk_version: "27.0".into(),
        sdk_build: "24S1".into(),
        xcode: "2710".into(),
        xcode_build: "27X1".into(),
        os_build: "25M1".into(),
    }
}

/// App Intents のメタデータを作る道具（値は偽物）。
fn intents_tools() -> IntentsTools {
    IntentsTools {
        toolchain: "/fake/XcodeDefault.xctoolchain".into(),
        sdk_root: "/fake/SDKs/iPhone.sdk".into(),
        xcode_build: "27A9275".into(),
    }
}

fn ios_dir(app: &App) -> PathBuf {
    app.target_dir.join("fandhe").join(&app.name).join("ios")
}

#[test]
fn parse_args_accepts_ios_and_device_once() {
    let o = parse_args(&["run", "--os", "ios", "--device"]).expect("解釈できる");
    assert_eq!((o.os, o.device), (Some(Os::Ios), true));
    assert!(!parse_args(&["build", "--os", "ios"]).expect("既定").device);
    assert!(parse_args(&["run", "--device", "--device"]).is_none());
}

#[test]
fn ios_build_sequence_for_gallery() {
    let app = gallery(Os::Ios);
    assert_eq!(app.bundle_id.as_deref(), Some("com.fandhe.iosapp"));
    let files = app.apple_gen.as_ref().expect("生成する");
    // gen は iOS の分だけ。
    assert!(files
        .keys()
        .all(|k| !k.starts_with("android/") && !k.starts_with("macos/")));
    let ops = prepare(&app, &opts(Action::Build, Os::Ios, false), &ienv()).expect("通る");
    let dir = ios_dir(&app);
    let bundle = dir.join("fandhe-gallery.app");
    let within = app.target_dir.clone();
    // gen（アプリの gen/ ではなく成果物の置き場）→ entitlements の置き場 → cargo → 拡張の swiftc
    // → .app の作り直し → 実行体 → Info.plist → 拡張の同梱と署名 → codesign。
    assert!(
        matches!(&ops[0], Op::Gen { dir: d, within: w, .. } if *d == dir.join("gen") && *w == within)
    );
    assert_eq!(
        ops[1],
        Op::Reset {
            dir: dir.join("entitlements"),
            within: within.clone()
        }
    );
    let Op::Write {
        path: ent, body, ..
    } = &ops[2]
    else {
        panic!("entitlements を書くはず: {:?}", ops[2]);
    };
    // HealthKit はシミュレータでも application-identifier を見るため、bundle id を値として足したものを埋める。
    assert_eq!(
        body,
        &simulator_entitlements(&files["ios/App.entitlements"], "com.fandhe.iosapp")
            .expect("足せる")
    );
    assert!(
        body.contains("<key>application-identifier</key>\n\t<string>com.fandhe.iosapp</string>")
    );
    assert!(ent.starts_with(dir.join("entitlements")));
    let Op::Spawn(cargo) = &ops[3] else {
        panic!("cargo のはず");
    };
    let ent = ent.display().to_string();
    let mut want: Vec<String> = [
        "rustc",
        "--bin",
        "fandhe-gallery-desktop",
        "--target",
        "aarch64-apple-ios-sim",
        "--manifest-path",
        &app.manifest.display().to_string(),
        "--",
    ]
    .map(String::from)
    .into();
    for a in ["-sectcreate", "__TEXT", "__entitlements", &ent] {
        want.extend([
            "-C".into(),
            "link-arg=-Xlinker".into(),
            "-C".into(),
            format!("link-arg={a}"),
        ]);
    }
    assert_eq!(cargo.stage, "cargo");
    assert_eq!(cargo.program, SECRET);
    assert_eq!(cargo.args, want);
    // gen の Info.plist の MinimumOSVersion と同じ最小 OS を cargo へ渡す。
    assert_eq!(
        cargo.env,
        vec![("IPHONEOS_DEPLOYMENT_TARGET".to_string(), "17.0".into())]
    );
    assert!(
        files["ios/Info.plist"].contains("<key>MinimumOSVersion</key>\n\t<string>17.0</string>")
    );
    assert_eq!(
        ops[4],
        Op::Reset {
            dir: dir.join("extensions"),
            within: within.clone()
        }
    );
    let m = ops
        .iter()
        .position(|o| matches!(o, Op::Reset { dir, .. } if *dir == bundle))
        .expect(".app を作り直す");
    assert_eq!(
        ops[m + 1],
        Op::Copy {
            from: app
                .target_dir
                .join("aarch64-apple-ios-sim/debug/fandhe-gallery-desktop"),
            to: bundle.join("fandhe-gallery-desktop"),
            within: within.clone(),
        }
    );
    assert_eq!(
        ops[m + 2],
        Op::Write {
            path: bundle.join("Info.plist"),
            within: within.clone(),
            body: xcode_info_plist(
                &simulator_info_plist(&files["ios/Info.plist"]).expect("足せる"),
                &stamp(),
                false
            )
            .expect("足せる"),
        }
    );
    // entitlements は署名に入れない（ad-hoc 署名に制限付きの entitlements があるとシミュレータが起動を拒否する）。
    assert_eq!(
        ops.iter()
            .rev()
            .find(|o| matches!(o, Op::Spawn(_)))
            .expect("署名")
            .clone(),
        Op::Spawn(Step {
            stage: "codesign",
            program: "codesign".into(),
            args: vec![
                "--force".into(),
                "--sign".into(),
                "-".into(),
                "--timestamp=none".into(),
                bundle.display().to_string()
            ],
            env: vec![],
        })
    );
    // 到達した機能の拡張（live-activity・home-widget・share-receive・file-provider・quick-settings-tile）を swiftc で作り、本体より先に署名する。build は simctl を呼ばない。
    assert_eq!(
        spawns(&ops).iter().map(|s| s.stage).collect::<Vec<_>>(),
        [
            "cargo",
            "swiftc",
            "swiftc",
            "swiftc",
            "swiftc",
            // quick-settings-tile のコントロールは AppIntents を使う。
            "appintents",
            "swiftc",
            "codesign-extension",
            "codesign-extension",
            "codesign-extension",
            "codesign-extension",
            "codesign-extension",
            "codesign"
        ]
    );
    // home-widget の拡張は App Group の entitlements を実行体へ埋める（本体と同じコンテナを読む）。
    let ents = dir.join("extensions/FandheTextWidget.entitlements");
    assert!(ops.iter().any(|o| matches!(o, Op::Write { path, body, .. }
        if *path == ents && body.contains("<string>group.com.fandhe.widget</string>"))));
    assert!(spawns(&ops).iter().any(|s| s.stage == "swiftc"
        && s.args.contains(&"FandheTextWidget".to_string())
        && s.args.contains(&ents.display().to_string())));
    assert!(!ops
        .iter()
        .any(|o| matches!(o, Op::Say(m) if m.contains("拡張"))));
    let ext = app
        .ios_extensions
        .iter()
        .find(|e| e.name == "FandheLiveActivity")
        .expect("live-activity の拡張");
    let swiftc = spawns(&ops)
        .into_iter()
        .find(|s| s.stage == "swiftc" && s.args.contains(&"FandheLiveActivity".to_string()))
        .expect("swiftc");
    let out = dir.join("extensions/FandheLiveActivity");
    for w in [
        "-application-extension".to_string(),
        "arm64-apple-ios17.0-simulator".into(),
        "_NSExtensionMain".into(),
        "ActivityKit".into(),
        out.display().to_string(),
    ] {
        assert!(swiftc.args.contains(&w), "{w} がない: {:?}", swiftc.args);
    }
    let appex = bundle.join("PlugIns/FandheLiveActivity.appex");
    let plist = simulator_extension_info_plist(
        &files["ios/extensions/FandheLiveActivity/Info.plist"],
        ext,
        "com.fandhe.iosapp",
        &simulator_info_plist(&files["ios/Info.plist"]).expect("足せる"),
    )
    .expect("解ける");
    let plist = xcode_info_plist(&plist, &stamp(), false).expect("足せる");
    assert!(
        plist.contains(&format!(
            "<string>com.fandhe.iosapp.{}</string>",
            ext.bundle_suffix
        )) && !plist.contains("$(")
    );
    assert!(ops.contains(&Op::Copy {
        from: out,
        to: appex.join("FandheLiveActivity"),
        within: within.clone(),
    }));
    assert!(ops.contains(&Op::Write {
        path: appex.join("Info.plist"),
        within,
        body: plist,
    }));
}

#[test]
fn ios_run_installs_and_launches_on_the_booted_simulator() {
    let app = gallery(Os::Ios);
    let ops = prepare(&app, &opts(Action::Run, Os::Ios, true), &ienv()).expect("通る");
    let bundle = ios_dir(&app).join("fandhe-gallery.app");
    let steps = spawns(&ops);
    assert_eq!(
        steps.iter().map(|s| s.stage).collect::<Vec<_>>(),
        [
            "cargo",
            "swiftc",
            "swiftc",
            "swiftc",
            "swiftc",
            // quick-settings-tile のコントロールは AppIntents を使う。
            "appintents",
            "swiftc",
            "codesign-extension",
            "codesign-extension",
            "codesign-extension",
            "codesign-extension",
            "codesign-extension",
            "codesign",
            "simctl-install",
            "simctl-launch"
        ]
    );
    let steps: Vec<_> = steps
        .into_iter()
        .filter(|s| !matches!(s.stage, "swiftc" | "appintents" | "codesign-extension"))
        .collect();
    // run でも cargo は build 相当（実行体はホストで動かない）。--release は release のディレクトリから写す。
    assert!(steps[0].args.contains(&"--release".to_string()));
    assert!(ops.iter().any(|o| matches!(o, Op::Copy { from, .. } if from.ends_with("aarch64-apple-ios-sim/release/fandhe-gallery-desktop"))));
    assert_eq!(steps[2].program, "xcrun");
    assert_eq!(
        steps[2].args,
        ["simctl", "install", UDID, &bundle.display().to_string()]
    );
    assert_eq!(
        steps[3].args,
        [
            "simctl",
            "launch",
            "--terminate-running-process",
            UDID,
            "com.fandhe.iosapp"
        ]
    );
}

#[test]
fn ios_target_follows_the_host_cpu() {
    let app = gallery(Os::Ios);
    let mut e = ienv();
    e.ios.arch = "x86_64".into();
    e.installed_targets = Some(BTreeSet::from(["x86_64-apple-ios".to_string()]));
    let ops = prepare(&app, &opts(Action::Build, Os::Ios, false), &e).expect("通る");
    assert!(spawns(&ops)[0]
        .args
        .contains(&"x86_64-apple-ios".to_string()));
    e.ios.arch = "powerpc".into();
    let p = errs(prepare(&app, &opts(Action::Build, Os::Ios, false), &e));
    assert!(p.iter().any(|l| l.contains("powerpc")), "{p:?}");
}

#[test]
fn ios_prerequisites_are_all_collected_one_line_each() {
    let app = gallery(Os::Ios);
    let run = opts(Action::Run, Os::Ios, false);
    let mut e = ienv();
    e.installed_targets = Some(BTreeSet::new());
    e.ios.booted.clear();
    let p = errs(prepare(&app, &run, &e));
    assert_eq!(p.len(), 2, "{p:?}");
    assert!(
        p[0].contains("rustup target add aarch64-apple-ios-sim"),
        "{p:?}"
    );
    assert!(
        p[1].contains("起動中の iOS シミュレータがありません")
            && p[1].contains("xcrun simctl boot")
            // Xcode 27 には無いアプリを案内しない。
            && !p[1].contains("Simulator.app"),
        "{p:?}"
    );
    // Xcode の不足は段ごとに 1 行（xcrun → SDK → simctl）。
    let mut e = ienv();
    e.commands.remove("xcrun");
    assert!(errs(prepare(&app, &run, &e))[0].contains("xcrun がありません"));
    let mut e = ienv();
    e.ios.sdk = false;
    assert!(errs(prepare(&app, &run, &e))[0].contains("SDK が見つかりません"));
    let mut e = ienv();
    e.ios.simctl = false;
    assert!(errs(prepare(&app, &run, &e))[0].contains("simctl が使えません"));
    // build は simctl もシミュレータも要らない。
    e.ios.booted.clear();
    assert!(prepare(&app, &opts(Action::Build, Os::Ios, false), &e).is_ok());
    // macOS 以外のホストでは、その 1 行だけ。
    let mut e = ienv();
    e.host = Some(Os::Linux);
    e.commands.clear();
    let p = errs(prepare(&app, &run, &e));
    assert_eq!(p.len(), 1);
    assert!(p[0].contains("macOS でだけ"), "{p:?}");
    // --device は iOS だけ。
    let mut dev = opts(Action::Build, Os::Macos, false);
    dev.device = true;
    assert!(errs(prepare(&gallery(Os::Macos), &dev, &ienv()))[0].contains("--os ios でだけ"));
}

#[test]
fn ios_simulator_selection_branches() {
    let app = gallery(Os::Ios);
    let run = opts(Action::Run, Os::Ios, false);
    let mut e = ienv();
    // 最小 OS より古いものは数えない。使えるものが 1 台なら、それを選ぶ。
    e.ios.booted = vec![
        sim("Old", (16, 4)),
        Simulator {
            udid: "U2".into(),
            ..sim("New", (17, 0))
        },
    ];
    let ops = prepare(&app, &run, &e).expect("通る");
    assert!(simctl(&ops)[0].args.contains(&"U2".to_string()));
    e.ios.booted = vec![sim("Old", (16, 4))];
    let p = errs(prepare(&app, &run, &e));
    assert!(
        p[0].contains("Old（iOS 16.4）") && p[0].contains("17.0"),
        "{p:?}"
    );
    e.ios.booted = vec![sim("A", (26, 5)), sim("B", (18, 0))];
    let p = errs(prepare(&app, &run, &e));
    assert!(
        p[0].contains("複数") && p[0].contains("A（iOS 26.5）・B（iOS 18.0）"),
        "{p:?}"
    );
    // エラーに UDID を出さない。
    assert!(!p[0].contains(UDID));
}

#[test]
fn simulator_info_plist_adds_the_platform_inside_the_top_dict() {
    let body = "<?xml version=\"1.0\"?>\n<plist version=\"1.0\">\n<dict>\n\t<key>A</key>\n\t<dict>\n\t</dict>\n</dict>\n</plist>\n";
    let out = simulator_info_plist(body).expect("足せる");
    assert_eq!(
        out,
        "<?xml version=\"1.0\"?>\n<plist version=\"1.0\">\n<dict>\n\t<key>A</key>\n\t<dict>\n\t</dict>\n\t<key>CFBundleSupportedPlatforms</key>\n\t<array>\n\t\t<string>iPhoneSimulator</string>\n\t</array>\n</dict>\n</plist>\n"
    );
    // 既にあれば（eject・追記）拒否、dict が無ければ拒否。
    assert!(simulator_info_plist(&out)
        .expect_err("拒否")
        .contains("CFBundleSupportedPlatforms"));
    assert!(simulator_info_plist("<plist/>").is_err());
}

/// 最上位の dict の `key` の値の XML（`<string>…</string>` 等）。無ければ空。
fn top_value(plist: &str, key: &str) -> String {
    let k = format!("<key>{key}</key>\n\t");
    plist.split_once(&k).map_or(String::new(), |(_, rest)| {
        let end = if rest.starts_with("<array>") {
            rest.find("</array>")
                .map_or(rest.len(), |e| e + "</array>".len())
        } else {
            rest.find('\n').unwrap_or(rest.len())
        };
        rest[..end].replace(['\n', '\t'], "")
    })
}

/// Xcode 27.1 が組み立て時に足すキーと同じものを足す。App Store Connect が版を読む DT* と、実機の arm64 の要件。
#[test]
fn info_plist_has_the_keys_xcode_adds_at_build_time() {
    let body = "<plist version=\"1.0\"><dict /></plist>";
    let dev = xcode_info_plist(body, &stamp(), true).expect("足せる");
    let sim = xcode_info_plist(body, &stamp(), false).expect("足せる");
    for (key, want) in [
        ("BuildMachineOSBuild", "25M1"),
        ("DTCompiler", "com.apple.compilers.llvm.clang.1_0"),
        ("DTPlatformBuild", "24P1"),
        ("DTPlatformName", "iphoneos"),
        ("DTPlatformVersion", "27.1"),
        ("DTSDKBuild", "24S1"),
        ("DTSDKName", "iphoneos27.0"),
        ("DTXcode", "2710"),
        ("DTXcodeBuild", "27X1"),
    ] {
        assert_eq!(
            top_value(&dev, key),
            format!("<string>{want}</string>"),
            "{key}"
        );
        let want = want.replace("iphoneos", "iphonesimulator");
        assert_eq!(
            top_value(&sim, key),
            format!("<string>{want}</string>"),
            "{key}"
        );
    }
    assert_eq!(
        top_value(&dev, "UIRequiredDeviceCapabilities"),
        "<array><string>arm64</string></array>"
    );
    // シミュレータ向けには Xcode も足さない。
    assert!(!sim.contains("UIRequiredDeviceCapabilities"));
}

#[test]
fn info_plist_rejects_build_keys_written_by_the_app() {
    let with =
        |k: &str, v: &str| format!("<plist version=\"1.0\"><dict><key>{k}</key>{v}</dict></plist>");
    for key in ["DTPlatformName", "DTXcode", "BuildMachineOSBuild"] {
        let e =
            xcode_info_plist(&with(key, "<string>x</string>"), &stamp(), true).expect_err("拒否");
        assert!(e.contains(key), "{e}");
    }
    // 要件の追記は arm64 を含めば通り、そのまま残す。含まなければ拒否。
    let caps = "<array><string>arm64</string><string>arkit</string></array>";
    let dev = xcode_info_plist(&with("UIRequiredDeviceCapabilities", caps), &stamp(), true)
        .expect("通す");
    assert!(dev.contains(caps), "{dev}");
    assert_eq!(
        dev.matches("<key>UIRequiredDeviceCapabilities</key>")
            .count(),
        1
    );
    let e = xcode_info_plist(
        &with(
            "UIRequiredDeviceCapabilities",
            "<array><string>arkit</string></array>",
        ),
        &stamp(),
        true,
    )
    .expect_err("拒否");
    assert!(e.contains("arm64"), "{e}");
}

#[test]
fn dt_xcode_follows_xcode_version_actual() {
    assert_eq!(
        dt_xcode("Xcode 27.1\nBuild version 27A9275\n").as_deref(),
        Some("2710")
    );
    assert_eq!(dt_xcode("Xcode 16.2.1\n").as_deref(), Some("1621"));
    assert_eq!(dt_xcode("Xcode 9\n").as_deref(), Some("0900"));
    assert_eq!(dt_xcode("Xcode 27.10\n"), None);
    assert_eq!(dt_xcode("Build version 27A9275\n"), None);
}

/// Xcode・SDK の版を読めないと Info.plist を作れないため、組み立てずに止める。
#[test]
fn ios_build_stops_without_the_xcode_stamp() {
    let app = gallery(Os::Ios);
    let mut e = ienv();
    e.ios.xcode = None;
    let p = errs(prepare(&app, &opts(Action::Build, Os::Ios, false), &e));
    assert!(
        p.iter()
            .any(|m| m.contains("Xcode と SDK の版を読めません")),
        "{p:?}"
    );
}

#[test]
fn entitlements_path_changes_with_its_content() {
    // cargo はリンク引数が指すファイルの中身を見ないため、中身が変われば引数が変わり、再リンクされる。
    let app = gallery(Os::Ios);
    let o = opts(Action::Build, Os::Ios, false);
    let link = |app: &App| {
        spawns(&prepare(app, &o, &ienv()).expect("通る"))[0]
            .args
            .clone()
    };
    let mut other = app.clone();
    other
        .apple_gen
        .as_mut()
        .expect("生成済み")
        .entry("ios/App.entitlements".into())
        .and_modify(|b| b.push(' '));
    assert_ne!(link(&app), link(&other));
    assert_eq!(link(&app), link(&app.clone()));
    // entitlements が無ければ追加引数も無い。
    other
        .apple_gen
        .as_mut()
        .expect("生成済み")
        .remove("ios/App.entitlements");
    let ops = prepare(&other, &o, &ienv()).expect("通る");
    assert!(!spawns(&ops)[0].args.contains(&"--".to_string()));
    assert!(!ops
        .iter()
        .any(|o| matches!(o, Op::Reset { dir, .. } if dir.ends_with("entitlements"))));
}

/// release は最後のリンクで記号表を除く（`--` の後ろ。entitlements の有無どちらでも 1 つの `--` に続ける）。
#[test]
fn ios_release_strips_symbols_at_final_link() {
    let strip = ["-C".to_string(), "strip=symbols".to_string()];
    let app = gallery(Os::Ios);
    let mut bare = app.clone();
    bare.apple_gen
        .as_mut()
        .expect("生成済み")
        .remove("ios/App.entitlements");
    for a in [&app, &bare] {
        let ops = prepare(a, &opts(Action::Build, Os::Ios, true), &ienv()).expect("通る");
        let args = &spawns(&ops)[0].args;
        assert!(args.ends_with(&strip), "{args:?}");
        assert_eq!(args.iter().filter(|x| *x == "--").count(), 1, "{args:?}");
        let ops = prepare(a, &opts(Action::Build, Os::Ios, false), &ienv()).expect("通る");
        assert!(!spawns(&ops)[0].args.contains(&strip[1]));
    }
}

#[test]
fn ios_requires_gen_output_bundle_id_and_one_bin() {
    let mut app = gallery(Os::Ios);
    app.apple_gen = None;
    app.bundle_id = None;
    app.bins.push("second".into());
    let p = errs(prepare(&app, &opts(Action::Build, Os::Ios, false), &ienv()));
    assert_eq!(p.len(), 3, "{p:?}");
    for want in [
        "iOS の gen 出力がありません",
        "bundle id がありません",
        "ちょうど 1 つ",
    ] {
        assert!(p.iter().any(|l| l.contains(want)), "{want}: {p:?}");
    }
}

#[test]
fn ios_generation_is_limited_to_ios_and_leaves_the_apps_gen_alone() {
    let m = standalone(
        "ios-only",
        "[package.metadata.fandhe-app.ios]\nbundle-id = \"com.example.myapp\"\n",
    );
    let app = load(&m, Os::Ios).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(app.bundle_id.as_deref(), Some("com.example.myapp"));
    let files = app.apple_gen.as_ref().expect("生成する");
    assert!(files["ios/Info.plist"].contains("<string>my-app-desktop</string>"));
    assert!(files
        .keys()
        .all(|k| !k.starts_with("android/") && !k.starts_with("macos/")));
    // 書き出しは成果物の置き場の gen/（アプリの gen/ ではない）。entitlements が無いので追加の引数も無い。
    let ops = prepare(&app, &opts(Action::Build, Os::Ios, false), &ienv()).expect("通る");
    assert!(matches!(&ops[0], Op::Gen { dir, .. } if *dir == ios_dir(&app).join("gen")));
    assert!(!m.parent().expect("親").join("gen").exists());
    // bundle-id が無ければ gen と同じ文言で止まる。
    let e = load(&standalone("ios-nobid", ""), Os::Ios)
        .expect_err("止まる")
        .join("\n");
    assert!(e.contains("bundle-id"), "{e}");
}

/// iOS の release は、利用者が release の profile で決めていない鍵だけ LTO の既定を環境変数で cargo へ渡す。debug は渡さない。
#[test]
fn ios_release_defaults_lto_unless_the_profile_sets_it() {
    let lto = ("CARGO_PROFILE_RELEASE_LTO", "fat");
    let cgu = ("CARGO_PROFILE_RELEASE_CODEGEN_UNITS", "1");
    let m = standalone(
        "ios-profile",
        "[package.metadata.fandhe-app.ios]\nbundle-id = \"com.example.myapp\"\n\n\
         [profile.release]\nlto = false\n",
    );
    let mut app = load(&m, Os::Ios).unwrap_or_else(|e| panic!("{e:?}"));
    // ワークスペースの root の Cargo.toml を読む（利用者の Cargo.toml は書き換えない）。
    assert!(
        app.release_profile.contains("lto"),
        "{:?}",
        app.release_profile
    );
    let body = std::fs::read_to_string(&m).expect("読める");
    let cargo_env = |app: &App, release: bool| -> Vec<(String, String)> {
        let ops = prepare(app, &opts(Action::Build, Os::Ios, release), &ienv()).expect("通る");
        let s = spawns(&ops)[0].clone();
        assert_eq!(s.stage, "cargo");
        s.env
            .iter()
            .filter(|(k, _)| k.starts_with("CARGO_PROFILE_"))
            .map(|(k, v)| (k.clone(), v.to_string_lossy().into_owned()))
            .collect()
    };
    let own = |(k, v): (&str, &str)| (k.to_string(), v.to_string());
    for (set, want) in [
        (vec![], vec![lto, cgu]),
        (vec!["lto"], vec![cgu]),
        (vec!["codegen-units"], vec![lto]),
        (vec!["lto", "codegen-units"], vec![]),
    ] {
        app.release_profile = set.iter().copied().collect();
        let want: Vec<_> = want.into_iter().map(own).collect();
        assert_eq!(cargo_env(&app, true), want, "{set:?}");
        assert!(cargo_env(&app, false).is_empty(), "{set:?}");
    }
    assert_eq!(std::fs::read_to_string(&m).expect("読める"), body);
}

/// [`png`] の色の型（IHDR の 10 バイト目）を `color` にしたもの。2 は RGB、4・6 は透過つき。
fn png_color(w: u32, h: u32, color: u8) -> Vec<u8> {
    let mut v = png(w, h);
    v[25] = color;
    v
}

/// `icon = "icon.png"` を宣言し、`body` を置いたアプリ。
fn icon_app(tag: &str, body: &[u8]) -> PathBuf {
    let m = standalone(
        tag,
        "[package.metadata.fandhe-app.ios]\nbundle-id = \"com.example.myapp\"\nicon = \"icon.png\"\n",
    );
    std::fs::write(m.parent().expect("親").join("icon.png"), body).expect("書き込み");
    m
}

#[test]
fn ios_declared_icon_is_compiled_into_the_app_before_signing() {
    let app = load(&icon_app("ios-icon", &png_color(1024, 1024, 2)), Os::Ios)
        .unwrap_or_else(|e| panic!("{e:?}"));
    let icon = app.ios_icon.clone().expect("読む");
    let ops = prepare(&app, &opts(Action::Build, Os::Ios, false), &ienv()).expect("通る");
    let dir = ios_dir(&app);
    let bundle = dir.join("my-app.app");
    let set = dir.join("icon/Assets.xcassets/AppIcon.appiconset");
    // actool は Info.plist の後・codesign の前（署名がアイコンも封じる）。
    assert_eq!(
        spawns(&ops).iter().map(|s| s.stage).collect::<Vec<_>>(),
        ["cargo", "actool", "codesign"]
    );
    assert!(ops.contains(&Op::Copy {
        from: icon,
        to: set.join("icon.png"),
        within: app.target_dir.clone(),
    }));
    assert!(ops.iter().any(|o| matches!(o, Op::Write { path, body, .. }
        if *path == set.join("Contents.json") && body.contains("\"size\":\"1024x1024\""))));
    let actool = spawns(&ops)[1];
    assert_eq!(actool.program, "xcrun");
    let a = actool.args.join(" ");
    for want in [
        format!("actool --compile {}", bundle.display()),
        "--platform iphonesimulator".into(),
        "--minimum-deployment-target 17.0".into(),
        "--app-icon AppIcon".into(),
        "--target-device iphone --target-device ipad".into(),
    ] {
        assert!(a.contains(&want), "{want}: {a}");
    }
    assert!(
        a.ends_with(&dir.join("icon/Assets.xcassets").display().to_string()),
        "{a}"
    );
    // Info.plist はアイコンを名前で指す。宣言したので空白のアイコンの案内は出さない。
    let Some(Op::Write { body: plist, .. }) = ops
        .iter()
        .find(|o| matches!(o, Op::Write { path, .. } if *path == bundle.join("Info.plist")))
    else {
        panic!("Info.plist を書くはず");
    };
    assert!(plist.contains("<key>CFBundleIcons~ipad</key>"), "{plist}");
    assert!(
        plist.contains("<key>CFBundleIconName</key>\n\t\t\t<string>AppIcon</string>"),
        "{plist}"
    );
    assert!(!ops
        .iter()
        .any(|o| matches!(o, Op::Say(m) if m.contains("アプリアイコンがありません"))));
    // 既に CFBundleIcons があれば、食い違いうるため止める。
    let e = icon_info_plist(plist).expect_err("二重");
    assert!(e.contains("CFBundleIcons"), "{e}");
}

#[test]
fn ios_without_icon_builds_and_says_the_icon_is_missing() {
    let app = gallery(Os::Ios);
    assert_eq!(app.ios_icon, None);
    let ops = prepare(&app, &opts(Action::Build, Os::Ios, false), &ienv()).expect("通る");
    assert!(!spawns(&ops).iter().any(|s| s.stage == "actool"));
    assert!(ops.iter().any(
        |o| matches!(o, Op::Say(m) if m.contains("アプリアイコンがありません") && m.contains("icon = "))
    ));
}

#[test]
fn ios_icon_must_be_an_opaque_1024_png_inside_the_crate() {
    let e = |m: &Path| load(m, Os::Ios).expect_err("止まる").join("\n");
    // 色の型 3（パレット）は透過なしの型でも、IHDR の後の tRNS で透過になる。
    let mut trns = png_color(1024, 1024, 3);
    trns.splice(33..33, *b"\0\0\0\x01tRNS\0crc_");
    let cases: [(&str, Vec<u8>, &str); 5] = [
        ("ios-icon-alpha", png_color(1024, 1024, 6), "透過"),
        ("ios-icon-small", png_color(512, 512, 2), "今は 512x512"),
        ("ios-icon-jpeg", b"\xff\xd8\xff".to_vec(), "PNG ではない"),
        ("ios-icon-gray-alpha", png_color(1024, 1024, 4), "透過"),
        ("ios-icon-trns", trns, "透過"),
    ];
    for (tag, body, want) in cases {
        let got = e(&icon_app(tag, &body));
        assert!(
            got.contains("fandhe-app.ios.icon") && got.contains(want),
            "{tag}: {got}"
        );
    }
    let m = icon_app("ios-icon-missing", &png_color(1024, 1024, 2));
    std::fs::remove_file(m.parent().expect("親").join("icon.png")).expect("消す");
    assert!(e(&m).contains("存在しません"));
    for (tag, toml, want) in [
        ("ios-icon-abs", "[package.metadata.fandhe-app.ios]\nbundle-id = \"com.example.myapp\"\nicon = \"../x.png\"\n", "相対パス"),
        ("macos-icon", "[package.metadata.fandhe-app.ios]\nbundle-id = \"com.example.myapp\"\n[package.metadata.fandhe-app.macos]\nicon = \"icon.png\"\n", "iOS だけ"),
    ] {
        let got = e(&standalone(tag, toml));
        assert!(got.contains(want), "{tag}: {got}");
    }
}

#[test]
fn ios_simulator_env_picks_one_of_several_booted() {
    // simctl の出力から、FANDHE_IOS_SIMULATOR（端末名か UDID）で 1 台を選ぶ。
    let json = r#"{"devices": {
        "com.apple.CoreSimulator.SimRuntime.iOS-26-5": [
            {"udid": "AAAA-1", "name": "iPhone 17 Pro", "state": "Booted", "isAvailable": true},
            {"udid": "BBBB-2", "name": "iPad Air", "state": "Booted", "isAvailable": true},
            {"udid": "CCCC-3", "name": "iPad Air", "state": "Booted", "isAvailable": true}
        ],
        "com.apple.CoreSimulator.SimRuntime.iOS-16-4": [
            {"udid": "DDDD-4", "name": "Old", "state": "Booted", "isAvailable": true}
        ]
    }}"#;
    let booted = parse_booted_simulators(json);
    let pick = |w| choose_simulator(&booted, w);
    // 2 台以上が起動中: 端末名でも UDID（小文字でも）でも 1 台に決まる。
    assert_eq!(pick(Some("iPhone 17 Pro")).expect("名前").udid, "AAAA-1");
    assert_eq!(pick(Some("cccc-3")).expect("UDID").udid, "CCCC-3");
    // 指定なしは今までどおり複数で止まり、変数を案内する。
    let e = pick(None).expect_err("複数");
    assert!(e.contains("FANDHE_IOS_SIMULATOR"), "{e}");
    // 当たらない: 起動中の名前と直し方を出す。値・UDID は出さない。
    let e = pick(Some("iPhone 99")).expect_err("当たらない");
    assert!(
        e.contains("当たりません") && e.contains("iPhone 17 Pro（iOS 26.5）"),
        "{e}"
    );
    assert!(!e.contains("iPhone 99") && !e.contains("AAAA-1"), "{e}");
    // 名前が重なる: 件数と UDID での指定を案内する。
    let e = pick(Some("iPad Air")).expect_err("重なる");
    assert!(e.contains("2 台") && e.contains("UDID"), "{e}");
    assert!(!e.contains("BBBB-2"), "{e}");
    // 当たったものが最小 OS より古い。
    let e = pick(Some("Old")).expect_err("古い");
    assert!(e.contains("Old（iOS 16.4）") && e.contains("17.0"), "{e}");
    // 指定があるのに 1 台も起動していない。
    let e = choose_simulator(&[], Some("iPhone 17 Pro")).expect_err("0 台");
    assert!(e.contains("xcrun simctl boot"), "{e}");
    // 1 台だけでも、指定が当たらなければ止まる（別の端末へ黙って入れない）。
    assert!(choose_simulator(&booted[..1], Some("iPad Air")).is_err());
}

#[test]
fn ios_run_installs_to_the_simulator_named_by_env() {
    let app = gallery(Os::Ios);
    let mut e = ienv();
    e.ios.booted = vec![
        sim("A", (26, 5)),
        Simulator {
            udid: "U2".into(),
            ..sim("B", (26, 5))
        },
    ];
    e.ios.simulator_env = Some("B".into());
    let ops = prepare(&app, &opts(Action::Run, Os::Ios, false), &e).expect("通る");
    let s = simctl(&ops);
    assert!(s[0].args.contains(&"U2".to_string()), "{:?}", s[0].args);
    assert!(s[1].args.contains(&"U2".to_string()), "{:?}", s[1].args);
}

#[test]
fn parses_simctl_booted_devices() {
    let json = r#"{"devices": {
        "com.apple.CoreSimulator.SimRuntime.iOS-26-5": [
            {"udid": "A", "name": "iPhone", "state": "Booted", "isAvailable": true},
            {"udid": "B", "name": "Off", "state": "Shutdown", "isAvailable": true},
            {"udid": "C", "name": "Gone", "state": "Booted", "isAvailable": false}
        ],
        "com.apple.CoreSimulator.SimRuntime.watchOS-11-0": [
            {"udid": "D", "name": "Watch", "state": "Booted", "isAvailable": true}
        ],
        "com.apple.CoreSimulator.SimRuntime.iOS-17": [
            {"udid": "E", "name": "Pad", "state": "Booted"}
        ]
    }}"#;
    let mut got = parse_booted_simulators(json);
    got.sort_by(|a, b| a.udid.cmp(&b.udid));
    assert_eq!(
        got,
        vec![
            Simulator {
                udid: "A".into(),
                name: "iPhone".into(),
                version: (26, 5)
            },
            Simulator {
                udid: "E".into(),
                name: "Pad".into(),
                version: (17, 0)
            },
        ]
    );
    assert!(parse_booted_simulators("not json").is_empty());
}

#[test]
fn check_os_refuses_device_and_non_mac_ios_before_reading_the_app() {
    let o = |os: Os, device: bool| Options {
        device,
        publish: false,
        ..opts(Action::Run, os, false)
    };
    assert_eq!(check_os(&o(Os::Ios, true), Some(Os::Macos)), Ok(Os::Ios));
    assert!(
        check_os(&o(Os::Ios, true), Some(Os::Linux)).expect_err("止まる")[0]
            .contains("macOS でだけ")
    );
    for os in [Os::Android, Os::Macos, Os::Web] {
        assert!(
            check_os(&o(os, true), Some(Os::Macos)).expect_err("止まる")[0]
                .contains("--os ios でだけ")
        );
    }
    for host in [Some(Os::Linux), Some(Os::Windows), None] {
        let p = check_os(&o(Os::Ios, false), host).expect_err("止まる");
        assert_eq!(p.len(), 1);
        assert!(p[0].contains("macOS でだけ"), "{p:?}");
    }
    assert_eq!(check_os(&o(Os::Ios, false), Some(Os::Macos)), Ok(Os::Ios));
    // macOS も gen を走らせるため、ホストと違えばアプリを読む前に止める。
    assert!(
        check_os(&o(Os::Macos, false), Some(Os::Linux)).expect_err("止まる")[0]
            .contains("クロスビルドの実行はできません")
    );
    assert_eq!(
        check_os(&o(Os::Android, false), Some(Os::Linux)),
        Ok(Os::Android)
    );
}

#[test]
fn run_cli_checks_os_before_loading_the_app() {
    // 読めない manifest でも、--device・ホストの不足が gen（cargo metadata）のエラーより先に出る。
    let bad = Path::new(env!("CARGO_TARGET_TMPDIR")).join("no-such-app/Cargo.toml");
    let o = |os: Os, device: bool| Options {
        device,
        publish: false,
        manifest: Some(bad.clone()),
        ..opts(Action::Build, os, false)
    };
    assert!(run_cli(&o(Os::Android, true)).expect_err("止まる")[0].contains("--os ios でだけ"));
    // ホストが macOS でなければ（CI の Linux）、実機でもシミュレータでも gen より先にホストの 1 行で止まる。
    if Os::host() != Some(Os::Macos) {
        for device in [false, true] {
            let p = run_cli(&o(Os::Ios, device)).expect_err("止まる");
            assert_eq!(p.len(), 1);
            assert!(p[0].contains("macOS でだけ"), "{p:?}");
        }
    }
}

/// gallery の gen の Info.plist の `key` の値を `to` に変える（eject で書き換えた Info.plist の代わり）。
fn with_plist(app: &App, from: &str, to: &str) -> App {
    let mut a = app.clone();
    let p = a
        .apple_gen
        .as_mut()
        .expect("生成済み")
        .get_mut("ios/Info.plist")
        .expect("Info.plist");
    assert!(p.contains(from), "{from}");
    *p = p.replace(from, to);
    a
}

#[test]
fn ejected_info_plist_must_match_bundle_id_bin_and_min_os() {
    let app = gallery(Os::Ios);
    let build = opts(Action::Build, Os::Ios, false);
    for (from, to, key) in [
        (
            "<string>com.fandhe.iosapp</string>",
            "<string>com.other.app</string>",
            "CFBundleIdentifier",
        ),
        (
            "<string>fandhe-gallery-desktop</string>",
            "<string>other-bin</string>",
            "CFBundleExecutable",
        ),
        (
            "<string>17.0</string>",
            "<string>18.0</string>",
            "MinimumOSVersion",
        ),
        (
            "<key>MinimumOSVersion</key>",
            "<key>MinimumOSVersionX</key>",
            "MinimumOSVersion",
        ),
    ] {
        let p = errs(prepare(&with_plist(&app, from, to), &build, &ienv()));
        assert_eq!(p.len(), 1, "{p:?}");
        assert!(
            p[0].contains(key) && p[0].contains("eject/ios/Info.plist"),
            "{p:?}"
        );
    }
    // XML のエスケープは戻して比べる（値そのものが同じなら通る）。
    assert!(prepare(&app, &build, &ienv()).is_ok());
}

#[test]
fn simulator_entitlements_adds_application_identifier_only_when_missing() {
    let body = "<plist version=\"1.0\">\n<dict>\n\t<key>com.apple.developer.healthkit</key>\n\t<true/>\n</dict>\n</plist>\n";
    let out = simulator_entitlements(body, "com.example.app").expect("足せる");
    assert_eq!(
        out,
        "<plist version=\"1.0\">\n<dict>\n\t<key>com.apple.developer.healthkit</key>\n\t<true/>\n\t<key>application-identifier</key>\n\t<string>com.example.app</string>\n</dict>\n</plist>\n"
    );
    // 既にあれば（eject で書いた値）そのまま。
    assert_eq!(
        simulator_entitlements(&out, "com.other").expect("通る"),
        out
    );
    assert!(simulator_entitlements("<plist/>", "com.example.app").is_err());
}

#[cfg(unix)]
#[test]
fn copy_refuses_destinations_outside_or_through_symlinks() {
    let t = scratch("copy-within");
    let within = t.join("target");
    let victim = t.join("victim");
    std::fs::create_dir_all(&within).expect("作成");
    std::fs::create_dir_all(&victim).expect("作成");
    std::fs::write(t.join("src.txt"), "s").expect("書き込み");
    let copy = |to: PathBuf| {
        execute(&[Op::Copy {
            from: t.join("src.txt"),
            to,
            within: within.clone(),
        }])
    };
    assert!(copy(t.join("outside.txt"))
        .expect_err("拒否")
        .contains("配下ではない"));
    assert!(!t.join("outside.txt").exists());
    std::os::unix::fs::symlink(&victim, within.join("link")).expect("link");
    assert!(copy(within.join("link/a.txt"))
        .expect_err("拒否")
        .contains("symlink"));
    assert!(!victim.join("a.txt").exists());
    copy(within.join("ok/a.txt")).expect("配下は写せる");
}

#[test]
fn info_plist_checks_read_only_the_top_dict() {
    // 入れ子の dict（`info-plist` の追記）に同名キーが先に出ても、最上位の値で照合する。
    let app = gallery(Os::Ios);
    let build = opts(Action::Build, Os::Ios, false);
    let nested = with_plist(
        &app,
        "<key>CFBundleExecutable</key>",
        "<key>A</key>\n\t<dict>\n\t\t<key>CFBundleExecutable</key>\n\t\t<string>other</string>\n\t\t<key>CFBundleSupportedPlatforms</key>\n\t\t<array/>\n\t</dict>\n\t<key>CFBundleExecutable</key>",
    );
    assert!(prepare(&nested, &build, &ienv()).is_ok());
    // 入れ子の application-identifier は最上位に足すのを妨げない。
    let body = "<plist version=\"1.0\">\n<dict>\n\t<key>A</key>\n\t<dict>\n\t\t<key>application-identifier</key>\n\t\t<string>x</string>\n\t</dict>\n</dict>\n</plist>\n";
    assert!(simulator_entitlements(body, "com.example.app")
        .expect("足せる")
        .contains("<string>com.example.app</string>"));
}

/// iOS の拡張を宣言した機能 crate を 1 つ持つアプリ（`with_ext` が偽なら依存しない）。
/// `extra` は機能 crate の Cargo.toml の末尾に足す宣言（拡張を増やす）。
fn ios_ext_app(tag: &str, with_ext: bool, extra: &str) -> App {
    let dep = if with_ext {
        "[dependencies]\nfandhe-cap-wid = { path = \"wid\" }\n\n"
    } else {
        ""
    };
    let m = standalone(
        tag,
        &format!("{dep}[package.metadata.fandhe-app.ios]\nbundle-id = \"com.example.app\"\n"),
    );
    let wid = m.parent().expect("親").join("wid");
    std::fs::create_dir_all(wid.join("src")).expect("作成");
    std::fs::create_dir_all(wid.join("ext/sub")).expect("作成");
    for (f, body) in [
        ("src/lib.rs", ""),
        ("ext/b.swift", "// b\n"),
        ("ext/a.txt", "x\n"),
        ("ext/sub/a.swift", "// a\n"),
    ] {
        std::fs::write(wid.join(f), body).expect("書き込み");
    }
    std::fs::write(
        wid.join("Cargo.toml"),
        "[package]\nname = \"fandhe-cap-wid\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [package.metadata.fandhe]\nid = \"wid\"\n\n\
         [[package.metadata.fandhe.ios.extensions]]\nname = \"W\"\nbundle-suffix = \"w\"\n\
         deployment-target = \"17.0\"\nsources = [\"ext\"]\nframeworks = [\"WidgetKit\"]\n\
         info-plist = { NSExtension = { NSExtensionPointIdentifier = \"com.apple.widgetkit-extension\" } }\n"
            .to_string()
            + extra,
    )
    .expect("書き込み");
    load(&m, Os::Ios).unwrap_or_else(|e| panic!("{e:?}"))
}

#[test]
fn ios_extensions_are_built_only_for_apps_that_select_them() {
    let build = opts(Action::Build, Os::Ios, false);
    let app = ios_ext_app("ios-ext", true, "");
    let wid = app.manifest.parent().expect("親").join("wid");
    // sources はディレクトリを辿り、.swift だけを並べ替えて持つ。
    assert_eq!(app.ios_extensions.len(), 1);
    assert_eq!(
        app.ios_extensions[0].sources,
        [wid.join("ext/b.swift"), wid.join("ext/sub/a.swift")]
    );
    let ops = prepare(&app, &build, &ienv()).expect("通る");
    let swiftc: Vec<_> = spawns(&ops)
        .into_iter()
        .filter(|s| s.stage == "swiftc")
        .collect();
    assert_eq!(swiftc.len(), 1);
    assert!(swiftc[0].args.contains(&"_NSExtensionMain".to_string()));
    let appex = ios_dir(&app).join("my-app.app/PlugIns/W.appex");
    let Some(Op::Write { body, .. }) = ops
        .iter()
        .find(|o| matches!(o, Op::Write { path, .. } if *path == appex.join("Info.plist")))
    else {
        panic!("拡張の Info.plist を書くはず");
    };
    for w in ["com.example.app.w", "XPC!", "iPhoneSimulator"] {
        assert!(body.contains(w), "{w}: {body}");
    }
    // 宣言した機能を選ばないアプリには、拡張の生成物も組み立ても出ない。
    let plain = ios_ext_app("ios-noext", false, "");
    assert!(plain.ios_extensions.is_empty());
    let files = plain.apple_gen.as_ref().expect("生成する");
    assert!(files.keys().all(|k| !k.starts_with("ios/extensions/")));
    let ops = prepare(&plain, &build, &ienv()).expect("通る");
    assert!(spawns(&ops).iter().all(|s| s.stage != "swiftc"));
    assert!(!ops
        .iter()
        .any(|o| matches!(o, Op::Reset { dir, .. } if dir.ends_with("extensions"))));
}

#[test]
fn ios_share_extension_goes_into_plugins_like_the_widget() {
    // 共有拡張もウィジェットと同じ経路で `.appex` になり、種類（NSExtensionPointIdentifier）を保ったまま入る。
    let share =
        "\n[[package.metadata.fandhe.ios.extensions]]\nname = \"S\"\nbundle-suffix = \"share\"\n\
         deployment-target = \"17.0\"\nsources = [\"ext/sub\"]\nframeworks = [\"UIKit\"]\n\
         info-plist = { NSExtension = { NSExtensionPointIdentifier = \"com.apple.share-services\", \
         NSExtensionPrincipalClass = \"S.ShareViewController\" } }\n";
    let app = ios_ext_app("ios-ext-share", true, share);
    assert_eq!(app.ios_extensions.len(), 2);
    let ops = prepare(&app, &opts(Action::Build, Os::Ios, false), &ienv()).expect("通る");
    let plugins = ios_dir(&app).join("my-app.app/PlugIns");
    for (name, id, kind) in [
        ("W", "com.example.app.w", "com.apple.widgetkit-extension"),
        ("S", "com.example.app.share", "com.apple.share-services"),
    ] {
        let appex = plugins.join(format!("{name}.appex"));
        let Some(Op::Write { body, .. }) = ops
            .iter()
            .find(|o| matches!(o, Op::Write { path, .. } if *path == appex.join("Info.plist")))
        else {
            panic!("{name} の Info.plist を書くはず");
        };
        for w in [id, kind, "XPC!", "iPhoneSimulator"] {
            assert!(body.contains(w), "{name} {w}: {body}");
        }
        assert!(ops
            .iter()
            .any(|o| matches!(o, Op::Copy { to, .. } if *to == appex.join(name))));
        assert!(spawns(&ops).iter().any(|s| s.stage == "swiftc"
            && s.args.contains(&name.to_string())
            && s.args.contains(&"_NSExtensionMain".to_string())));
        assert!(spawns(&ops)
            .iter()
            .any(|s| s.stage == "codesign-extension"
                && s.args.contains(&appex.display().to_string())));
    }
    // 拡張は両方とも本体より先に署名する（--deep を使わない）。
    let stages: Vec<_> = spawns(&ops).iter().map(|s| s.stage).collect();
    assert_eq!(
        stages,
        [
            "cargo",
            "swiftc",
            "swiftc",
            "codesign-extension",
            "codesign-extension",
            "codesign"
        ]
    );
}

#[test]
fn ios_app_intents_extension_gets_its_metadata_before_signing() {
    // AppIntents を使う拡張だけ、定数を抽出して `Metadata.appintents` を作り、署名より前に `.appex` へ入れる。
    let control = "\n[[package.metadata.fandhe.ios.extensions]]\nname = \"C\"\nbundle-suffix = \"c\"\n\
         deployment-target = \"18.0\"\nsources = [\"ext/sub\"]\nframeworks = [\"WidgetKit\", \"AppIntents\"]\n\
         info-plist = { NSExtension = { NSExtensionPointIdentifier = \"com.apple.widgetkit-extension\" } }\n";
    let app = ios_ext_app("ios-ext-intents", true, control);
    let build = opts(Action::Build, Os::Ios, false);
    let ops = prepare(&app, &build, &ienv()).expect("通る");
    let ext = ios_dir(&app).join("extensions");
    let bin = ext.join("C").display().to_string();
    let steps = spawns(&ops);
    let swiftc = |name: &str| {
        steps
            .iter()
            .find(|s| s.stage == "swiftc" && s.args.contains(&name.to_string()))
            .expect("swiftc")
    };
    assert!(swiftc("C")
        .args
        .contains(&format!("{bin}.swiftconstvalues")));
    assert!(swiftc("C").args.contains(&"-wmo".to_string()));
    assert!(!swiftc("W").args.contains(&"-wmo".to_string()));
    let meta: Vec<_> = steps.iter().filter(|s| s.stage == "appintents").collect();
    assert_eq!(meta.len(), 1);
    for w in [
        "appintentsmetadataprocessor",
        "27A9275",
        "arm64-apple-ios18.0-simulator",
        &bin,
    ] {
        assert!(
            meta[0].args.contains(&w.to_string()),
            "{w}: {:?}",
            meta[0].args
        );
    }
    // 抽出（swiftc）→ メタデータ → `.appex` へ写す → 拡張の署名、の順。
    let pos = |f: &dyn Fn(&Op) -> bool| ops.iter().position(f).expect("ある");
    let appex = ios_dir(&app).join("my-app.app/PlugIns/C.appex");
    let made = pos(&|o| matches!(o, Op::Spawn(s) if s.stage == "appintents"));
    let copied = pos(&|o| {
        matches!(o, Op::CopyDir { from, to }
            if *from == ext.join("C.intents/Metadata.appintents") && *to == appex.join("Metadata.appintents"))
    });
    let signed = pos(&|o| {
        matches!(o, Op::Spawn(s) if s.stage == "codesign-extension"
            && s.args.contains(&appex.display().to_string()))
    });
    assert!(
        pos(
            &|o| matches!(o, Op::Spawn(s) if s.stage == "swiftc" && s.args.contains(&"C".to_string()))
        ) < made
    );
    assert!(made < copied && copied < signed);
    // 道具が見つからなければ組み立て前に止める。
    let mut e = ienv();
    e.ios.intents = None;
    let p = errs(prepare(&app, &build, &e));
    assert_eq!(p.len(), 1, "{p:?}");
    assert!(p[0].contains("拡張 C の App Intents"), "{p:?}");
}

#[test]
fn xcode_build_reads_the_build_version() {
    assert_eq!(
        xcode_build("Xcode 27.0\nBuild version 27A9275\n").as_deref(),
        Some("27A9275")
    );
    assert_eq!(xcode_build("Xcode 27.0\n"), None);
    assert_eq!(xcode_build("Build version \n"), None);
}

#[test]
fn ios_extension_info_plist_must_match_what_is_bundled() {
    // eject で確定値にした値が、同梱する実行体名・bundle id・コンパイル時の最小 OS と食い違えば組み立て前に止める。
    let build = opts(Action::Build, Os::Ios, false);
    let base = ios_ext_app("ios-ext-plist", true, "");
    let key = "ios/extensions/W/Info.plist";
    let gen = base.apple_gen.as_ref().expect("生成済み")[key].clone();
    for (from, to, name) in [
        ("$(EXECUTABLE_NAME)", "Other", "CFBundleExecutable"),
        (
            "$(PRODUCT_BUNDLE_IDENTIFIER)",
            "com.example.other",
            "CFBundleIdentifier",
        ),
        (
            "<dict>",
            "<dict>\n\t<key>MinimumOSVersion</key>\n\t<string>16.0</string>",
            "MinimumOSVersion",
        ),
    ] {
        assert!(gen.contains(from), "{from}: {gen}");
        let mut app = base.clone();
        app.apple_gen
            .as_mut()
            .expect("生成済み")
            .insert(key.into(), gen.replacen(from, to, 1));
        let p = errs(prepare(&app, &build, &ienv()));
        assert_eq!(p.len(), 1, "{p:?}");
        assert!(
            p[0].contains(name) && p[0].contains("eject/ios/extensions/W/Info.plist"),
            "{p:?}"
        );
    }
}

#[test]
fn ios_device_build_signs_each_extension_with_its_profile_before_the_app() {
    let app = gallery_device();
    let ops = prepare(&app, &device_opts(Action::Build), &denv()).expect("通る");
    let dir = ios_dir(&app);
    let bundle = dir.join("fandhe-gallery.app");
    let within = app.target_dir.clone();
    let files = app.apple_gen.as_ref().expect("生成する");
    assert_eq!(
        spawns(&ops).iter().map(|s| s.stage).collect::<Vec<_>>(),
        [
            "cargo",
            "swiftc",
            "swiftc",
            "swiftc",
            "swiftc",
            // quick-settings-tile のコントロールは AppIntents を使う。
            "appintents",
            "swiftc",
            "codesign-extension",
            "codesign-extension",
            "codesign-extension",
            "codesign-extension",
            "codesign-extension",
            "codesign"
        ]
    );
    assert!(!ops
        .iter()
        .any(|o| matches!(o, Op::Say(m) if m.contains("拡張"))));
    // 実機の SDK・triple で作り、entitlements は実行体に埋めない（署名に入れる）。
    let swiftc = spawns(&ops)
        .into_iter()
        .find(|s| s.stage == "swiftc" && s.args.contains(&"FandheTextWidget".to_string()))
        .expect("swiftc");
    for w in ["iphoneos", "arm64-apple-ios17.0", "_NSExtensionMain"] {
        assert!(swiftc.args.iter().any(|a| a == w), "{w}: {:?}", swiftc.args);
    }
    assert!(
        !swiftc
            .args
            .iter()
            .any(|a| a.contains("simulator") || a == "-sectcreate"),
        "{:?}",
        swiftc.args
    );
    let appex = bundle.join("PlugIns/FandheTextWidget.appex");
    let ext = app
        .ios_extensions
        .iter()
        .find(|e| e.name == "FandheTextWidget")
        .expect("home-widget の拡張");
    let plist = device_extension_info_plist(
        &files["ios/extensions/FandheTextWidget/Info.plist"],
        ext,
        "com.fandhe.iosapp",
        &device_info_plist(&files["ios/Info.plist"]).expect("足せる"),
    )
    .expect("解ける");
    let plist = xcode_info_plist(&plist, &stamp(), true).expect("足せる");
    assert!(plist.contains("<string>iPhoneOS</string>") && !plist.contains("iPhoneSimulator"));
    // 拡張は実行時に `FandheAppGroups` から ID を引く。署名で見る App Group と同じ値。
    assert!(
        plist.contains("<key>FandheAppGroups</key>")
            && plist.contains("<string>group.com.fandhe.widget</string>")
            && !plist.contains("FandheAppGroupIdentifier"),
        "{plist}"
    );
    assert!(ops.contains(&Op::Write {
        path: appex.join("Info.plist"),
        within: within.clone(),
        body: plist,
    }));
    // 拡張のプロファイルを同梱し、その entitlements（App ID は拡張の bundle id、App Group は宣言の値）で署名する。
    let copy = Op::Sealed(Box::new(Op::Copy {
        from: ext_profile_path("text"),
        to: appex.join("embedded.mobileprovision"),
        within: within.clone(),
    }));
    assert!(ops.contains(&copy));
    let ent = dir.join("extensions/FandheTextWidget.entitlements");
    let body = ops
        .iter()
        .find_map(|o| match o {
            Op::Write { path, body, .. } if *path == ent => Some(body.clone()),
            _ => None,
        })
        .expect("entitlements を書く");
    assert!(
        body.contains("<string>FAKETEAM01.com.fandhe.iosapp.text</string>"),
        "{body}"
    );
    assert!(
        body.contains("<string>group.com.fandhe.widget</string>"),
        "{body}"
    );
    assert!(!body.contains("group.com.fandhe.share"), "{body}");
    let sign = Op::Sealed(Box::new(Op::Spawn(Step {
        stage: "codesign-extension",
        program: "codesign".into(),
        args: vec![
            "--force".into(),
            "--sign".into(),
            IDENTITY.into(),
            "--entitlements".into(),
            ent.display().to_string(),
            "--timestamp=none".into(),
            appex.display().to_string(),
        ],
        env: vec![],
    })));
    let pos = |o: &Op| ops.iter().position(|x| x == o).expect("ある");
    let main = ops
        .iter()
        .position(
            |o| matches!(o, Op::Sealed(b) if matches!(&**b, Op::Spawn(s) if s.stage == "codesign")),
        )
        .expect("本体の署名");
    assert!(pos(&copy) < pos(&sign) && pos(&sign) < main);
}

#[test]
fn ios_device_extension_profiles_are_checked_before_building() {
    let app = gallery_device();
    let build = device_opts(Action::Build);
    // 拡張のプロファイルが無い・読めない・別の bundle id 向け・App Group が無い。
    let mut e = denv();
    let s = &mut e.ios.signing.extension_profiles;
    s.remove(&extension_profile_var("text"));
    s.get_mut(&extension_profile_var("share"))
        .expect("ある")
        .plist = None;
    s.get_mut(&extension_profile_var("liveactivity"))
        .expect("ある")
        .plist = Some(profile_plist("FAKETEAM01.com.other.app", ""));
    let p = errs(prepare(&app, &build, &e));
    assert_eq!(p.len(), 3, "{p:?}");
    let has = |want: &[&str]| p.iter().any(|l| want.iter().all(|w| l.contains(w)));
    assert!(
        has(&[
            "FANDHE_IOS_PROVISIONING_PROFILE_TEXT がありません",
            "FandheTextWidget"
        ]),
        "{p:?}"
    );
    assert!(
        has(&["FANDHE_IOS_PROVISIONING_PROFILE_SHARE のファイルを読めません"]),
        "{p:?}"
    );
    assert!(
        has(&[
            "FANDHE_IOS_PROVISIONING_PROFILE_LIVEACTIVITY（拡張 FandheLiveActivity）",
            "`com.fandhe.iosapp.liveactivity` 向けではありません"
        ]),
        "{p:?}"
    );
    assert_no_values(&p);
    // App Group の宣言がプロファイルの App Group に無い（キーはあっても止める）。
    let mut e = denv();
    let other = kits().replace("group.com.fandhe.widget", "group.com.other.widget");
    e.ios
        .signing
        .extension_profiles
        .get_mut(&extension_profile_var("text"))
        .expect("ある")
        .plist = Some(profile_plist("FAKETEAM01.*", &other));
    e.ios.signing.profile_plist = Some(profile_plist("FAKETEAM01.*", &other));
    let p = errs(prepare(&app, &build, &e));
    assert_eq!(p.len(), 2, "{p:?}");
    assert!(
        p.iter().all(|l| l.contains(
            "App Group（group.com.fandhe.widget）がプロビジョニングプロファイルにありません"
        )),
        "{p:?}"
    );
    assert!(
        p[1].starts_with("FANDHE_IOS_PROVISIONING_PROFILE_TEXT"),
        "{p:?}"
    );
    assert_no_values(&p);
}

#[test]
fn ios_device_profile_without_a_declared_entitlement_stops() {
    let build = device_opts(Action::Build);
    // 偽プロファイルは gen の宣言から作るので、宣言どおりなら通る。
    prepare(&gallery_device(), &build, &denv()).expect("通る");
    // プロファイルに無い entitlement を機能が宣言すると、今までどおり止める。
    let mut app = gallery_device();
    let ents = app
        .apple_gen
        .as_mut()
        .expect("生成済み")
        .get_mut("ios/App.entitlements")
        .expect("ある");
    let at = ents.rfind("</dict>").expect("dict がある");
    ents.insert_str(at, "\t<key>com.example.not-in-profile</key>\n\t<true/>\n");
    let p = errs(prepare(&app, &build, &denv()));
    assert_eq!(p.len(), 1, "{p:?}");
    assert!(
        p[0].contains("機能が使う entitlements がプロビジョニングプロファイルにありません")
            && p[0].contains("com.example.not-in-profile"),
        "{p:?}"
    );
    assert_no_values(&p);
}

#[test]
fn extension_profile_var_follows_the_bundle_suffix() {
    assert_eq!(
        extension_profile_var("live-activity"),
        "FANDHE_IOS_PROVISIONING_PROFILE_LIVE_ACTIVITY"
    );
    assert_eq!(
        extension_profile_var("share"),
        "FANDHE_IOS_PROVISIONING_PROFILE_SHARE"
    );
}

#[test]
fn ios_gen_resolves_dependencies_with_the_simulator_triple() {
    // シミュレータでだけ効く依存（`target_abi = "sim"`）の宣言も、ビルドと同じく設定に入る。
    let m = standalone(
        "ios-sim-dep",
        "[target.'cfg(all(target_os = \"ios\", target_abi = \"sim\"))'.dependencies]\n\
         fandhe-cap-cam = { path = \"cam\" }\n\n\
         [package.metadata.fandhe-app.ios]\nbundle-id = \"com.example.app\"\n\n\
         [package.metadata.fandhe-app.ios.usage-descriptions]\nNSCameraUsageDescription = \"camera\"\n",
    );
    let cam = m.parent().expect("親").join("cam");
    std::fs::create_dir_all(cam.join("src")).expect("作成");
    std::fs::write(cam.join("src/lib.rs"), "").expect("書き込み");
    std::fs::write(
        cam.join("Cargo.toml"),
        "[package]\nname = \"fandhe-cap-cam\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [package.metadata.fandhe]\nid = \"cam\"\n\n\
         [package.metadata.fandhe.ios]\nusage-descriptions = [\"NSCameraUsageDescription\"]\n",
    )
    .expect("書き込み");
    let app = load(&m, Os::Ios).unwrap_or_else(|e| panic!("{e:?}"));
    let plist = &app.apple_gen.as_ref().expect("生成済み")["ios/Info.plist"];
    assert!(plist.contains("NSCameraUsageDescription"), "{plist}");
    // --device は実機の triple で解く（シミュレータでだけ効く依存は入らない）。
    let o = Options {
        device: true,
        manifest: Some(m.clone()),
        ..opts(Action::Build, Os::Ios, false)
    };
    let app = load_app(&o, Os::Ios).unwrap_or_else(|e| panic!("{e:?}"));
    let plist = &app.apple_gen.as_ref().expect("生成済み")["ios/Info.plist"];
    assert!(!plist.contains("NSCameraUsageDescription"), "{plist}");
}

#[test]
fn empty_self_closing_top_dict_accepts_inserted_keys() {
    // eject で entitlement をすべて消した `<dict/>` も有効な plist。展開してから足す。
    let out = simulator_entitlements("<plist version=\"1.0\"><dict/></plist>", "com.example.app")
        .expect("足せる");
    assert_eq!(
        out,
        "<plist version=\"1.0\"><dict>\n\t<key>application-identifier</key>\n\t<string>com.example.app</string>\n</dict></plist>"
    );
    assert!(
        simulator_info_plist("<plist version=\"1.0\"><dict /></plist>")
            .expect("足せる")
            .contains("<key>CFBundleSupportedPlatforms</key>")
    );
}

#[test]
fn plist_insertion_ignores_closing_tags_in_comments() {
    // コメントの中の `</dict>` は最上位の終わりではない。キーは実際の dict に入る。
    let body = "<plist><dict/></plist><!-- </dict> -->";
    let out = simulator_entitlements(body, "com.example.app").expect("足せる");
    assert!(
        out.starts_with("<plist><dict>\n\t<key>application-identifier</key>"),
        "{out}"
    );
    let body = "<plist>\n<dict>\n\t<key>A</key>\n\t<string>x</string>\n</dict>\n</plist>\n<!-- </dict> -->\n";
    let out = simulator_info_plist(body).expect("足せる");
    assert!(
        out.contains("<string>iPhoneSimulator</string>\n\t</array>\n</dict>\n</plist>"),
        "{out}"
    );
}

// ---- iOS 実機。値はすべて作り物 ----

const IDENTITY: &str = "Apple Development: Fake Person (FAKE000000)";
const PROFILE: &str = "/fake/secret-dir/dev.mobileprovision";
const DEVICE: &str = "FAKE0000-1111-2222-3333-444444444444";

/// 復号した開発用プロファイル（作り物。ワイルドカードの App ID、gallery の宣言する entitlements を含む）。
fn profile_plist(app_id: &str, extra: &str) -> String {
    format!(
        "<?xml version=\"1.0\"?>\n<plist version=\"1.0\">\n<dict>\n\t<key>Name</key>\n\t<string>fake</string>\n\t<key>Entitlements</key>\n\t<dict>\n\t\t<key>application-identifier</key>\n\t\t<string>{app_id}</string>\n\t\t<key>com.apple.developer.team-identifier</key>\n\t\t<string>FAKETEAM01</string>\n\t\t<key>get-task-allow</key>\n\t\t<true/>\n\t\t<key>keychain-access-groups</key>\n\t\t<array>\n\t\t\t<string>FAKETEAM01.*</string>\n\t\t</array>\n{extra}\t</dict>\n\t<key>ProvisionedDevices</key>\n\t<array>\n\t\t<string>x</string>\n\t</array>\n</dict>\n</plist>\n"
    )
}

/// カタログが宣言する entitlements 全部（gen の `ios/App.entitlements` の dict の中身）。プロファイルが機能の
/// entitlements をすべて持つ状態を作る。機能を足しても試験を直さずに済むよう、宣言から作る。
fn kits() -> &'static str {
    static KITS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    KITS.get_or_init(|| {
        let app = gallery_device();
        let body = &app.apple_gen.as_ref().expect("生成済み")["ios/App.entitlements"];
        let inner = body
            .split_once("<dict>")
            .and_then(|(_, r)| r.rsplit_once("</dict>"))
            .expect("dict がある")
            .0;
        format!("{}\n", inner.trim_matches('\n'))
    })
}

fn device_opts(action: Action) -> Options {
    Options {
        device: true,
        ..opts(action, Os::Ios, false)
    }
}

fn gallery_device() -> App {
    load_app(&device_opts(Action::Build), Os::Ios).unwrap_or_else(|e| panic!("{e:?}"))
}

/// gallery の拡張（bundle-suffix）。
const EXT_SUFFIXES: [&str; 5] = ["control", "fileprovider", "liveactivity", "share", "text"];

fn ext_profile_path(suffix: &str) -> PathBuf {
    PathBuf::from(format!("/fake/secret-dir/{suffix}.mobileprovision"))
}

/// すべてそろった実機の環境（署名 2 つ・拡張ごとのプロファイル・読めるプロファイル・接続中の実機 1 台）。
fn denv() -> Env {
    let mut e = env(Os::Macos, &["rustup", "xcrun"], "0");
    e.installed_targets = Some(BTreeSet::from(["aarch64-apple-ios".to_string()]));
    e.ios = IosEnv {
        arch: "aarch64".into(),
        sdk: true,
        devicectl: true,
        devices: vec![DEVICE.into()],
        intents: Some(intents_tools()),
        xcode: Some(stamp()),
        signing: Signing {
            identity: Some(IDENTITY.into()),
            identity_matches: 1,
            distribution: false,
            profile: Some(PROFILE.into()),
            profile_plist: Some(profile_plist("FAKETEAM01.*", kits())),
            extension_profiles: EXT_SUFFIXES
                .map(|x| {
                    (
                        extension_profile_var(x),
                        Profile {
                            path: ext_profile_path(x),
                            plist: Some(profile_plist("FAKETEAM01.*", kits())),
                        },
                    )
                })
                .into(),
        },
        ..IosEnv::default()
    };
    e
}

/// エラーに署名 ID・プロファイルのパス・端末の識別子を出さない。
fn assert_no_values(p: &[String]) {
    for l in p {
        for v in [IDENTITY, "secret-dir", DEVICE, "FAKETEAM01"] {
            assert!(!l.contains(v), "{v} が出ている: {l}");
        }
    }
}

#[test]
fn ios_device_compiles_the_icon_for_iphoneos_before_the_real_signature() {
    let mut app = gallery_device();
    app.ios_icon = Some(PathBuf::from("/icon.png"));
    let ops = prepare(&app, &device_opts(Action::Build), &denv()).expect("通る");
    let steps = app_spawns(&ops);
    assert_eq!(
        steps.iter().map(|s| s.stage).collect::<Vec<_>>(),
        ["cargo", "actool", "codesign"]
    );
    assert!(steps[1].args.join(" ").contains("--platform iphoneos"));
}

#[test]
fn ios_device_build_bundles_the_profile_and_signs_with_its_entitlements() {
    let app = gallery_device();
    let ops = prepare(&app, &device_opts(Action::Build), &denv()).expect("通る");
    let dir = ios_dir(&app);
    let bundle = dir.join("fandhe-gallery.app");
    let within = app.target_dir.clone();
    let files = app.apple_gen.as_ref().expect("生成する");
    // 実機の triple。entitlements は実行体に埋めない（リンク引数が無い）。拡張は別の試験で見る。
    let steps = app_spawns(&ops);
    assert_eq!(
        steps.iter().map(|s| s.stage).collect::<Vec<_>>(),
        ["cargo", "codesign"]
    );
    assert_eq!(
        steps[0].args,
        [
            "rustc",
            "--bin",
            "fandhe-gallery-desktop",
            "--target",
            "aarch64-apple-ios",
            "--manifest-path",
            &app.manifest.display().to_string()
        ]
    );
    assert!(!ops
        .iter()
        .any(|o| matches!(o, Op::Reset { dir: d, .. } if d.ends_with("entitlements"))));
    assert!(ops.contains(&Op::Copy {
        from: app
            .target_dir
            .join("aarch64-apple-ios/debug/fandhe-gallery-desktop"),
        to: bundle.join("fandhe-gallery-desktop"),
        within: within.clone(),
    }));
    let plist = device_info_plist(&files["ios/Info.plist"]).expect("足せる");
    let plist = xcode_info_plist(&plist, &stamp(), true).expect("足せる");
    assert!(plist.contains("<string>iPhoneOS</string>"));
    assert!(ops.contains(&Op::Write {
        path: bundle.join("Info.plist"),
        within: within.clone(),
        body: plist,
    }));
    assert!(ops.contains(&Op::Sealed(Box::new(Op::Copy {
        from: PROFILE.into(),
        to: bundle.join("embedded.mobileprovision"),
        within: within.clone(),
    }))));
    let ent = dir.join("device.entitlements");
    let body = ops
        .iter()
        .find_map(|o| match o {
            Op::Write { path, body, .. } if *path == ent => Some(body.clone()),
            _ => None,
        })
        .expect("entitlements を書く");
    // プロファイルの Entitlements で、ワイルドカードの App ID とキーチェーンのグループを bundle id に置き換えたもの。
    assert!(body.contains(
        "<key>application-identifier</key>\n\t\t<string>FAKETEAM01.com.fandhe.iosapp</string>"
    ));
    assert!(
        body.contains("<key>keychain-access-groups</key>\n\t\t<array>\n\t\t\t<string>FAKETEAM01.com.fandhe.iosapp</string>")
            && !body.contains(".*")
            && body.contains("get-task-allow"),
        "{body}"
    );
    assert!(!body.contains("ProvisionedDevices") && !body.contains("<key>Name</key>"));
    assert_eq!(
        steps[1].args,
        [
            "--force",
            "--sign",
            IDENTITY,
            "--entitlements",
            &ent.display().to_string(),
            "--timestamp=none",
            &bundle.display().to_string()
        ]
    );
    // 書き込みは .app の作り直しの後（コンパイルに失敗しても前回の .app を消さない）。
    let pos = |f: &dyn Fn(&Op) -> bool| ops.iter().position(f).expect("ある");
    let reset = pos(&|o| matches!(o, Op::Reset { dir: d, .. } if *d == bundle));
    let copy = pos(
        &|o| matches!(o, Op::Sealed(b) if matches!(&**b, Op::Copy { to, .. } if to.ends_with("embedded.mobileprovision"))),
    );
    let sign = pos(
        &|o| matches!(o, Op::Sealed(b) if matches!(&**b, Op::Spawn(s) if s.stage == "codesign")),
    );
    assert!(reset < copy && copy < sign);
    assert!(ops
        .iter()
        .any(|o| matches!(o, Op::Say(m) if m.starts_with("iOS 実機向けの成果物"))));
}

#[test]
fn ios_device_run_installs_and_launches_with_devicectl() {
    let app = gallery_device();
    let ops = prepare(&app, &device_opts(Action::Run), &denv()).expect("通る");
    let bundle = ios_dir(&app).join("fandhe-gallery.app");
    let steps = app_spawns(&ops);
    assert_eq!(
        steps.iter().map(|s| s.stage).collect::<Vec<_>>(),
        ["cargo", "codesign", "devicectl-install", "devicectl-launch"]
    );
    assert_eq!(steps[2].program, "xcrun");
    assert_eq!(
        steps[2].args,
        [
            "devicectl",
            "device",
            "install",
            "app",
            "--device",
            DEVICE,
            &bundle.display().to_string()
        ]
    );
    assert_eq!(
        steps[3].args,
        [
            "devicectl",
            "device",
            "process",
            "launch",
            "--device",
            DEVICE,
            "--terminate-existing",
            "com.fandhe.iosapp"
        ]
    );
    // 案内に端末の識別子を出さない。
    assert!(!ops
        .iter()
        .any(|o| matches!(o, Op::Say(m) if m.contains(DEVICE))));
}

#[test]
fn ios_device_prerequisites_are_all_collected_without_values() {
    let app = gallery_device();
    let run = device_opts(Action::Run);
    // 署名 2 つ・拡張のプロファイル 5 つと端末が無ければ、8 行。無署名では作らない。
    let mut e = denv();
    e.ios.signing = Signing::default();
    e.ios.devices.clear();
    let p = errs(prepare(&app, &run, &e));
    assert_eq!(p.len(), 8, "{p:?}");
    assert!(
        p[3..]
            .iter()
            .all(|l| l.starts_with("FANDHE_IOS_PROVISIONING_PROFILE_")),
        "{p:?}"
    );
    assert!(p[0].contains("接続中の iOS 実機がありません"), "{p:?}");
    assert!(
        p[1].contains("FANDHE_IOS_CODESIGN_IDENTITY がありません"),
        "{p:?}"
    );
    assert!(
        p[2].contains("FANDHE_IOS_PROVISIONING_PROFILE がありません"),
        "{p:?}"
    );
    // build は端末を見ないが、署名は見る。
    let p = errs(prepare(&app, &device_opts(Action::Build), &e));
    assert_eq!(p.len(), 7, "{p:?}");
    // 設定してあっても、キーチェーンに無い・プロファイルが読めない。
    let mut e = denv();
    e.ios.signing.identity_matches = 0;
    e.ios.signing.profile_plist = None;
    let p = errs(prepare(&app, &run, &e));
    assert_eq!(p.len(), 2, "{p:?}");
    assert!(
        p[0].contains("キーチェーン") && p[1].contains("読めません"),
        "{p:?}"
    );
    assert_no_values(&p);
    // 署名 ID が複数の証明書に当たる（codesign が候補の証明書名を出す前に、件数だけで止める）。
    let mut e = denv();
    e.ios.signing.identity_matches = 2;
    let p = errs(prepare(&app, &run, &e));
    assert!(p.len() == 1 && p[0].contains("2 件に当たります"), "{p:?}");
    assert_no_values(&p);
    // プロファイルが別の bundle id 向け・機能の entitlements が無い。
    let mut e = denv();
    e.ios.signing.profile_plist = Some(profile_plist("FAKETEAM01.com.other.app", ""));
    let p = errs(prepare(&app, &run, &e));
    assert_eq!(p.len(), 2, "{p:?}");
    assert!(
        p[0].contains("`com.fandhe.iosapp` 向けではありません"),
        "{p:?}"
    );
    assert!(
        p[1].contains("com.apple.developer.healthkit・com.apple.developer.homekit"),
        "{p:?}"
    );
    assert_no_values(&p);
    // 端末が複数・devicectl・SDK・Rust の target。
    let mut e = denv();
    e.ios.devices.push("FAKE-2".into());
    let p = errs(prepare(&app, &run, &e));
    assert!(p[0].contains("2 台") && !p[0].contains("FAKE-2"), "{p:?}");
    assert_no_values(&p);
    let mut e = denv();
    e.ios.devicectl = false;
    assert!(errs(prepare(&app, &run, &e))[0].contains("devicectl が使えません"));
    let mut e = denv();
    e.ios.sdk = false;
    assert!(errs(prepare(&app, &run, &e))[0].contains("iOS（実機）の SDK"));
    let mut e = denv();
    e.installed_targets = Some(BTreeSet::new());
    assert!(errs(prepare(&app, &run, &e))[0].contains("rustup target add aarch64-apple-ios`"));
    // 実機の環境はシミュレータを要らない（simctl・起動中のシミュレータが無くても通る）。
    assert!(prepare(&app, &run, &denv()).is_ok());
}

/// 署名 ID・プロファイルのパス・端末の識別子を含む手順は、汎用の Spawn・Copy に載せない
/// （汎用の経路は失敗理由に写し元を書き、子の出力を流すため、値が出る）。
#[test]
fn ios_device_values_travel_only_in_sealed_steps() {
    let app = gallery_device();
    let ops = prepare(&app, &device_opts(Action::Run), &denv()).expect("通る");
    let carrying: Vec<&Op> = ops
        .iter()
        .filter(|o| {
            let d = format!("{o:?}");
            [IDENTITY, "secret-dir", DEVICE]
                .iter()
                .any(|v| d.contains(v))
        })
        .collect();
    // 拡張 5 つと本体のプロファイルの同梱・codesign、devicectl の install と launch。
    assert_eq!(carrying.len(), 14, "{carrying:?}");
    for o in carrying {
        assert!(!matches!(o, Op::Spawn(_) | Op::Copy { .. }), "{o:?}");
    }
}

/// プロファイルを写せなくても、失敗理由にそのパスを出さない。
#[test]
fn ios_device_profile_copy_failure_does_not_show_the_path() {
    let app = gallery_device();
    let ops = prepare(&app, &device_opts(Action::Build), &denv()).expect("通る");
    let op = ops
        .iter()
        .find(|o| format!("{o:?}").contains(PROFILE))
        .expect("プロファイルを同梱する");
    // PROFILE は作り物のパスで、存在しないため写せない。
    let e = execute(std::slice::from_ref(op)).expect_err("写せない");
    assert!(
        !e.contains("secret-dir") && !e.contains("dev.mobileprovision"),
        "{e}"
    );
}

#[test]
fn device_entitlements_follow_the_profile() {
    let b = "com.example.app";
    // App ID が完全一致ならそのまま、前方一致のワイルドカードは置き換える。
    let exact =
        device_entitlements(&profile_plist("T.com.example.app", ""), b, None).expect("通る");
    assert!(exact.contains("<string>T.com.example.app</string>"));
    let prefix = device_entitlements(&profile_plist("T.com.example.*", ""), b, None).expect("通る");
    assert!(
        prefix.contains("<string>T.com.example.app</string>") && !prefix.contains("com.example.*")
    );
    assert!(prefix.starts_with("<?xml") && prefix.trim_end().ends_with("</plist>"));
    for bad in ["T.com.other.*", "T.com.example.ap", "nodot"] {
        assert!(
            device_entitlements(&profile_plist(bad, ""), b, None).is_err(),
            "{bad}"
        );
    }
    // 求める entitlements のうち、プロファイルに無いキーだけを挙げる（application-identifier は数えない）。
    let wanted = "<plist>\n<dict>\n\t<key>application-identifier</key>\n\t<string>x</string>\n\t<key>get-task-allow</key>\n\t<true/>\n\t<key>com.apple.developer.nfc</key>\n\t<array/>\n</dict>\n</plist>\n";
    let p = device_entitlements(&profile_plist("T.*", ""), b, Some(wanted)).expect_err("止まる");
    assert_eq!(p.len(), 1);
    assert!(p[0].contains("（com.apple.developer.nfc）"), "{p:?}");
    // 宣言したキーの値は、プロファイルの値（`*`・候補の配列）に代えて宣言した値にする。
    let domains = "\t\t<key>com.apple.developer.associated-domains</key>\n\t\t<string>*</string>\n\t\t<key>com.apple.developer.icloud-container-environment</key>\n\t\t<array>\n\t\t\t<string>Development</string>\n\t\t\t<string>Production</string>\n\t\t</array>\n";
    let wanted = "<plist><dict><key>application-identifier</key><string>x</string><key>com.apple.developer.associated-domains</key><array><string>applinks:example.com</string></array><key>com.apple.developer.icloud-container-environment</key><string>Development</string><key>get-task-allow</key><integer>1</integer></dict></plist>";
    let out = device_entitlements(&profile_plist("T.*", domains), b, Some(wanted)).expect("通る");
    assert!(out.contains("<key>com.apple.developer.associated-domains</key>\n\t\t<array><string>applinks:example.com</string></array>"), "{out}");
    assert!(out.contains("<key>com.apple.developer.icloud-container-environment</key>\n\t\t<string>Development</string>\n\t</dict>"), "{out}");
    assert!(
        !out.contains("Production") && !out.contains("<true/>"),
        "{out}"
    );
    assert!(
        out.contains("<string>T.com.example.app</string>") && !out.contains("<string>x</string>")
    );
    assert!(
        out.contains("<key>get-task-allow</key>\n\t\t<integer>1</integer>"),
        "{out}"
    );
    // 宣言した値の Xcode の変数は、プロファイルの Team ID（application-identifier の接頭辞 T ではない）と bundle id に置き換える。
    let kvs = "\t\t<key>com.apple.developer.ubiquity-kvstore-identifier</key>\n\t\t<string>T.*</string>\n";
    let wanted = "<plist><dict><key>com.apple.developer.ubiquity-kvstore-identifier</key><string>$(TeamIdentifierPrefix)$(CFBundleIdentifier)</string></dict></plist>";
    let out = device_entitlements(&profile_plist("T.*", kvs), b, Some(wanted)).expect("通る");
    assert!(
        out.contains("<key>com.apple.developer.ubiquity-kvstore-identifier</key>\n\t\t<string>FAKETEAM01.com.example.app</string>"),
        "{out}"
    );
    // App Group も置き換えた後の値でプロファイルと比べる。
    let groups = "\t\t<key>com.apple.security.application-groups</key>\n\t\t<array><string>group.com.example.app</string></array>\n";
    let wanted = "<plist><dict><key>com.apple.security.application-groups</key><array><string>group.$(CFBundleIdentifier)</string></array></dict></plist>";
    let out = device_entitlements(&profile_plist("T.*", groups), b, Some(wanted)).expect("通る");
    assert!(
        out.contains("<string>group.com.example.app</string>"),
        "{out}"
    );
    // App Attest の環境は、プロファイルが宣言の値を許せば宣言の値、値が 1 つで違えばプロファイルの値。
    let key = "com.apple.developer.devicecheck.appattest-environment";
    let wanted =
        format!("<plist><dict><key>{key}</key><string>development</string></dict></plist>");
    for (have, signed) in [
        (
            "<array><string>development</string><string>production</string></array>",
            "development",
        ),
        ("<string>production</string>", "production"),
        ("<array><string>production</string></array>", "production"),
        ("<string>*</string>", "development"),
    ] {
        let profile = profile_plist("T.*", &format!("\t\t<key>{key}</key>\n\t\t{have}\n"));
        let out = device_entitlements(&profile, b, Some(&wanted)).expect("通る");
        assert!(
            out.contains(&format!(
                "<key>{key}</key>\n\t\t<string>{signed}</string>\n"
            )),
            "{have}: {out}"
        );
    }
    // 入れ子の dict の中の同名キーは数えない。Entitlements が無ければ止める。
    let nested =
        "<plist><dict><key>Other</key><dict><key>Entitlements</key><dict/></dict></dict></plist>";
    assert!(device_entitlements(nested, b, None).expect_err("止まる")[0]
        .contains("Entitlements がありません"));
}

/// 宣言に無いキーは、App ID で有効でも署名に入れない。基本のキーと宣言したキーは残す。
#[test]
fn device_entitlements_drop_undeclared_keys() {
    let b = "com.example.app";
    let extra = "\t\t<key>com.apple.developer.healthkit</key>\n\t\t<true/>\n\t\t<key>com.apple.developer.associated-domains</key>\n\t\t<string>*</string>\n\t\t<key>com.apple.developer.icloud-container-identifiers</key>\n\t\t<array>\n\t\t\t<string>iCloud.com.example.app</string>\n\t\t</array>\n\t\t<key>beta-reports-active</key>\n\t\t<true/>\n\t\t<key>com.apple.developer.devicecheck.appattest-environment</key>\n\t\t<string>production</string>\n";
    let base = [
        "<key>application-identifier</key>\n\t\t<string>T.com.example.app</string>",
        "<key>com.apple.developer.team-identifier</key>\n\t\t<string>FAKETEAM01</string>",
        "<key>get-task-allow</key>\n\t\t<true/>",
        "<key>keychain-access-groups</key>\n\t\t<array>\n\t\t\t<string>T.com.example.app</string>\n\t\t</array>",
        "<key>beta-reports-active</key>\n\t\t<true/>",
    ];
    let dropped = [
        "healthkit",
        "associated-domains",
        "icloud-container-identifiers",
    ];
    // 宣言が無ければ基本のキーだけ。外した項目の跡（空行・値）は残さない。
    let out = device_entitlements(&profile_plist("T.*", extra), b, None).expect("通る");
    for k in base {
        assert!(out.contains(k), "{k}: {out}");
    }
    for k in dropped.iter().chain(&["appattest-environment"]) {
        assert!(!out.contains(k), "{k}: {out}");
    }
    assert!(
        !out.contains("<string>*</string>") && !out.contains("\n\n"),
        "{out}"
    );
    assert!(
        out.contains("</array>\n\t\t<key>beta-reports-active</key>\n\t\t<true/>\n\t</dict>"),
        "{out}"
    );
    // 宣言したキーは残り、App Attest の環境はプロファイルの値に合わせる規則のまま。
    let wanted = "<plist><dict><key>com.apple.developer.devicecheck.appattest-environment</key><string>development</string></dict></plist>";
    let out = device_entitlements(&profile_plist("T.*", extra), b, Some(wanted)).expect("通る");
    assert!(
        out.contains("<key>com.apple.developer.devicecheck.appattest-environment</key>\n\t\t<string>production</string>"),
        "{out}"
    );
    for k in dropped {
        assert!(!out.contains(k), "{k}: {out}");
    }
    assert!(base.iter().all(|k| out.contains(k)), "{out}");
    // CloudKit の環境は iCloud を宣言したときだけ入れ、プロファイルの候補の配列でなく文字列 1 つにする
    // （配列のまま署名すると CloudKit がコンテナを作るときに落ちる）。開発用は Development、配布用は Production。
    let env = "\t\t<key>com.apple.developer.icloud-container-environment</key>\n\t\t<array>\n\t\t\t<string>Development</string>\n\t\t\t<string>Production</string>\n\t\t</array>\n";
    let icloud = "\t\t<key>com.apple.developer.icloud-services</key>\n\t\t<string>*</string>\n";
    let profile = profile_plist("T.*", &format!("{env}{icloud}"));
    let out = device_entitlements(&profile, b, None).expect("通る");
    assert!(!out.contains("icloud"), "{out}");
    let wanted = "<plist><dict><key>com.apple.developer.icloud-services</key><array><string>CloudKit</string></array></dict></plist>";
    let key = "<key>com.apple.developer.icloud-container-environment</key>\n\t\t";
    let out = device_entitlements(&profile, b, Some(wanted)).expect("通る");
    assert!(
        out.contains(&format!("{key}<string>Development</string>\n"))
            && !out.contains("Production"),
        "{out}"
    );
    let dist = profile.replace("<true/>", "<false/>");
    let out = device_entitlements(&dist, b, Some(wanted)).expect("通る");
    assert!(
        out.contains(&format!("{key}<string>Production</string>\n"))
            && !out.contains("Development"),
        "{out}"
    );
    // push の環境も、宣言の値をプロファイルが許さなければプロファイルの 1 つの値にする。
    let aps = "\t\t<key>aps-environment</key>\n\t\t<string>production</string>\n";
    let wanted =
        "<plist><dict><key>aps-environment</key><string>development</string></dict></plist>";
    let out = device_entitlements(&profile_plist("T.*", aps), b, Some(wanted)).expect("通る");
    assert!(
        out.contains(aps.trim_end()) && !out.contains("development"),
        "{out}"
    );
    // 先頭の項目・置き換える項目の直後の項目も外せる。
    let first = "<plist><dict><key>Entitlements</key><dict><key>x.a</key><true/><key>application-identifier</key><string>T.*</string><key>x.b</key><array><string>v</string></array></dict></dict></plist>";
    let out = device_entitlements(first, b, None).expect("通る");
    assert!(
        out.contains(
            "<dict><key>application-identifier</key><string>T.com.example.app</string></dict>"
        ),
        "{out}"
    );
}

/// キーチェーンのグループは、プロファイルのワイルドカードでなく具体的な値で署名する。
#[test]
fn device_entitlements_sign_concrete_keychain_groups() {
    let (b, key) = ("com.example.app", "<key>keychain-access-groups</key>");
    // 宣言が無ければ App ID（application-identifier の接頭辞 T。Team ID ではない）1 つ。
    let out = device_entitlements(&profile_plist("T.*", ""), b, None).expect("通る");
    assert!(
        out.contains(&format!(
            "{key}\n\t\t<array>\n\t\t\t<string>T.com.example.app</string>\n\t\t</array>"
        )) && !out.contains(".*"),
        "{out}"
    );
    // 宣言があれば宣言の値。`$(AppIdentifierPrefix)` は application-identifier の接頭辞にする。
    let wanted = format!("<plist><dict>{key}<array><string>$(AppIdentifierPrefix)$(CFBundleIdentifier)</string><string>$(TeamIdentifierPrefix)shared</string></array></dict></plist>");
    let out = device_entitlements(&profile_plist("T.*", ""), b, Some(&wanted)).expect("通る");
    assert!(
        out.contains(&format!("{key}\n\t\t<array><string>T.com.example.app</string><string>FAKETEAM01.shared</string></array>")),
        "{out}"
    );
}

#[test]
fn parses_devicectl_devices_output() {
    let dev = |id: &str, platform: &str, reality: &str, pairing: &str, tunnel: &str| {
        format!(
            r#"{{"identifier":"{id}","hardwareProperties":{{"platform":"{platform}","reality":"{reality}"}},"connectionProperties":{{"pairingState":"{pairing}","tunnelState":"{tunnel}"}}}}"#
        )
    };
    let new = r#"{"identifier":"N","properties":{"hardware":{"platform":"iOS","reality":"physical"},"connection":{"pairingState":"paired","state":"connected"}}}"#;
    let json = format!(
        r#"{{"result":{{"devices":[{},{},{},{},{},{},{new}]}}}}"#,
        dev("A", "iOS", "physical", "paired", "disconnected"),
        dev("B", "iOS", "physical", "paired", "connected"),
        dev("S", "iOS", "simulated", "paired", "disconnected"),
        dev("W", "watchOS", "physical", "paired", "connected"),
        dev("U", "iOS", "physical", "unpaired", "connected"),
        dev("X", "iOS", "physical", "paired", "unavailable"),
    );
    assert_eq!(parse_devicectl_devices(&json), ["A", "B", "N"]);
    assert!(parse_devicectl_devices("not json").is_empty());
    assert!(parse_devicectl_devices(r#"{"result":{}}"#).is_empty());
}

#[test]
fn identity_is_matched_against_listed_identities_only() {
    let out = "  1) 0123456789ABCDEF0123456789ABCDEF01234567 \"Apple Development: Fake Person (FAKE000000)\"\n  2) 89ABCDEF0123456789ABCDEF0123456789ABCDEF \"Apple Development: Fake Other (FAKE111111)\"\n     2 valid identities found\n";
    assert_eq!(identity_matches(out, IDENTITY), 1);
    assert_eq!(
        identity_matches(out, "0123456789abcdef0123456789abcdef01234567"),
        1
    );
    // 名前の一部が 2 つに当たれば 2（codesign の曖昧さで止まる前に止める）。
    assert_eq!(identity_matches(out, "Apple Development"), 2);
    assert_eq!(identity_matches(out, "Apple Distribution"), 0);
    // 件数の行には当てない。同じ SHA-1 の重複は 1 つに数える。
    assert_eq!(identity_matches(out, "valid identities"), 0);
    let twice = format!("{out}  3) 0123456789ABCDEF0123456789ABCDEF01234567 \"Apple Development: Fake Person (FAKE000000)\"\n");
    assert_eq!(identity_matches(&twice, "Fake Person"), 1);
    // 配布用かは当たった 1 つの証明書名で見る。
    assert!(!is_distribution(out, IDENTITY));
    let dist = format!("{out}  3) FEDCBA9876543210FEDCBA9876543210FEDCBA98 \"Apple Distribution: Fake Person (FAKE000000)\"\n");
    assert!(is_distribution(&dist, "FEDCBA98"));
    assert!(!is_distribution(&dist, "Fake Person"), "2 つに当たる");
}

// ---- submit（iOS の TestFlight）。値はすべて作り物 ----

fn submit_opts() -> SubmitOptions {
    parse_submit_args(&[
        "submit",
        "--os",
        "ios",
        "--manifest-path",
        &gallery_manifest().display().to_string(),
    ])
    .expect("解釈できる")
}

/// App Store 用のプロファイル（端末の一覧が無い）と、release の実機向けの環境。
fn senv_full() -> (Env, SubmitEnv) {
    let mut e = denv();
    e.ios.signing.distribution = true;
    let store = profile_plist("FAKETEAM01.*", kits()).replace(
        "\t<key>ProvisionedDevices</key>\n\t<array>\n\t\t<string>x</string>\n\t</array>\n",
        "",
    );
    for p in e.ios.signing.extension_profiles.values_mut() {
        p.plist = Some(store.clone());
    }
    e.ios.signing.profile_plist = Some(store);
    let s = SubmitEnv {
        set: [ASC_KEY_ID, ASC_ISSUER_ID, ASC_KEY_FILE].into(),
        key_file: true,
    };
    (e, s)
}

#[test]
fn parse_submit_args_requires_os_and_rejects_unknown() {
    let o = parse_submit_args(&["submit", "--os", "ios", "--dry-run"]).expect("解釈できる");
    assert_eq!((o.os, o.dry_run, &o.manifest), (Os::Ios, true, &None));
    let b = o.build_options();
    assert_eq!(
        (b.action, b.os, b.release, b.device),
        (Action::Build, Some(Os::Ios), true, true)
    );
    assert!(!b.publish);
    let a = parse_submit_args(&["submit", "--os", "android"]).expect("解釈できる");
    let b = a.build_options();
    assert_eq!(
        (b.action, b.os, b.release, b.device, b.publish),
        (Action::Build, Some(Os::Android), true, false, true)
    );
    for bad in [
        &["submit"][..],
        &["submit", "--dry-run"],
        &["submit", "--os", "macos"],
        &["submit", "--os", "ios", "--os", "ios"],
        &["submit", "--os", "ios", "--dry-run", "--dry-run"],
        &["submit", "--os", "ios", "--manifest-path", "--dry-run"],
        &["submit", "--os", "ios", "--release"],
        &["build", "--os", "ios"],
    ] {
        assert!(parse_submit_args(bad).is_none(), "{bad:?}");
    }
}

#[test]
fn submit_stops_before_building_without_the_api_key_and_a_store_profile() {
    let app = gallery_device();
    // 開発用のプロファイル（端末の一覧あり）・API キーの変数なし。
    let p = errs(submit_prepare(
        &app,
        &submit_opts(),
        &denv(),
        &SubmitEnv::default(),
    ));
    for want in [
        "FANDHE_IOS_CODESIGN_IDENTITY が配布用の署名 ID ではありません",
        "FANDHE_IOS_PROVISIONING_PROFILE が端末を限ったプロファイル",
        "FANDHE_IOS_PROVISIONING_PROFILE_TEXT が端末を限ったプロファイル",
        "FANDHE_IOS_ASC_KEY_ID がありません",
        "FANDHE_IOS_ASC_ISSUER_ID がありません",
        "FANDHE_IOS_ASC_KEY_FILE がありません",
        // gallery はアイコンを宣言しない（run・build は続けるが、提出は止める）。
        "fandhe-app.ios.icon がありません",
    ] {
        assert!(p.iter().any(|l| l.starts_with(want)), "{want}: {p:?}");
    }
    assert_no_values(&p);
    // 鍵のファイルが無い。署名の変数が無い（build の不足もまとめて出す）。
    let (mut e, mut s) = senv_full();
    s.key_file = false;
    e.ios.signing.identity = None;
    let p = errs(submit_prepare(&app, &submit_opts(), &e, &s));
    assert!(
        p.iter()
            .any(|l| l.starts_with("FANDHE_IOS_ASC_KEY_FILE の指すファイルがありません"))
            && p.iter()
                .any(|l| l.starts_with("FANDHE_IOS_CODESIGN_IDENTITY がありません")),
        "{p:?}"
    );
    assert_no_values(&p);
    // Enterprise（全端末）のプロファイルも止める。
    let (mut e, s) = senv_full();
    let plist = e.ios.signing.profile_plist.take().expect("ある");
    e.ios.signing.profile_plist = Some(plist.replacen(
        "<dict>",
        "<dict>\n\t<key>ProvisionsAllDevices</key>\n\t<true/>",
        1,
    ));
    let p = errs(submit_prepare(&app, &submit_opts(), &e, &s));
    assert!(
        p.iter()
            .any(|l| l.starts_with("FANDHE_IOS_PROVISIONING_PROFILE が端末を限ったプロファイル")),
        "{p:?}"
    );
    // `ProvisionsAllDevices` が false・入れ子の dict の同名キー・コメントは App Store 用のまま。
    for extra in [
        "<key>ProvisionsAllDevices</key>\n\t<false/>",
        "<key>Nested</key>\n\t<dict><key>ProvisionedDevices</key><array/></dict>",
        "<!-- <key>ProvisionedDevices</key> -->",
    ] {
        let (mut e, s) = senv_full();
        let plist = e.ios.signing.profile_plist.take().expect("ある");
        e.ios.signing.profile_plist =
            Some(plist.replacen("<dict>", &format!("<dict>\n\t{extra}"), 1));
        let p = submit_prepare(&app, &submit_opts(), &e, &s)
            .err()
            .unwrap_or_default();
        assert!(
            p.iter()
                .all(|l| !l
                    .starts_with("FANDHE_IOS_PROVISIONING_PROFILE が端末を限ったプロファイル")),
            "{extra}: {p:?}"
        );
    }
}

#[test]
fn dry_run_runs_nothing() {
    let fail = Op::Spawn(Step {
        stage: "altool",
        program: "/nonexistent-fandhe-7f3a".into(),
        args: Vec::new(),
        env: Vec::new(),
    });
    submit_perform(std::slice::from_ref(&fail), true).expect("dry-run は実行しない");
    submit_perform(&[fail], false).expect_err("実行すれば失敗する");
}

#[test]
fn submit_packs_the_release_device_app_into_an_ipa_and_uploads_with_altool() {
    let mut app = gallery_device();
    app.ios_icon = Some(PathBuf::from("/icon.png"));
    let (e, s) = senv_full();
    let ops = submit_prepare(&app, &submit_opts(), &e, &s).expect("通る");
    let dir = ios_dir(&app);
    let sub = dir.join("submit");
    let ipa = sub.join("fandhe-gallery.ipa");
    // 拡張も App Store 用のプロファイルで署名して入る（release の swiftc は -O）。
    assert!(spawns(&ops)
        .iter()
        .any(|s| s.stage == "swiftc" && s.args.contains(&"-O".to_string())));
    let steps = app_spawns(&ops);
    assert_eq!(
        steps.iter().map(|s| s.stage).collect::<Vec<_>>(),
        ["cargo", "actool", "codesign", "ditto", "ipa"]
    );
    assert!(steps[0].args.contains(&"--release".to_string()));
    assert!(ops.contains(&Op::Reset {
        dir: sub.clone(),
        within: app.target_dir.clone(),
    }));
    assert_eq!(
        steps[3].args,
        [
            dir.join("fandhe-gallery.app").display().to_string(),
            sub.join("Payload/fandhe-gallery.app").display().to_string(),
        ]
    );
    assert_eq!(
        steps[4].args,
        [
            "-c",
            "-k",
            "--norsrc",
            "--noextattr",
            "--keepParent",
            &sub.join("Payload").display().to_string(),
            &ipa.display().to_string(),
        ]
    );
    // altool は手順に変数名だけを持つ（値は実行器が環境変数から読む）。
    let upload = ops
        .iter()
        .find_map(|o| match o {
            Op::EnvArgs { step, from_env } => Some((step, from_env)),
            _ => None,
        })
        .expect("送る段がある");
    assert_eq!(
        (upload.0.program.to_str(), upload.0.args.clone()),
        (
            Some("xcrun"),
            vec![
                "altool".to_string(),
                "--upload-package".into(),
                ipa.display().to_string()
            ]
        )
    );
    assert_eq!(
        upload.1,
        &[
            ("--api-key", ASC_KEY_ID),
            ("--api-issuer", ASC_ISSUER_ID),
            ("--p8-file-path", ASC_KEY_FILE),
        ]
    );
    // --dry-run の表示に署名 ID・プロファイルのパス・Team ID を出さない。
    let shown: Vec<String> = ops.iter().map(submit_describe).collect();
    assert_no_values(&shown);
    assert!(
        shown.iter().any(|l| l.ends_with(
            "--api-key $FANDHE_IOS_ASC_KEY_ID --api-issuer $FANDHE_IOS_ASC_ISSUER_ID --p8-file-path $FANDHE_IOS_ASC_KEY_FILE"
        )),
        "{shown:?}"
    );
}

/// 実行器は変数の値を引数へ直接足す（シェルを通さない）。無い変数は子を起動する前に名前だけで止める。
#[cfg(unix)]
#[test]
fn env_args_are_read_from_the_environment_at_execution() {
    let op = |var: &'static str, want: &str| Op::EnvArgs {
        step: Step {
            stage: "altool",
            program: "sh".into(),
            args: vec![
                "-c".into(),
                format!("[ \"$1\" = --k ] && [ \"$2\" = '{want}' ]"),
                "sh".into(),
            ],
            env: Vec::new(),
        },
        from_env: vec![("--k", var)],
    };
    // cargo は試験の実行時に CARGO_PKG_NAME を渡す。
    execute(&[op("CARGO_PKG_NAME", "cargo-fandhe")]).expect("値が引数に入る");
    let e = execute(&[op("CARGO_PKG_NAME", "other")]).expect_err("値が違えば子が失敗する");
    assert!(
        e.starts_with("altool の段が失敗しました（終了コード 1）。"),
        "{e}"
    );
    let e = execute(&[op("FANDHE_TEST_UNSET_7F3A", "x")]).expect_err("無い");
    assert_eq!(
        e,
        "FANDHE_TEST_UNSET_7F3A がありません。altool の段の前で止めました"
    );
}

// ---- submit（Android の Play 内部テスト）----

const PLAY_KEY: &str = "/keys/secret-play-7c2.json";

fn android_submit() -> SubmitOptions {
    parse_submit_args(&[
        "submit",
        "--os",
        "android",
        "--manifest-path",
        &gallery_manifest().display().to_string(),
    ])
    .expect("解釈できる")
}

#[test]
fn android_submit_stops_without_the_play_key_before_building() {
    let app = gallery(Os::Android);
    let none = SubmitEnv::default();
    let p = errs(submit_prepare(&app, &android_submit(), &aenv(true), &none));
    assert_eq!(
        p,
        [format!(
            "{PLAY_CREDENTIALS} がありません（Play Console のサービスアカウントの鍵の JSON のパス）。設定しないと送りません"
        )]
    );
    let mut e = aenv(false);
    e.android.play_credentials = Some(PLAY_KEY.into());
    let p = errs(submit_prepare(&app, &android_submit(), &e, &none));
    assert!(
        p.iter()
            .any(|l| l.starts_with(&format!("{PLAY_CREDENTIALS} の指すファイルがありません"))),
        "{p:?}"
    );
    assert!(
        p.iter()
            .any(|l| l.starts_with("--release は署名が必要です")),
        "{p:?}"
    );
    assert!(
        p.iter()
            .all(|l| !l.contains(PLAY_KEY) && !l.contains(KEYSTORE)),
        "{p:?}"
    );
}

#[test]
fn android_submit_adds_play_publisher_only_to_the_submit_shell() {
    let app = gallery(Os::Android);
    let sh = shell(&app);
    let mut e = aenv(true);
    e.android.play_credentials = Some(PLAY_KEY.into());
    e.android.play_credentials_file = true;
    let ops = submit_prepare(&app, &android_submit(), &e, &SubmitEnv::default()).expect("通る");
    let versions = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/android/versions.env"),
    )
    .expect("読める");
    let gpp = versions
        .lines()
        .find_map(|l| l.strip_prefix("GPP_VERSION="))
        .expect("GPP_VERSION がある")
        .trim_matches('"');
    assert!(written(&ops, "build.gradle.kts", &sh).contains(&format!(
        "id(\"com.github.triplet.play\") version \"{gpp}\" apply false"
    )));
    let app_gradle = written(&ops, "app/build.gradle.kts", &sh);
    for want in [
        "    id(\"com.github.triplet.play\")\n",
        "track.set(\"internal\")",
        "ResolutionStrategy.AUTO",
        "System.getenv(\"FANDHE_ANDROID_PLAY_CREDENTIALS\")",
    ] {
        assert!(app_gradle.contains(want), "{want}");
    }
    assert!(!app_gradle.contains(PLAY_KEY), "鍵のパスは殻に書かない");
    // bundle を作る段はそのまま見せ、送る段だけ出力を捨てる。
    // 鍵のパスはどちらの段にも絶対パスの環境変数で渡す（殻の `play {}` は bundle の段でも読む）。
    let steps = spawns(&ops);
    let (bundle, play) = (steps[steps.len() - 2], steps[steps.len() - 1]);
    assert_eq!(
        (bundle.stage, bundle.args[2].as_str()),
        ("gradle", ":app:bundleRelease")
    );
    assert_eq!(
        (play.stage, play.args[2].as_str()),
        ("play", ":app:publishReleaseBundle")
    );
    assert!(matches!(ops.iter().rev().nth(1), Some(Op::Sealed(_))));
    let env_of = |s: &Step| -> Vec<(String, String)> {
        s.env
            .iter()
            .map(|(k, v)| (k.clone(), v.to_string_lossy().into_owned()))
            .collect()
    };
    let want = vec![
        ("FANDHE_ANDROID_KEYSTORE".to_string(), KEYSTORE.to_string()),
        (PLAY_CREDENTIALS.to_string(), PLAY_KEY.to_string()),
    ];
    assert_eq!(env_of(bundle), want);
    assert_eq!(env_of(play), want);
    let shown: Vec<String> = ops.iter().map(submit_describe).collect();
    assert!(shown.iter().all(|l| !l.contains(PLAY_KEY)), "{shown:?}");
    // build の殻には足さない（run・build はプラグインを取りに行かない）。
    let built = prepare(&app, &android_opts(Action::Build, true), &e).expect("通る");
    assert!(!written(&built, "build.gradle.kts", &sh).contains("triplet"));
    assert!(!written(&built, "app/build.gradle.kts", &sh).contains("triplet"));
    assert!(spawns(&built).iter().all(|s| s.stage != "play"));
    // build は Play の鍵のパスを渡さない（送らないため）。
    let gradle = spawns(&built)
        .into_iter()
        .find(|s| s.stage == "gradle")
        .expect("ある");
    assert_eq!(env_of(gradle), want[..1]);
}
