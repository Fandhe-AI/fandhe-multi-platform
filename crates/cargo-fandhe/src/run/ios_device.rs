//! `cargo fandhe run|build --os ios --device` の実機に固有の部分（`ios::prepare` から呼ばれる、Issue #1425）。
//!
//! 署名は環境変数 `FANDHE_IOS_CODESIGN_IDENTITY`（署名 ID）と `FANDHE_IOS_PROVISIONING_PROFILE`（`.mobileprovision` のパス）で受け取る。
//! どちらかが無ければ止め、無署名・ad-hoc の成果物は作らない。値はエラー文・案内に出さない（security.md）。
//! entitlements はプロファイルの `Entitlements` を元にし（手組みの `.app` の codesign はプロファイルから継承しないため明示する。
//! `scripts/ios/verify-device-launch.sh` と同じ形）、ワイルドカードの `application-identifier` だけを `<prefix>.<bundle id>` に置き換える。
//! 機能の宣言（gen の `ios/App.entitlements`）のキーがプロファイルに無ければ、端末が入れるのを拒むため組み立て前に止める。
//! 端末は `xcrun devicectl list devices` のうち、ペアリング済みで到達できる iOS の実機（シミュレータを除く）がちょうど 1 台のときだけ使う。
//! 端末の名前・識別子はエラー文・案内に出さない。

use std::cmp::Reverse;
use std::path::PathBuf;
use std::process::Command;

use super::ios::{plist_dict, scan_top};
use super::output_of;
use crate::native::esc_xml;

/// 署名の入力。環境変数の観測は [`detect_signing`] だけが行う。
#[derive(Clone, Debug, Default)]
pub struct Signing {
    /// `FANDHE_IOS_CODESIGN_IDENTITY`（未設定・空・UTF-8 でなければ `None`）。codesign の `--sign` に渡す。
    pub identity: Option<String>,
    /// `identity` に当たる、`security find-identity -v -p codesigning` の有効な署名 ID の数（ちょうど 1 で通す）。
    pub identity_matches: usize,
    /// `FANDHE_IOS_PROVISIONING_PROFILE`（未設定・空は `None`）。
    pub profile: Option<PathBuf>,
    /// プロファイルの中身（`security cms -D -i` の XML の plist）。読めなければ `None`。
    pub profile_plist: Option<String>,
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
    let identity_matches = identity.as_deref().map_or(0, |id| {
        output_of("security", &["find-identity", "-v", "-p", "codesigning"])
            .map_or(0, |o| identity_matches(&o, id))
    });
    let profile = var("FANDHE_IOS_PROVISIONING_PROFILE").map(PathBuf::from);
    let profile_plist = profile.as_ref().filter(|p| p.is_file()).and_then(|p| {
        let o = Command::new("security")
            .args(["cms", "-D", "-i"])
            .arg(p)
            .output()
            .ok()?;
        o.status
            .success()
            .then(|| String::from_utf8_lossy(&o.stdout).into_owned())
    });
    Signing {
        identity,
        identity_matches,
        profile,
        profile_plist,
    }
}

/// 接続中の iOS 実機の識別子（`run` のときだけ調べる）。
pub(super) fn detect_devices() -> Vec<String> {
    output_of(
        "xcrun",
        &["devicectl", "list", "devices", "--json-output", "-", "-q"],
    )
    .map(|o| parse_devicectl_devices(&o))
    .unwrap_or_default()
}

/// `security find-identity -v -p codesigning` の出力で、`identity` に当たる署名 ID の数（SHA-1 で重複を除く）。
/// 署名 ID は SHA-1 か証明書名（の一部）で書けるため、`N) ` で始まる行に含まれるかを大文字小文字を無視して見る。
/// 2 つ以上に当たると codesign が候補の証明書名を出して止まるため、その前に件数だけで止める。
pub fn identity_matches(out: &str, identity: &str) -> usize {
    let want = identity.to_uppercase();
    let mut hits: Vec<&str> = out
        .lines()
        .filter_map(|l| {
            let (n, rest) = l.trim_start().split_once(") ")?;
            n.parse::<u32>().ok()?;
            rest.to_uppercase()
                .contains(&want)
                .then(|| rest.split_whitespace().next())
                .flatten()
        })
        .collect();
    hits.sort_unstable();
    hits.dedup();
    hits.len()
}

/// `xcrun devicectl list devices --json-output -` の出力から、使える iOS 実機の識別子を取り出す。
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
            problems.push("FANDHE_IOS_PROVISIONING_PROFILE がありません。この bundle id と端末を含む開発用のプロビジョニングプロファイル（.mobileprovision）のパスを設定してください（無署名では作りません）".to_string());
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

/// プロファイル（復号した XML の plist）から、codesign に渡す entitlements を作る。
/// `application-identifier`（`<prefix>.<bundle id>` か、末尾が `*` のワイルドカード）が `bundle` に合わなければ、
/// また `wanted` のキーがプロファイルに無ければ止める。ワイルドカードは `<prefix>.<bundle>` に置き換え、
/// `wanted` のキーの値はプロファイルの値（`*` や候補の配列）に代えて宣言した値にする（Xcode の署名と同じ）。
/// 宣言した値がプロファイルの許す範囲かは見ない（端末の install が止める）。
pub fn device_entitlements(
    profile: &str,
    bundle: &str,
    wanted: Option<&str>,
) -> Result<String, Vec<String>> {
    let Some(ents) = plist_dict(profile, "Entitlements") else {
        return Err(vec!["プロビジョニングプロファイルに Entitlements がありません。Xcode か Apple Developer で作った開発用のプロファイルを使ってください".into()]);
    };
    let top = scan_top(&ents);
    let mut problems = Vec::new();
    let mut edits = Vec::new();
    let id = top
        .entries
        .iter()
        .find(|e| e.key == "application-identifier")
        .and_then(|e| Some((e.string.as_deref()?, e.span.clone()?)));
    match id.and_then(|(id, span)| Some((id.split_once('.')?, span))) {
        Some(((prefix, pat), span))
            if pat == bundle || pat.strip_suffix('*').is_some_and(|p| bundle.starts_with(p)) =>
        {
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
    let mut missing = Vec::new();
    if let Some(w) = wanted {
        for e in scan_top(w).entries {
            if e.key == "application-identifier" {
                continue;
            }
            match top.entries.iter().find(|p| p.key == e.key) {
                None => missing.push(e.key),
                Some(p) => edits.extend(p.span.clone().zip(e.span.map(|v| w[v].to_string()))),
            }
        }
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
