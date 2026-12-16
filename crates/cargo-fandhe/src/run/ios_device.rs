//! `cargo fandhe run|build --os ios --device` の実機に固有の部分（`ios::prepare` から呼ばれる）。
//!
//! 署名は環境変数 `FANDHE_IOS_CODESIGN_IDENTITY`（署名 ID）と `FANDHE_IOS_PROVISIONING_PROFILE`（`.mobileprovision` のパス）で受け取る。
//! どちらかが無ければ止め、無署名・ad-hoc の成果物は作らない。値はエラー文・案内に出さない（security.md）。
//! entitlements はプロファイルの `Entitlements` を元にし（手組みの `.app` の codesign はプロファイルから継承しないため明示する。
//! `scripts/ios/verify-device-launch.sh` と同じ形）、ワイルドカードの `application-identifier` だけを `<prefix>.<bundle id>` に置き換える。
//! 署名に残すのは宣言のキーと署名に要る基本のキー（[`PROFILE_KEYS`]）だけで、プロファイルのほかのキーは外す（Xcode に倣う）。
//! 機能の宣言（gen の `ios/App.entitlements`）のキーがプロファイルに無ければ、端末が入れるのを拒むため組み立て前に止める。
//! 端末は `xcrun devicectl list devices` のうち、ペアリング済みで到達できる iOS の実機（シミュレータを除く）がちょうど 1 台のときだけ使う。
//! 拡張は拡張ごとのプロファイル（`FANDHE_IOS_PROVISIONING_PROFILE_<bundle-suffix>`）で同じ検査をし、同じ署名 ID で署名する。
//! 端末の名前・識別子はエラー文・案内に出さない。

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::ios::{plist_dict, scan_top, unescape_xml};
use super::output_of;
use crate::native::esc_xml;

/// 署名の入力。環境変数の観測は `detect_signing` だけが行う。
#[derive(Clone, Debug, Default)]
pub struct Signing {
    /// `FANDHE_IOS_CODESIGN_IDENTITY`（未設定・空・UTF-8 でなければ `None`）。codesign の `--sign` に渡す。
    pub identity: Option<String>,
    /// `identity` に当たる、`security find-identity -v -p codesigning` の有効な署名 ID の数（ちょうど 1 で通す）。
    pub identity_matches: usize,
    /// 当たった署名 ID がちょうど 1 つで、配布用（Apple Distribution・iPhone Distribution）の証明書か。submit が見る。
    pub distribution: bool,
    /// `FANDHE_IOS_PROVISIONING_PROFILE`（未設定・空は `None`）。
    pub profile: Option<PathBuf>,
    /// プロファイルの中身（`security cms -D -i` の XML の plist）。読めなければ `None`。
    pub profile_plist: Option<String>,
    /// 拡張のプロファイル。キーは環境変数名（[`extension_profile_var`]）。未設定・空の変数は入らない。
    pub extension_profiles: BTreeMap<String, Profile>,
}

/// 拡張 1 つ分のプロファイル。
#[derive(Clone, Debug)]
pub struct Profile {
    pub path: PathBuf,
    /// 中身（`security cms -D -i` の XML の plist）。読めなければ `None`。
    pub plist: Option<String>,
}

const PROFILE_VAR: &str = "FANDHE_IOS_PROVISIONING_PROFILE";

/// 拡張のプロファイルを渡す環境変数名。bundle-suffix（kebab-case）を大文字にし、`-` を `_` にして本体の変数名の後ろに付ける。
pub fn extension_profile_var(bundle_suffix: &str) -> String {
    format!(
        "{PROFILE_VAR}_{}",
        bundle_suffix.to_uppercase().replace('-', "_")
    )
}

/// 組み立てに使う署名の値。
pub(super) struct Signed {
    pub identity: String,
    pub profile: PathBuf,
    /// codesign の `--entitlements` に渡す XML の plist。
    pub entitlements: String,
}

/// 環境変数とキーチェーン・プロファイルを観測する。
pub(super) fn detect_signing() -> Signing {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    let identity = var("FANDHE_IOS_CODESIGN_IDENTITY").and_then(|v| v.into_string().ok());
    let (identity_matches, distribution) = identity
        .as_deref()
        .and_then(|id| {
            output_of("security", &["find-identity", "-v", "-p", "codesigning"])
                .map(|o| (identity_matches(&o, id), is_distribution(&o, id)))
        })
        .unwrap_or((0, false));
    let profile = var(PROFILE_VAR).map(PathBuf::from);
    let profile_plist = profile.as_deref().and_then(decode_profile);
    let prefix = format!("{PROFILE_VAR}_");
    let extension_profiles = std::env::vars_os()
        .filter(|(_, v)| !v.is_empty())
        .filter_map(|(k, v)| {
            let k = k.into_string().ok().filter(|k| k.starts_with(&prefix))?;
            let path = PathBuf::from(v);
            let plist = decode_profile(&path);
            Some((k, Profile { path, plist }))
        })
        .collect();
    Signing {
        identity,
        identity_matches,
        distribution,
        profile,
        profile_plist,
        extension_profiles,
    }
}

/// `security cms -D -i` でプロファイルを復号する。ファイルでない・開けなければ `None`。
fn decode_profile(p: &Path) -> Option<String> {
    if !p.is_file() {
        return None;
    }
    let o = Command::new("security")
        .args(["cms", "-D", "-i"])
        .arg(p)
        .output()
        .ok()?;
    o.status
        .success()
        .then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}

/// 接続中の iOS 実機の識別子（`run` のときだけ調べる）。
pub(super) fn detect_devices() -> Vec<String> {
    list_devices(Command::new("xcrun"))
}

/// `xcrun devicectl list devices --json-output <一時ファイル> --quiet` の JSON を読む（`xcrun` は試験で差し替える）。
/// `--json-output` は書き出し先のファイルを取り、標準出力には JSON を出さないため、一時ファイルに出して読み、読んだら消す
/// （`scripts/ios/verify-device-launch.sh` の `mktemp` と同じ形）。一時ファイルは新規作成に限り（既存・symlink なら諦める）、
/// 中身は端末の名前・識別子なので本人だけが読める権限で作る。子の出力は捕まえて捨てる（端末の名前を出しうる）。
fn list_devices(mut xcrun: Command) -> Vec<String> {
    let path = std::env::temp_dir().join(format!("fandhe-devicectl-{}.json", std::process::id()));
    let mut new = std::fs::OpenOptions::new();
    new.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut new, 0o600);
    if new.open(&path).is_err() {
        return Vec::new();
    }
    let ok = xcrun
        .args(["devicectl", "list", "devices", "--json-output"])
        .arg(&path)
        .arg("--quiet")
        .output()
        .is_ok_and(|o| o.status.success());
    let json = std::fs::read_to_string(&path).ok().filter(|_| ok);
    let _ = std::fs::remove_file(&path);
    json.map(|j| parse_devicectl_devices(&j))
        .unwrap_or_default()
}

/// `security find-identity -v -p codesigning` の出力で、`identity` に当たる署名 ID の数（SHA-1 で重複を除く）。
/// 署名 ID は SHA-1 か証明書名（の一部）で書けるため、`N) ` で始まる行に含まれるかを大文字小文字を無視して見る。
/// 2 つ以上に当たると codesign が候補の証明書名を出して止まるため、その前に件数だけで止める。
pub fn identity_matches(out: &str, identity: &str) -> usize {
    matched(out, identity).len()
}

/// `identity` がちょうど 1 つの署名 ID に当たり、その証明書名が配布用（`Apple Distribution:`・`iPhone Distribution:`）か。
pub fn is_distribution(out: &str, identity: &str) -> bool {
    match matched(out, identity)[..] {
        [l] => ["\"Apple Distribution:", "\"iPhone Distribution:"]
            .iter()
            .any(|p| l.contains(p)),
        _ => false,
    }
}

/// 当たった行（`N) ` の後ろ）。SHA-1 で重複を除く。
fn matched<'a>(out: &'a str, identity: &str) -> Vec<&'a str> {
    let want = identity.to_uppercase();
    let mut hits: Vec<&str> = out
        .lines()
        .filter_map(|l| {
            let (n, rest) = l.trim_start().split_once(") ")?;
            n.parse::<u32>().ok()?;
            rest.to_uppercase().contains(&want).then_some(rest)
        })
        .collect();
    let sha = |l: &&str| l.split_whitespace().next().unwrap_or_default().to_string();
    hits.sort_unstable_by_key(sha);
    hits.dedup_by_key(|l| sha(&&**l));
    hits
}

/// `xcrun devicectl list devices --json-output <ファイル>` の JSON から、使える iOS 実機の識別子を取り出す。
/// シミュレータ（`reality` が `physical` でない）・iOS 以外・未ペアリング・到達できない（`unavailable`）ものは除く。
/// 旧来の `*Properties` を先に見て、無ければ置き換え先の `properties` を見る（Xcode 26 は両方を出す）。
pub fn parse_devicectl_devices(json: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    v["result"]["devices"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| {
            let s = |old: &str, new: &str| {
                d.pointer(old)
                    .or_else(|| d.pointer(new))
                    .and_then(|v| v.as_str())
            };
            s(
                "/hardwareProperties/platform",
                "/properties/hardware/platform",
            ) == Some("iOS")
                && s(
                    "/hardwareProperties/reality",
                    "/properties/hardware/reality",
                ) == Some("physical")
                && s(
                    "/connectionProperties/pairingState",
                    "/properties/connection/pairingState",
                ) == Some("paired")
                && s(
                    "/connectionProperties/tunnelState",
                    "/properties/connection/state",
                )
                .is_some_and(|t| t != "unavailable")
        })
        .filter_map(|d| d["identifier"].as_str().map(String::from))
        .collect()
}

/// 使う端末。ちょうど 1 台のとき。
pub(super) fn chosen(devices: &[String]) -> Result<&str, String> {
    match devices {
        [one] => Ok(one),
        [] => Err("接続中の iOS 実機がありません。USB か同じネットワークでつなぎ、端末でこの Mac を信頼し、開発者モードを有効にしてください（`xcrun devicectl list devices` で確かめられます）".into()),
        many => Err(format!(
            "接続中の iOS 実機が {} 台あります。使う 1 台だけをつないでください",
            many.len()
        )),
    }
}

/// 署名の不足を全件集めるか、組み立てに使う値を返す。`bundle` が無ければ（別の行で止まる）entitlements は見ない。
/// `wanted` は機能の宣言から作った entitlements（gen の `ios/App.entitlements`）。
pub(super) fn signing(
    s: &Signing,
    bundle: Option<&str>,
    wanted: Option<&str>,
) -> Result<Signed, Vec<String>> {
    let mut problems = Vec::new();
    match (&s.identity, s.identity_matches) {
        (None, _) => problems.push("FANDHE_IOS_CODESIGN_IDENTITY がありません。実機向けの署名 ID（`security find-identity -v -p codesigning` の SHA-1 か証明書名）を設定してください（無署名では作りません）".to_string()),
        (Some(_), 0) => problems.push("FANDHE_IOS_CODESIGN_IDENTITY の署名 ID がキーチェーンの有効な署名 ID にありません。`security find-identity -v -p codesigning` で確かめてください（値は出しません）".to_string()),
        (Some(_), 1) => {}
        (Some(_), n) => problems.push(format!("FANDHE_IOS_CODESIGN_IDENTITY がキーチェーンの有効な署名 ID の {n} 件に当たります。SHA-1 か証明書名の全体を設定してください（値は出しません）")),
    }
    let ents = match (&s.profile, &s.profile_plist) {
        (None, _) => {
            problems.push("FANDHE_IOS_PROVISIONING_PROFILE がありません。この bundle id のプロビジョニングプロファイル（.mobileprovision）のパスを設定してください。run・build は端末を含む開発用、submit は App Store 用です（無署名では作りません）".to_string());
            None
        }
        (Some(_), None) => {
            problems.push("FANDHE_IOS_PROVISIONING_PROFILE のファイルを読めません。ファイルがあり、`security cms -D -i <ファイル>` で開けるか確かめてください（値は出しません）".to_string());
            None
        }
        (Some(_), Some(p)) => bundle.and_then(|b| {
            device_entitlements(p, b, wanted)
                .map_err(|e| problems.extend(e))
                .ok()
        }),
    };
    match (&s.identity, &s.profile, ents, problems.is_empty()) {
        (Some(identity), Some(profile), Some(entitlements), true) => Ok(Signed {
            identity: identity.clone(),
            profile: profile.clone(),
            entitlements,
        }),
        _ => Err(problems),
    }
}

/// 拡張 1 つの署名の値（プロファイルのパスと entitlements）か、不足を全件返す。署名 ID の検査は本体の [`signing`] が行う。
/// - `ext_bundle`: 拡張の bundle id（`<本体>.<bundle-suffix>`）
/// - `wanted`: 拡張の宣言から作った entitlements（gen の `ios/extensions/<name>/<name>.entitlements`）
/// - エラー: 変数名と拡張の名前を挙げる。パスは出さない
pub(super) fn extension_signing(
    s: &Signing,
    name: &str,
    bundle_suffix: &str,
    ext_bundle: &str,
    wanted: Option<&str>,
) -> Result<(PathBuf, String), Vec<String>> {
    let var = extension_profile_var(bundle_suffix);
    match s.extension_profiles.get(&var) {
        None => Err(vec![format!(
            "{var} がありません。拡張 {name} の bundle id（本体の bundle id に `.{bundle_suffix}` を足したもの）のプロビジョニングプロファイル（.mobileprovision）のパスを設定してください。種類は本体の FANDHE_IOS_PROVISIONING_PROFILE とそろえます（拡張を入れずには作りません）"
        )]),
        Some(Profile { plist: None, .. }) => Err(vec![format!(
            "{var} のファイルを読めません。ファイルがあり、`security cms -D -i <ファイル>` で開けるか確かめてください（値は出しません）"
        )]),
        Some(Profile {
            path,
            plist: Some(p),
        }) => device_entitlements(p, ext_bundle, wanted)
            .map(|e| (path.clone(), e))
            .map_err(|e| {
                e.into_iter()
                    .map(|m| format!("{var}（拡張 {name}）: {m}"))
                    .collect()
            }),
    }
}

/// プロファイル（復号した XML の plist）から、codesign に渡す entitlements を作る。
/// 宣言（`wanted`）にも [`PROFILE_KEYS`] にも無いキーは外す（App ID で有効なだけの capability を署名に載せない）。
/// `application-identifier`（`<prefix>.<bundle id>` か、末尾が `*` のワイルドカード）が `bundle` に合わなければ、
/// また `wanted` のキーがプロファイルに無ければ止める。ワイルドカードは `<prefix>.<bundle>` に置き換え、
/// `wanted` のキーの値はプロファイルの値（`*` や候補の配列）に代えて宣言した値にする（Xcode の署名と同じ）。
/// 宣言した値の `$(TeamIdentifierPrefix)`・`$(AppIdentifierPrefix)`・`$(CFBundleIdentifier)` は Xcode と同じく置き換える。
/// `keychain-access-groups` はプロファイルのワイルドカードを署名に入れない（[`KEYCHAIN_GROUPS`]）。
/// 宣言した値がプロファイルの許す範囲かは App Group だけ見て止める（ほかは端末の install が止める）。
/// App Attest・push の環境は、宣言した値をプロファイルが許さず値が 1 つならその値にする（[`environment`]）。
/// App Group は gen が `app-group-prefix` から entitlements と Info.plist の `FandheAppGroups` に同じ値で出すため、
/// entitlements を見れば実行時に引く ID も見たことになる。
pub fn device_entitlements(
    profile: &str,
    bundle: &str,
    wanted: Option<&str>,
) -> Result<String, Vec<String>> {
    let Some(ents) = plist_dict(profile, "Entitlements") else {
        return Err(vec!["プロビジョニングプロファイルに Entitlements がありません。Xcode か Apple Developer で作ったプロファイルを使ってください".into()]);
    };
    let top = scan_top(&ents);
    let mut problems = Vec::new();
    let mut edits = Vec::new();
    let id = top
        .entries
        .iter()
        .find(|e| e.key == "application-identifier")
        .and_then(|e| Some((e.string.as_deref()?, e.span.clone()?)));
    let (mut team, mut app_prefix) = (None, "");
    match id.and_then(|(id, span)| Some((id.split_once('.')?, span))) {
        Some(((prefix, pat), span))
            if pat == bundle || pat.strip_suffix('*').is_some_and(|p| bundle.starts_with(p)) =>
        {
            team = Some(prefix);
            app_prefix = prefix;
            edits.push((
                span,
                format!(
                    "<string>{}</string>",
                    esc_xml(&format!("{prefix}.{bundle}"))
                ),
            ));
        }
        _ => problems.push(format!("プロビジョニングプロファイルが bundle id `{bundle}` 向けではありません（application-identifier が合いません）。この bundle id の App ID で作ったプロファイルを使ってください")),
    }
    // Xcode の `$(TeamIdentifierPrefix)` は Team ID。古い App ID では application-identifier の接頭辞と違う。
    let team = top
        .entries
        .iter()
        .find(|e| e.key == "com.apple.developer.team-identifier")
        .and_then(|e| e.string.as_deref())
        .or(team);
    let mut missing = Vec::new();
    let mut groups = Vec::new();
    let declared: Vec<String> = wanted
        .map(|w| scan_top(w).entries.into_iter().map(|e| e.key).collect())
        .unwrap_or_default();
    // 宣言に無いキーは、前の空白ごと項目を外す。
    let icloud = declared.iter().any(|k| k == ICLOUD_SERVICES);
    // 開発用のプロファイルだけが `get-task-allow` を true にする（開発証明書としか組めない）。
    let development = top
        .entries
        .iter()
        .find(|e| e.key == "get-task-allow")
        .and_then(|e| e.span.clone())
        .is_some_and(|v| ents[v].trim() == "<true/>");
    for e in &top.entries {
        let keep = PROFILE_KEYS.contains(&e.key.as_str())
            || declared.contains(&e.key)
            || (icloud && e.key == ICLOUD_ENV);
        if let (false, Some(v)) = (keep, &e.span) {
            edits.push((ents[..e.key_at].trim_end().len()..v.end, String::new()));
        }
        // プロファイルの値（`<prefix>.*`）は許す範囲で、署名には要る値を書く（Xcode と同じ App ID 1 つ）。
        if let (KEYCHAIN_GROUPS, false, Some(v)) =
            (e.key.as_str(), declared.contains(&e.key), &e.span)
        {
            let id = esc_xml(&format!("{app_prefix}.{bundle}"));
            edits.push((
                v.clone(),
                format!("<array>\n\t\t\t<string>{id}</string>\n\t\t</array>"),
            ));
        }
        if let (ICLOUD_ENV, true, false, Some(v)) =
            (e.key.as_str(), icloud, declared.contains(&e.key), &e.span)
        {
            let env = if development {
                "Development"
            } else {
                "Production"
            };
            edits.push((v.clone(), format!("<string>{env}</string>")));
        }
    }
    if let Some(w) = wanted {
        for e in scan_top(w).entries {
            if e.key == "application-identifier" {
                continue;
            }
            match top.entries.iter().find(|p| p.key == e.key) {
                None => missing.push(e.key),
                Some(p) => {
                    let want = e.span.map(|v| {
                        w[v].replace(
                            "$(TeamIdentifierPrefix)",
                            &esc_xml(&format!("{}.", team.unwrap_or_default())),
                        )
                        .replace(
                            "$(AppIdentifierPrefix)",
                            &esc_xml(&format!("{app_prefix}.")),
                        )
                        .replace("$(CFBundleIdentifier)", &esc_xml(bundle))
                    });
                    let want = match (e.key.as_str(), &p.span, want) {
                        (APPATTEST_ENV | APS_ENV, Some(have), Some(want)) => {
                            Some(environment(&ents[have.clone()], want))
                        }
                        (_, _, want) => want,
                    };
                    if let (APP_GROUPS, Some(have), Some(want)) = (e.key.as_str(), &p.span, &want) {
                        let have = strings(&ents[have.clone()]);
                        groups.extend(strings(want).into_iter().filter(|g| !have.contains(g)));
                    }
                    edits.extend(p.span.clone().zip(want));
                }
            }
        }
    }
    if !groups.is_empty() {
        problems.push(format!(
            "App Group（{}）がプロビジョニングプロファイルにありません。Apple Developer で App ID にその App Group を割り当て、プロファイルを作り直してください",
            groups.join("・")
        ));
    }
    if !missing.is_empty() {
        problems.push(format!(
            "機能が使う entitlements がプロビジョニングプロファイルにありません（{}）。Apple Developer の App ID でその機能を有効にし、プロファイルを作り直してください",
            missing.join("・")
        ));
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    // 後ろから置き換え、前の範囲をずらさない。
    edits.sort_by_key(|(r, _)| Reverse(r.start));
    let mut out = ents;
    for (r, v) in edits {
        out.replace_range(r, &v);
    }
    Ok(out)
}

/// 宣言が無くてもプロファイルの値のまま署名に入れるキー。Xcode もプロジェクトの entitlements に関係なく入れる。
/// - `application-identifier`・`get-task-allow`: プロファイルが決める（Apple の Diagnosing issues with entitlements）
/// - `com.apple.developer.team-identifier`: Team の識別。`keychain-access-groups`: 既定のキーチェーンのグループ
/// - `beta-reports-active`: App Store 用のプロファイルにあり、TestFlight の配布に使う
const PROFILE_KEYS: [&str; 5] = [
    "application-identifier",
    "com.apple.developer.team-identifier",
    "get-task-allow",
    KEYCHAIN_GROUPS,
    "beta-reports-active",
];
/// 宣言が無ければ `<application-identifier の接頭辞>.<bundle id>` だけにする（既定のグループ。secure-credential が使う）。
const KEYCHAIN_GROUPS: &str = "keychain-access-groups";
const APP_GROUPS: &str = "com.apple.security.application-groups";
const ICLOUD_SERVICES: &str = "com.apple.developer.icloud-services";
/// CloudKit の環境。iCloud を宣言したときだけ、宣言が無くても署名に入れる。値は文字列 1 つで、
/// 開発用のプロファイルなら `Development`、ほか（App Store・Ad Hoc）は `Production`（`xcodebuild -help` の
/// `iCloudContainerEnvironment` の既定と同じ）。プロファイルの候補の配列のまま署名すると、CloudKit が
/// コンテナを作るときに例外を投げてアプリが落ちる（dispatch のブロック内のため呼び出し側で受けられない）。
const ICLOUD_ENV: &str = "com.apple.developer.icloud-container-environment";
const APPATTEST_ENV: &str = "com.apple.developer.devicecheck.appattest-environment";
const APS_ENV: &str = "aps-environment";

/// App Attest・push の環境の署名する値（`have` はプロファイルの値の断片、`want` は宣言した値）。
/// 宣言をプロファイルが許さず、プロファイルの値が `development`・`production` の 1 つだけならその値にする
/// （App Store 用が production だけを許す場合）。許さない値の署名は端末・提出の検証で拒まれうるため。
fn environment(have: &str, want: String) -> String {
    match &strings(have)[..] {
        [only]
            if ["development", "production"].contains(&only.as_str())
                && !strings(&want).contains(only) =>
        {
            format!("<string>{only}</string>")
        }
        _ => want,
    }
}

/// plist の断片に含まれる `<string>` の値（入れ子も含む）。
fn strings(fragment: &str) -> Vec<String> {
    fragment
        .split("<string>")
        .skip(1)
        .filter_map(|s| s.split_once("</string>").map(|(v, _)| unescape_xml(v)))
        .collect()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// 作り物の xcrun（本物の devicectl は呼ばない）。`--json-output` の次の引数をファイルとみなして JSON を書き、
    /// 標準出力には何も出さない（本物と同じ）。受け取った引数を `args` に控える。
    /// 書いた直後のファイルを exec しないよう（並行する試験の fork と重なると ETXTBSY）、`sh <台本>` で読ませる。
    #[test]
    fn devices_are_read_from_a_temporary_json_file_that_is_removed() {
        let dir = std::env::temp_dir().join(format!("fandhe-fake-xcrun-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("作れる");
        let (fake, args) = (dir.join("xcrun"), dir.join("args"));
        let json = r#"{"result":{"devices":[{"identifier":"FAKE-ID","hardwareProperties":{"platform":"iOS","reality":"physical"},"connectionProperties":{"pairingState":"paired","tunnelState":"connected"}}]}}"#;
        std::fs::write(
            &fake,
            format!(
                "printf '%s\\n' \"$@\" > '{}'\nout=; prev=\nfor a in \"$@\"; do [ \"$prev\" = --json-output ] && out=$a; prev=$a; done\n[ \"$out\" = - ] || printf '%s' '{json}' > \"$out\"\n",
                args.display()
            ),
        )
        .expect("書ける");
        let mut sh = Command::new("sh");
        sh.arg(&fake);
        let got = list_devices(sh);
        let seen = std::fs::read_to_string(&args).expect("呼ばれた");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(got, ["FAKE-ID"], "{seen}");
        let seen: Vec<&str> = seen.lines().collect();
        let out = seen
            .iter()
            .position(|a| *a == "--json-output")
            .and_then(|i| seen.get(i + 1))
            .expect("書き出し先を渡す");
        assert!(*out != "-" && seen.contains(&"--quiet"), "{seen:?}");
        // 読んだら消す。
        assert!(!std::path::Path::new(out).exists(), "{out}");
    }
}
