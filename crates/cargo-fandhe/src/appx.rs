//! Windows のパッケージ ID（MSIX）を付けるための `AppxManifest.xml` の生成。
//!
//! 呼び出し元は `native`。アプリが `[package.metadata.fandhe-app.windows]` を書いたときだけ出す。
//! 値の形は Windows SDK の `AppxManifestTypes.xsd` に合わせて、生成の前に検査する。
//! 画像・`ProcessorArchitecture`（組み立て時に決まる）・パッケージの作成は `run::windows`。範囲外: 署名（利用者が行う）。

use std::collections::BTreeSet;

use serde::Deserialize;

use crate::declaration::no_ctrl;
use crate::native::{esc_xml, AppInfo, GENERATED_COMMENT};

/// `gen/` からの相対パス。
pub(crate) const PATH: &str = "windows/AppxManifest.xml";
/// `uap10` の属性（full trust の起動のしかた）が効く最初の版（Windows 10 2004）。
const MIN_VERSION: &str = "10.0.19041.0";

/// ほかの宣言から決められない値だけを持つ。どれも必須。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) struct WindowsConfig {
    /// `Identity` の `Name`。
    identity_name: String,
    /// `Identity` の `Publisher`。署名の証明書の subject と一致しないと、パッケージに署名できない。
    publisher: String,
    publisher_display_name: String,
}

impl WindowsConfig {
    pub(crate) fn problems(&self) -> Vec<String> {
        let mut errs = Vec::new();
        let (n, p) = (&self.identity_name, &self.publisher);
        if !is_package_name(n) {
            errs.push(format!("fandhe-app.windows.identity-name: `{n}` は英数字・`.`・`-` の 3〜50 文字にしてください（末尾の `.`、`con`・`com1` などの予約語で始まる名前、`xn--` は使えません）"));
        }
        if !is_publisher(p) {
            errs.push(format!("fandhe-app.windows.publisher: `{p}` は署名の証明書の subject と同じ `CN=Example, O=Example, C=JP` の形にしてください（区切りは `, `。値に `,` などの記号があれば `\"` で囲みます）"));
        }
        let d = &self.publisher_display_name;
        if d.is_empty() || d.trim() != d || d.chars().count() > 256 || !no_ctrl(d) {
            errs.push("fandhe-app.windows.publisher-display-name: 1〜256 文字にしてください（前後の空白・制御文字は使えません）".into());
        }
        errs
    }
}

/// package string の規則（<https://learn.microsoft.com/windows/apps/desktop/modernize/package-identity-overview>）。
fn is_package_name(s: &str) -> bool {
    let s = s.to_ascii_lowercase();
    let first = s.split('.').next().unwrap_or_default();
    let reserved = matches!(first, "con" | "prn" | "aux" | "nul")
        || ["com", "lpt"].iter().any(|p| {
            first
                .strip_prefix(p)
                .is_some_and(|d| matches!(d.as_bytes(), [b'1'..=b'9']))
        });
    (3..=50).contains(&s.len())
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
        && !s.ends_with('.')
        && !s.split('.').any(|p| p.starts_with("xn--"))
        && !reserved
}

/// `KEY=値` を `, ` でつないだ形（X.509 の subject）。値は記号を含まないか、`"` で囲む（中の `"` は 2 つ重ねる）。
fn is_publisher(s: &str) -> bool {
    if s.chars().count() > 8192 || s.trim() != s || !no_ctrl(s) {
        return false;
    }
    let mut rest = s;
    loop {
        let Some((key, value)) = rest.split_once('=') else {
            return false;
        };
        if !is_publisher_key(key) {
            return false;
        }
        rest = if let Some(mut q) = value.strip_prefix('"') {
            loop {
                let Some((_, after)) = q.split_once('"') else {
                    return false;
                };
                match after.strip_prefix('"') {
                    Some(r) => q = r,
                    None => break after,
                }
            }
        } else {
            let (v, after) = value.split_at(value.find(',').unwrap_or(value.len()));
            if v.is_empty() || v.contains(['+', '=', '"', '<', '>', '#', ';']) {
                return false;
            }
            after
        };
        if rest.is_empty() {
            return true;
        }
        match rest.strip_prefix(", ") {
            Some(r) => rest = r,
            None => return false,
        }
    }
}

fn is_publisher_key(k: &str) -> bool {
    const KEYS: &[&str] = &[
        "CN",
        "L",
        "O",
        "OU",
        "E",
        "C",
        "S",
        "STREET",
        "T",
        "G",
        "I",
        "SN",
        "DC",
        "SERIALNUMBER",
        "Description",
        "PostalCode",
        "POBox",
        "Phone",
        "X21Address",
        "dnQualifier",
    ];
    let num = |p: &str| {
        !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) && (p == "0" || !p.starts_with('0'))
    };
    KEYS.contains(&k)
        || k.strip_prefix("OID.")
            .is_some_and(|o| o.contains('.') && o.split('.').all(num))
}

/// full trust のデスクトップアプリの manifest。版は crate の version に `.0` を足した 4 つ組（Store は 4 つ目を 0 に決めている）。
/// `devices` は到達した機能の `windows.capabilities`（`<DeviceCapability>` の名前。宣言の検証で許可リストに絞ってある）。
pub(crate) fn manifest(
    cfg: &WindowsConfig,
    app: &AppInfo,
    devices: &BTreeSet<String>,
) -> Result<String, Vec<String>> {
    let mut errs = Vec::new();
    if app.bins.len() != 1 {
        errs.push(format!(
            "windows: 実行体（bin target）がちょうど 1 つ要りますが {} 個あります: [{}]",
            app.bins.len(),
            app.bins.join(", ")
        ));
    }
    let v = &app.version;
    if v.split('.').count() != 3 || v.split('.').any(|p| p.parse::<u16>().is_err()) {
        errs.push(format!("windows: version `{v}` は 0〜65535 の数字 3 つの版にしてください（pre-release・build metadata は使えません）"));
    }
    if !errs.is_empty() {
        return Err(errs);
    }
    let name = esc_xml(&app.name);
    let exe = esc_xml(&app.bins[0]);
    let identity = esc_xml(&cfg.identity_name);
    let publisher = esc_xml(&cfg.publisher);
    let publisher_name = esc_xml(&cfg.publisher_display_name);
    // スキーマの順序で、DeviceCapability は Capability の後に置く。
    let devices: String = devices
        .iter()
        .map(|d| format!("\n        <DeviceCapability Name=\"{}\" />", esc_xml(d)))
        .collect();
    Ok(format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<!-- {GENERATED_COMMENT} -->
<Package
    xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"
    xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10"
    xmlns:uap10="http://schemas.microsoft.com/appx/manifest/uap/windows10/10"
    xmlns:rescap="http://schemas.microsoft.com/appx/manifest/foundation/windows10/restrictedcapabilities"
    IgnorableNamespaces="uap uap10 rescap">
    <Identity Name="{identity}" Publisher="{publisher}" Version="{v}.0" />
    <Properties>
        <DisplayName>{name}</DisplayName>
        <PublisherDisplayName>{publisher_name}</PublisherDisplayName>
        <Logo>Assets\StoreLogo.png</Logo>
    </Properties>
    <Dependencies>
        <TargetDeviceFamily Name="Windows.Desktop" MinVersion="{MIN_VERSION}" MaxVersionTested="{MIN_VERSION}" />
    </Dependencies>
    <Capabilities>
        <rescap:Capability Name="runFullTrust" />{devices}
    </Capabilities>
    <Applications>
        <Application Id="App" Executable="{exe}.exe" uap10:RuntimeBehavior="packagedClassicApp" uap10:TrustLevel="mediumIL">
            <uap:VisualElements DisplayName="{name}" Description="{name}" BackgroundColor="transparent" Square150x150Logo="Assets\Square150x150Logo.png" Square44x44Logo="Assets\Square44x44Logo.png" />
        </Application>
    </Applications>
</Package>
"#
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::AppConfig;
    use serde_json::json;

    #[test]
    fn package_name_follows_the_package_string_rules() {
        for ok in [
            "Example.App",
            "a-1",
            "Console.App",
            "com10.app",
            "12345Example.App",
        ] {
            assert!(is_package_name(ok), "{ok}");
        }
        let long = "a".repeat(51);
        for ng in [
            "ab",
            &long,
            "a_b",
            "a b",
            "アプリ",
            "abc.",
            "CON",
            "nul.app",
            "Com1.app",
            "xn--app",
            "a.xn--b",
        ] {
            assert!(!is_package_name(ng), "{ng}");
        }
    }

    #[test]
    fn publisher_follows_the_certificate_subject_form() {
        for ok in [
            "CN=Example",
            "CN=Example Inc., O=例, C=JP",
            r#"CN="A, ""B""", O="", C=JP"#,
            "CN=00000000-0000-0000-0000-000000000000",
            "CN=A, OID.2.25.3=1",
        ] {
            assert!(is_publisher(ok), "{ok}");
        }
        for ng in [
            "",
            "Example",
            "CN=",
            "cn=A",
            "X=A",
            "CN=A,O=B",
            "CN=A, ",
            "CN=A; O=B",
            "CN=A+O=B",
            r#"CN="A"#,
            r#"CN="A"B"#,
            " CN=A",
            "CN=A\n",
            "OID.1=A",
            "OID.01.2=A",
        ] {
            assert!(!is_publisher(ng), "{ng}");
        }
    }

    #[test]
    fn config_names_the_bad_field() {
        let full = json!({"identity-name": "Example.App", "publisher": "CN=A", "publisher-display-name": "A"});
        assert!(AppConfig::parse(&json!({ "windows": full })).is_ok());
        for (k, v) in [
            ("identity-name", json!("a b")),
            ("publisher", json!("A")),
            ("publisher-display-name", json!(" A")),
            ("publisher-display-name", json!("a".repeat(257))),
            ("publisher", json!(null)),
            ("unknown", json!("x")),
        ] {
            let mut w = full.clone();
            w[k] = v;
            if w[k].is_null() {
                w.as_object_mut().unwrap().remove(k);
            }
            let e = AppConfig::parse(&json!({ "windows": w }))
                .unwrap_err()
                .join("\n");
            assert!(e.contains(k), "{k}: {e}");
        }
    }

    #[test]
    fn manifest_needs_one_bin_and_a_numeric_version() {
        let cfg = WindowsConfig {
            identity_name: "Example.App".into(),
            publisher: "CN=A".into(),
            publisher_display_name: "A".into(),
        };
        let run = |version: &str, bins: &[&str]| {
            let app = AppInfo {
                name: "app".into(),
                version: version.into(),
                cdylib: None,
                bins: bins.iter().map(|b| b.to_string()).collect(),
                gen_dir: "/a/gen".into(),
                dir: "/a".into(),
            };
            manifest(&cfg, &app, &BTreeSet::new())
        };
        assert!(run("1.2.65535", &["a"]).is_ok_and(|s| s.contains("Version=\"1.2.65535.0\"")));
        for v in ["1.2.65536", "1.2.3-rc.1", "1.2.3+5"] {
            assert!(run(v, &["a"]).unwrap_err()[0].contains("version"), "{v}");
        }
        assert!(run("1.2.3", &[]).is_err() && run("1.2.3", &["a", "b"]).is_err());
    }
}
