//! 機能宣言の型と検証規則。
//!
//! 型は `deny_unknown_fields` で未知キーを拒否し（綴り間違い・未対応欄の黙殺を防ぐ）、
//! 意味の検査は [`validate`] が全問題を集めて返す。パスの実在確認は crate の位置が要るため
//! [`check_paths`] に分ける。呼び出し元は [`crate::check_workspace`] と `cargo fandhe gen`。

use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::native::{APP_GROUPS_KEY, ICLOUD_CONTAINERS_KEY};

/// 1 機能の宣言（`[package.metadata.fandhe]`）。
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Declaration {
    /// 対応表の id。crate 名 `fandhe-cap-<id>` と一致させる。
    pub id: String,
    pub ios: Option<Apple>,
    pub macos: Option<Apple>,
    pub android: Option<Android>,
    pub windows: Option<Windows>,
    pub web: Option<Web>,
}

/// Web の欄。生成物は Web App Manifest（`cargo fandhe gen --os web`）と、成果物へ写すファイル。
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Web {
    /// manifest のメンバー（名前 → 値）。書けるメンバーは [`WEB_MANIFEST_MEMBERS`] だけ。
    #[serde(default)]
    pub manifest: Map<String, Value>,
    /// `cargo fandhe run|build --os web` が成果物の直下へ写すファイル（crate からの相対パス。Service Worker の
    /// スクリプトなど）。写し先の名前はパスの最後の要素で、`<id>-` で始める（[`web_file_name`]）。
    #[serde(default)]
    pub files: Vec<String>,
}

/// `web.files` の 1 件の写し先の名前（パスの最後の要素）。
///
/// 名前を `<id>-` で始めさせるのは、依存 crate が `index.html`・`manifest.webmanifest`・wasm-bindgen の出力
/// （`<lib 名>.js` など。lib 名は `-` を含まない）を差し替えられないようにし、機能どうしの衝突を減らすため
/// （security.md A05・A08）。文字は小文字英数字と `.`・`_`・`-` に限り、末尾の `.` を断る（大文字小文字を区別しない
/// ファイルシステムで別名が同じファイルになり、衝突の検査をすり抜けるのを防ぐ）。
pub fn web_file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// 機能の宣言が書ける manifest のメンバー。`start_url`・`scope`・`name`・`icons` などアプリの同一性に
/// 関わる値を、依存 crate が書き換えられないよう許可リストにする（security.md A05・A08）。
/// 値の形はメンバーごとに `validate_web_member` が検査する。
pub const WEB_MANIFEST_MEMBERS: &[&str] = &["share_target", "shortcuts", "file_handlers"];

/// iOS / macOS 共通の欄。
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Apple {
    /// Info.plist の `*UsageDescription` のキーだけ。文言は利用者が書く。
    #[serde(default)]
    pub usage_descriptions: Vec<String>,
    #[serde(default)]
    pub frameworks: Vec<String>,
    #[serde(default)]
    pub entitlements: Map<String, Value>,
    /// App Group の記号名。生成時に OS ごとの正式 ID へ展開する。
    #[serde(default)]
    pub app_groups: Vec<String>,
    /// iCloud コンテナの記号名。生成時に `iCloud.<icloud-container-prefix>.<名>` へ展開する。
    #[serde(default)]
    pub icloud_containers: Vec<String>,
    /// 説明文以外の任意の Info.plist キー。
    #[serde(default)]
    pub info_plist: Map<String, Value>,
    #[serde(default)]
    pub extensions: Vec<Extension>,
}

/// Apple の拡張ターゲット（Widget・Share 等）。
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Extension {
    pub name: String,
    pub bundle_suffix: String,
    pub deployment_target: String,
    /// crate からの相対パス。
    pub sources: Vec<String>,
    /// 拡張の Info.plist の `*UsageDescription` のキーだけ。文言は利用者が書く。
    #[serde(default)]
    pub usage_descriptions: Vec<String>,
    #[serde(default)]
    pub frameworks: Vec<String>,
    #[serde(default)]
    pub app_groups: Vec<String>,
    #[serde(default)]
    pub entitlements: Map<String, Value>,
    #[serde(default)]
    pub info_plist: Map<String, Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Android {
    #[serde(default)]
    pub permissions: Vec<Permission>,
    #[serde(default)]
    pub features: Vec<Feature>,
    /// `group:artifact:version`。
    #[serde(default)]
    pub gradle: Vec<String>,
    /// crate からの相対パス。
    #[serde(default)]
    pub java: Vec<String>,
    #[serde(default)]
    pub res: Vec<String>,
    #[serde(default)]
    pub main_activity_intent_filters: Vec<IntentFilter>,
    #[serde(default)]
    pub components: Vec<Component>,
    /// MainActivity の追加属性（`android:` を除いた名前 → 値）。書けるキーは [`MAIN_ACTIVITY_ATTRIBUTES`] だけ。
    #[serde(default)]
    pub main_activity_attributes: std::collections::BTreeMap<String, String>,
    /// `<application>` 直下の `<meta-data>`（`com.google.android.gms.wallet.api.enabled` 等）。
    #[serde(default)]
    pub application_meta_data: Vec<MetaData>,
    /// `<queries>` の `<intent>`（Android 11 以降のパッケージ可視性。TTS エンジン・音声認識サービスの検出に要る）。
    /// action だけを書ける。`<package>`・`categories`・`data` は受けない（最小公開）。
    #[serde(default)]
    pub queries: Vec<QueryIntent>,
    /// バックアップ・端末間移行から外すファイル。除外だけを書ける（`include`・`allowBackup` は書けない。
    /// `include` が 1 件でもあると「それ以外は全部外れる」に意味が反転し、依存 crate がアプリのバックアップ範囲を
    /// 変えられてしまうため）。`gen` は常に `cloud-backup`・`device-transfer`・`full-backup-content` の 3 か所へ出す。
    #[serde(default)]
    pub backup_exclusions: Vec<BackupExclusion>,
}

/// バックアップから外す対象 1 件。Android の `<exclude domain path>` と 1 対 1。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct BackupExclusion {
    pub domain: BackupDomain,
    /// domain 直下からの相対パス。
    pub path: String,
}

/// `<exclude domain>` の値。`device_*` は使う機能が出たら足す。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackupDomain {
    Root,
    File,
    Database,
    Sharedpref,
    External,
}

impl BackupDomain {
    /// XML へ出す Android の原語。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::File => "file",
            Self::Database => "database",
            Self::Sharedpref => "sharedpref",
            Self::External => "external",
        }
    }
}

/// アプリの `info-plist`（`fandhe-app.<os>.info-plist`）の検証。アプリは `*UsageDescription` も書ける
/// （機能が要求したキーと文言が食い違えば、統合でエラーになる）。検査は制御文字と、説明文キー
/// （修飾子を落として `UsageDescription` で終わるもの）の値が空白だけでない文字列であること。
pub(crate) fn info_plist_problems(field: &str, m: &Map<String, Value>) -> Vec<Problem> {
    let mut c = Ctx(Vec::new());
    for (k, v) in m {
        c.check(
            no_ctrl(k) && json_no_ctrl(v),
            &format!("{field}.{k}"),
            "制御文字は使えません",
        );
        // 説明文は `usage-descriptions` と同じ基準（文字列で、空白だけでない）にする。
        if strip_qualifier(k).ends_with("UsageDescription") {
            c.check(
                v.as_str().is_some_and(|t| !t.trim().is_empty()),
                &format!("{field}.{k}"),
                "説明文は空白だけでない文字列にしてください",
            );
        }
    }
    c.0
}

/// アプリの `entitlements`（`fandhe-app.<os>.entitlements`）の検証。機能の宣言と同じ `Ctx::entitlements` を通し、
/// App Group の誘導先だけアプリの欄（機能の `app-groups` と `app-group-prefix`）にする。
pub(crate) fn entitlements_problems(field: &str, m: &Map<String, Value>) -> Vec<Problem> {
    let mut c = Ctx(Vec::new());
    c.entitlements(
        field,
        m,
        [
            "App Group は機能の宣言の `app-groups` と `fandhe-app.app-group-prefix` から生成されるため、ここには書けません",
            "iCloud コンテナは機能の宣言の `icloud-containers` と `fandhe-app.icloud-container-prefix` から生成されるため、ここには書けません",
        ],
    );
    c.0
}

/// アプリの `android` 欄（`fandhe-app.android`。機能の宣言と同じ型）の検証。機能の宣言と同じ `validate_android` を通す。
/// 欄のパスは `android.` 始まり（呼び出し側が `fandhe-app.` を前置する）。
pub(crate) fn android_problems(a: &Android) -> Vec<Problem> {
    let mut c = Ctx(Vec::new());
    validate_android(&mut c, a);
    c.0
}

/// `backup-exclusions` の検証。機能の宣言（`android.backup-exclusions`）とアプリの入力
/// （`fandhe-app.android.backup-exclusions`）が同じ規則を通す。
fn backup_exclusion_problems(field: &str, list: &[BackupExclusion]) -> Vec<Problem> {
    let mut c = Ctx(Vec::new());
    let mut seen = BTreeSet::new();
    for (i, e) in list.iter().enumerate() {
        let f = format!("{field}[{i}].path");
        c.check(
            // 空の区切り（`a//b`・末尾 `/`）も拒む。同じ対象が別の綴りで重複検査と verify-scope の照合をすり抜けないよう、綴りを 1 つに揃える。
            is_rel_path(&e.path)
                && !e.path.contains('"')
                && e.path.split('/').all(|s| s != "." && !s.is_empty()),
            &f,
            format!(
                "`{}` は domain 直下からの相対パスにしてください（空・絶対・`.`・`..`・空の区切り・`\\`・`:`・`\"` は不可。`.` はドメイン全体の除外になるため書けません）",
                e.path
            ),
        );
        c.check(
            seen.insert((e.domain, e.path.as_str())),
            &f,
            format!("`{}` が重複しています", e.path),
        );
    }
    c.0
}

/// `<queries>` 内の `<intent>` の宣言。`actions` の各要素が別々の `<intent>` になる。
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct QueryIntent {
    pub actions: Vec<String>,
}

/// MainActivity に機能の宣言が足せる属性。`exported`・`launchMode`・`taskAffinity`・`permission`・`enabled` など
/// アプリ本体の入口の公開範囲や起動方式を、依存 crate が書き換えられないよう許可リストにする（security.md A05）。
/// `WEB_MANIFEST_MEMBERS` と同じ形。要る機能が出たら足す。
///
/// 各要素は（属性名, 許す値の完全一致リスト）。値域は check（本 crate の検証）と gen（`native.rs`）が同じ定義を参照する。
/// `supportsPictureInPicture` は Android の `boolean` 属性なので `"true"` / `"false"` だけ（大文字小文字も区別する）。
pub const MAIN_ACTIVITY_ATTRIBUTES: &[(&str, &[&str])] =
    &[("supportsPictureInPicture", &["true", "false"])];

/// 許可リストの属性 `key` に対する値 `v` の可否。`key` が許可外なら `None`。
pub fn main_activity_attribute_allows(key: &str, v: &str) -> Option<bool> {
    MAIN_ACTIVITY_ATTRIBUTES
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, vals)| vals.contains(&v))
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Permission {
    pub name: String,
    pub max_sdk: Option<u32>,
    /// `android:usesPermissionFlags`。値は Android の原語。
    #[serde(default)]
    pub flags: BTreeSet<PermissionFlag>,
}

/// `usesPermissionFlags` の値。Android がフラグを足し、使う機能が出たらここへ足す。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
pub enum PermissionFlag {
    #[serde(rename = "neverForLocation")]
    NeverForLocation,
}

impl PermissionFlag {
    /// Manifest へ出す Android の原語。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NeverForLocation => "neverForLocation",
        }
    }

    /// 成果物（aapt2 の出力）の `usesPermissionFlags` に立つビット（`R.attr.usesPermissionFlags` の値）。
    /// verify-scope が観測値と照合する。フラグを足すときは網羅的 match でここも定義させる。
    pub fn bit(&self) -> u32 {
        match self {
            Self::NeverForLocation => 0x0001_0000,
        }
    }
}

/// `required` は省略不可（暗黙の既定値による端末の除外を防ぐ）。
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Feature {
    pub name: String,
    pub required: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ComponentKind {
    Activity,
    /// `<activity-alias>`。`target-activity` が必須。
    #[serde(rename = "activity-alias")]
    ActivityAlias,
    Service,
    Receiver,
    Provider,
}

impl ComponentKind {
    /// Manifest の要素名。
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Activity => "activity",
            Self::ActivityAlias => "activity-alias",
            Self::Service => "service",
            Self::Receiver => "receiver",
            Self::Provider => "provider",
        }
    }
}

/// `exported` は省略不可（意図しない公開を防ぐ）。
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Component {
    pub kind: ComponentKind,
    pub name: String,
    pub exported: bool,
    /// `activity-alias` の対象。同じ宣言の `kind = "activity"` の `name`。
    pub target_activity: Option<String>,
    /// 他の `android:*` 属性（`android:` を除いた名前）。
    #[serde(default)]
    pub attributes: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub intent_filters: Vec<IntentFilter>,
    #[serde(default)]
    pub meta_data: Vec<MetaData>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct IntentFilter {
    pub actions: Vec<String>,
    #[serde(default)]
    pub categories: Vec<String>,
    #[serde(default)]
    pub data: Vec<IntentData>,
}

/// `<data>` の属性。名前は Android の原語。
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IntentData {
    pub scheme: Option<String>,
    pub host: Option<String>,
    pub mime_type: Option<String>,
    pub path_prefix: Option<String>,
}

/// `resource` と `value` はどちらか一方。
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct MetaData {
    pub name: String,
    pub resource: Option<String>,
    pub value: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Windows {
    /// パッケージ ID が要る機能なら true。生成には影響しない（付けるかはアプリの `fandhe-app.windows` が決める）。
    #[serde(default)]
    pub identity: bool,
    /// AppxManifest の `<DeviceCapability Name>`。書ける名前は [`WINDOWS_DEVICE_CAPABILITIES`] だけ。
    #[serde(default)]
    pub capabilities: Vec<String>,
}

/// 機能の宣言が書ける `DeviceCapability` の名前。依存 crate がアプリの権限を広げられないよう許可リストにする
/// （security.md A05）。要る機能が出たら足す。
pub const WINDOWS_DEVICE_CAPABILITIES: &[&str] = &["location", "microphone", "webcam"];

/// 検証で見つかった問題 1 件。`field` は欄のパス（例 `android.gradle[0]`）。
#[derive(Debug, Clone, PartialEq)]
pub struct Problem {
    pub field: String,
    pub message: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.field, self.message)
    }
}

/// `package.metadata.fandhe` の JSON を型へ読む。未知キー・型違いは `Problem` になる。
pub fn parse(value: Value) -> Result<Declaration, Problem> {
    serde_json::from_value(value).map_err(|e| Problem {
        field: "(構造)".into(),
        message: e.to_string(),
    })
}

// ---- 判定関数 ----

fn is_kebab(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && !s.ends_with('-')
        && !s.contains("--")
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn is_ident(s: &str) -> bool {
    let mut cs = s.chars();
    cs.next().is_some_and(|c| c.is_ascii_alphabetic())
        && cs.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// ドット区切りの Java 識別子。先頭 `.` の相対名は空セグメントになり拒否される。
fn is_java_name(s: &str) -> bool {
    !s.is_empty()
        && s.split('.').all(|seg| {
            let mut cs = seg.chars();
            cs.next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && cs.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
        })
}

fn is_rel_path(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('/')
        && !s.contains(['\\', ':'])
        && !s
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{FFFE}' | '\u{FFFF}'))
        && s.split('/').all(|seg| seg != "..")
}

/// Info.plist のキーから端末修飾子（`key-<platform>~<device>` の `-…`・`~…`）を落とす。
/// 機能の `info-plist` の説明文拒否判定と、アプリの追記（`native::append_app`）が使う。
/// 追記では、修飾子つきのキーが生成値の素のキーを上書きしないかの照合と、説明文の検査の対象判定に使う。
pub(crate) fn strip_qualifier(k: &str) -> &str {
    &k[..k.find(['-', '~']).unwrap_or(k.len())]
}

pub(crate) fn no_ctrl(s: &str) -> bool {
    // XML 1.0 で不正な U+FFFE・U+FFFF も拒否する（plist・Manifest へそのまま出すため）。
    !s.chars()
        .any(|c| c.is_control() || matches!(c, '\u{FFFE}' | '\u{FFFF}'))
}

fn json_no_ctrl(v: &Value) -> bool {
    match v {
        Value::String(s) => no_ctrl(s),
        Value::Array(a) => a.iter().all(json_no_ctrl),
        Value::Object(m) => m.iter().all(|(k, v)| no_ctrl(k) && json_no_ctrl(v)),
        _ => true,
    }
}

fn is_gradle(s: &str) -> bool {
    let parts: Vec<&str> = s.split(':').collect();
    let ok = |p: &str| {
        !p.is_empty()
            && p.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    };
    // 版は数字始まり。`+`・`latest`・範囲・変数は文字集合で落ちる。SNAPSHOT は版文字列のまま中身が変わるので固定版でない。
    parts.len() == 3
        && parts.iter().all(|p| ok(p))
        && parts[2].starts_with(|c: char| c.is_ascii_digit())
        && !parts[2].to_ascii_uppercase().ends_with("-SNAPSHOT")
}

fn is_deployment_target(s: &str) -> bool {
    s.split_once('.').is_some_and(|(a, b)| {
        !a.is_empty()
            && !b.is_empty()
            && a.chars().all(|c| c.is_ascii_digit())
            && b.chars().all(|c| c.is_ascii_digit())
    })
}

// ---- 検証 ----

struct Ctx(Vec<Problem>);

impl Ctx {
    fn bad(&mut self, field: &str, message: impl Into<String>) {
        self.0.push(Problem {
            field: field.to_string(),
            message: message.into(),
        });
    }
    fn check(&mut self, ok: bool, field: &str, message: impl Into<String>) {
        if !ok {
            self.bad(field, message);
        }
    }
    fn scoped_url(&mut self, field: &str, v: &Value) {
        self.check(
            v.as_str().is_some_and(is_scoped_url),
            field,
            "`./` で始まる相対 URL にしてください（`..` のセグメント・`\\`・`//` は不可）",
        );
    }
    fn dup<'a>(&mut self, field: &str, names: impl Iterator<Item = &'a str>) {
        let mut seen = BTreeSet::new();
        for n in names {
            if !seen.insert(n) {
                self.bad(field, format!("`{n}` が重複しています"));
            }
        }
    }
    fn paths(&mut self, field: &str, paths: &[String]) {
        for (i, p) in paths.iter().enumerate() {
            self.check(
                is_rel_path(p),
                &format!("{field}[{i}]"),
                format!("`{p}` は crate からの相対パスにしてください（空・絶対・`..`・`\\`・`:` は不可）"),
            );
        }
    }
    fn idents(&mut self, field: &str, names: &[String]) {
        for (i, n) in names.iter().enumerate() {
            self.check(
                is_ident(n),
                &format!("{field}[{i}]"),
                format!("`{n}` は英数字と `_` の識別子にしてください"),
            );
        }
    }
    /// コンポーネントと `<application>` 直下で共通の `meta-data` の検証。
    fn meta_data(&mut self, field: &str, list: &[MetaData]) {
        for (j, m) in list.iter().enumerate() {
            let mp = format!("{field}[{j}]");
            self.check(
                is_java_name(&m.name),
                &format!("{mp}.name"),
                format!("`{}` はドット区切りの識別子にしてください", m.name),
            );
            match (&m.resource, &m.value) {
                (Some(r), None) => self.check(
                    r.starts_with('@') && no_ctrl(r),
                    &mp,
                    "resource は `@xml/...` の形にしてください",
                ),
                (None, Some(v)) => self.check(no_ctrl(v), &mp, "制御文字は使えません"),
                _ => self.bad(
                    &mp,
                    "`resource` と `value` はどちらか一方だけを書いてください",
                ),
            }
        }
    }
    /// Apple 本体と拡張の `usage-descriptions` 共通の検証。
    fn usage_descriptions(&mut self, field: &str, keys: &[String]) {
        for (i, k) in keys.iter().enumerate() {
            self.check(
                is_ident(k) && k.ends_with("UsageDescription"),
                &format!("{field}[{i}]"),
                format!("`{k}` は `*UsageDescription` のキーにしてください"),
            );
        }
    }
    /// 生成時に正式 ID へ展開する記号名（`app-groups`・`icloud-containers`）。`full` は拒否する正式 ID の目印。
    fn symbols(&mut self, field: &str, names: &[String], full: &str) {
        for (i, g) in names.iter().enumerate() {
            self.check(
                is_kebab(g),
                &format!("{field}[{i}]"),
                format!("`{g}` は記号名（小文字英数字とハイフン）にしてください。{full} を含む正式 ID は生成時に展開します"),
            );
        }
    }
    fn plist(&mut self, field: &str, m: &Map<String, Value>) {
        for (k, v) in m {
            self.check(
                !strip_qualifier(k).ends_with("UsageDescription"),
                &format!("{field}.{k}"),
                "説明文は既定値を持たず利用者が書きます（`-iphoneos`・`~ipad` 等の修飾子つきも同じ）。`usage-descriptions` にキーだけを書いてください",
            );
            self.check(
                no_ctrl(k) && json_no_ctrl(v),
                &format!("{field}.{k}"),
                "制御文字は使えません",
            );
        }
    }
    /// `hints` は生成側が組み立てるキー（App Group・iCloud コンテナの順）を直接書いたときの誘導文
    /// （機能の宣言とアプリの追記で書き先が違う）。
    fn entitlements(&mut self, field: &str, m: &Map<String, Value>, hints: [&str; 2]) {
        for (k, v) in m {
            for (key, hint) in [APP_GROUPS_KEY, ICLOUD_CONTAINERS_KEY]
                .into_iter()
                .zip(hints)
            {
                self.check(k != key, &format!("{field}.{k}"), hint);
            }
            self.check(
                no_ctrl(k) && json_no_ctrl(v),
                &format!("{field}.{k}"),
                "制御文字は使えません",
            );
        }
    }
    fn intent_filters(&mut self, field: &str, fs: &[IntentFilter]) {
        for (i, f) in fs.iter().enumerate() {
            let p = format!("{field}[{i}]");
            self.check(
                !f.actions.is_empty(),
                &format!("{p}.actions"),
                "1 件以上が必要です",
            );
            for a in f.actions.iter().chain(&f.categories) {
                self.check(
                    is_java_name(a),
                    &p,
                    format!("`{a}` はドット区切りの識別子にしてください"),
                );
            }
            for d in &f.data {
                let vals = [&d.scheme, &d.host, &d.mime_type, &d.path_prefix];
                self.check(
                    vals.iter().all(|v| v.as_deref().is_none_or(no_ctrl)),
                    &format!("{p}.data"),
                    "制御文字は使えません",
                );
            }
        }
    }
}

/// 構造が型に合った宣言の意味を検査し、問題をすべて返す（空なら正常）。
pub fn validate(d: &Declaration) -> Vec<Problem> {
    let mut c = Ctx(Vec::new());
    c.check(
        is_kebab(&d.id),
        "id",
        format!(
            "`{}` は kebab-case（小文字英数字とハイフン）にしてください",
            d.id
        ),
    );
    for (os, a) in [("ios", &d.ios), ("macos", &d.macos)] {
        if let Some(a) = a {
            validate_apple(&mut c, os, a);
        }
    }
    if let Some(a) = &d.android {
        validate_android(&mut c, a);
    }
    if let Some(w) = &d.windows {
        for (i, n) in w.capabilities.iter().enumerate() {
            c.check(
                WINDOWS_DEVICE_CAPABILITIES.contains(&n.as_str()),
                &format!("windows.capabilities[{i}]"),
                format!("`{n}` は書けません。書けるのは {WINDOWS_DEVICE_CAPABILITIES:?} だけです"),
            );
        }
        c.dup(
            "windows.capabilities",
            w.capabilities.iter().map(String::as_str),
        );
    }
    if let Some(w) = &d.web {
        for (k, v) in &w.manifest {
            let field = format!("web.manifest.{k}");
            c.check(
                WEB_MANIFEST_MEMBERS.contains(&k.as_str()),
                &field,
                format!(
                    "機能の宣言が書ける manifest のメンバーは {WEB_MANIFEST_MEMBERS:?} だけです"
                ),
            );
            validate_web_member(&mut c, &field, k, v);
            c.check(
                no_ctrl(k) && json_no_ctrl(v),
                &field,
                "制御文字は使えません",
            );
        }
        c.paths("web.files", &w.files);
        let prefix = format!("{}-", d.id);
        for (i, p) in w.files.iter().enumerate() {
            let name = web_file_name(p);
            c.check(
                name.len() > prefix.len() && name.starts_with(&prefix),
                &format!("web.files[{i}]"),
                format!("写し先の名前 `{name}` は `{prefix}` で始めてください（成果物の直下へ写すため）"),
            );
            c.check(
                name.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'))
                    && !name.ends_with('.'),
                &format!("web.files[{i}]"),
                format!("写し先の名前 `{name}` は小文字英数字と `.`・`_`・`-` にしてください（末尾の `.` は不可）"),
            );
        }
        c.dup("web.files", w.files.iter().map(|p| web_file_name(p)));
    }
    c.0
}

/// `web.manifest` のメンバーの値の形を検査する（capability-declaration.md 3 節）。許可リスト外のメンバーは呼び出し側が断る。
/// 配列のメンバーは要素のキーを固定し、未知のキーを断る（`icons` などは要る機能が出たら足す）。
fn validate_web_member(c: &mut Ctx, field: &str, k: &str, v: &Value) {
    type Item = fn(&mut Ctx, &str, &Map<String, Value>);
    let (keys, item): (&[&str], Item) = match k {
        "share_target" => {
            c.check(v.is_object(), field, "オブジェクトにしてください");
            return;
        }
        "shortcuts" => (&["name", "url"], |c, p, o| {
            c.check(
                o["name"].as_str().is_some_and(|s| !s.is_empty()),
                &format!("{p}.name"),
                "空でない文字列にしてください",
            );
            c.scoped_url(&format!("{p}.url"), &o["url"]);
        }),
        "file_handlers" => (&["action", "accept"], |c, p, o| {
            c.scoped_url(&format!("{p}.action"), &o["action"]);
            let ap = format!("{p}.accept");
            let Some(m) = o["accept"].as_object().filter(|m| !m.is_empty()) else {
                c.bad(&ap, "1 件以上のオブジェクトにしてください");
                return;
            };
            for (mime, exts) in m {
                c.check(
                    is_mime(mime),
                    &ap,
                    format!("`{mime}` は MIME 型（`type/subtype`。小文字英数字と `.`・`+`・`-`）にしてください"),
                );
                c.check(
                    exts.as_array().is_some_and(|a| {
                        !a.is_empty() && a.iter().all(|e| e.as_str().is_some_and(is_ext))
                    }),
                    &format!("{ap}.{mime}"),
                    "1 件以上の拡張子（`.` に続く小文字英数字）の配列にしてください",
                );
            }
        }),
        _ => return,
    };
    let Some(items) = v.as_array().filter(|a| !a.is_empty()) else {
        c.bad(field, "1 件以上のオブジェクトの配列にしてください");
        return;
    };
    for (i, it) in items.iter().enumerate() {
        let p = format!("{field}[{i}]");
        match it.as_object() {
            Some(o) if o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k)) => {
                item(c, &p, o)
            }
            _ => c.bad(
                &p,
                format!("キーが {keys:?} だけのオブジェクトにしてください"),
            ),
        }
    }
}

/// `./` で始まり、`..` のセグメント（`%2e` の綴りを含む）・`\`・`//` を含まない相対 URL か。
/// 依存 crate が manifest の scope の外や別のオリジンへ誘導できないようにする（security.md A05）。
fn is_scoped_url(s: &str) -> bool {
    let path = s.split(['?', '#']).next().unwrap_or(s);
    s.starts_with("./")
        && !s.contains('\\')
        && !s.contains("//")
        && !path
            .split('/')
            .any(|seg| seg.to_ascii_lowercase().replace("%2e", ".") == "..")
}

/// `type/subtype` で、どちらも小文字英数字と `.`・`+`・`-` だけか。
fn is_mime(s: &str) -> bool {
    let ok = |p: &str| {
        !p.is_empty()
            && p.bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'+' | b'-'))
    };
    s.split_once('/').is_some_and(|(t, st)| ok(t) && ok(st))
}

/// `.` に続く小文字英数字（`.txt` など）か。
fn is_ext(s: &str) -> bool {
    s.strip_prefix('.')
        .is_some_and(|e| !e.is_empty() && e.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9')))
}

const GROUP_ID_MARKS: &str = "`group.`・`$`・`.`";

fn validate_apple(c: &mut Ctx, os: &str, a: &Apple) {
    c.usage_descriptions(&format!("{os}.usage-descriptions"), &a.usage_descriptions);
    c.idents(&format!("{os}.frameworks"), &a.frameworks);
    c.symbols(&format!("{os}.app-groups"), &a.app_groups, GROUP_ID_MARKS);
    c.symbols(
        &format!("{os}.icloud-containers"),
        &a.icloud_containers,
        "`iCloud.`・`.`",
    );
    c.plist(&format!("{os}.info-plist"), &a.info_plist);
    c.entitlements(
        &format!("{os}.entitlements"),
        &a.entitlements,
        [
            "App Group は `app-groups` に記号名で書いてください",
            "iCloud コンテナは `icloud-containers` に記号名で書いてください",
        ],
    );
    c.dup(
        &format!("{os}.extensions"),
        a.extensions.iter().map(|e| e.name.as_str()),
    );
    for (i, e) in a.extensions.iter().enumerate() {
        let p = format!("{os}.extensions[{i}]");
        c.check(
            is_ident(&e.name),
            &format!("{p}.name"),
            format!("`{}` は識別子にしてください", e.name),
        );
        c.check(
            is_kebab(&e.bundle_suffix),
            &format!("{p}.bundle-suffix"),
            "小文字英数字とハイフンにしてください",
        );
        c.check(
            is_deployment_target(&e.deployment_target),
            &format!("{p}.deployment-target"),
            "`14.0` のように 数字.数字 にしてください",
        );
        c.check(
            !e.sources.is_empty(),
            &format!("{p}.sources"),
            "1 件以上が必要です",
        );
        c.paths(&format!("{p}.sources"), &e.sources);
        c.usage_descriptions(&format!("{p}.usage-descriptions"), &e.usage_descriptions);
        c.idents(&format!("{p}.frameworks"), &e.frameworks);
        c.symbols(&format!("{p}.app-groups"), &e.app_groups, GROUP_ID_MARKS);
        c.plist(&format!("{p}.info-plist"), &e.info_plist);
        c.entitlements(
            &format!("{p}.entitlements"),
            &e.entitlements,
            [
                "App Group は `app-groups` に記号名で書いてください",
                "iCloud コンテナは本体の `icloud-containers` に記号名で書いてください（拡張には出しません）",
            ],
        );
        c.check(
            e.info_plist.contains_key("NSExtension"),
            &format!("{p}.info-plist"),
            "拡張ターゲットには `NSExtension` が必要です",
        );
    }
}

fn validate_android(c: &mut Ctx, a: &Android) {
    c.dup(
        "android.permissions",
        a.permissions.iter().map(|p| p.name.as_str()),
    );
    for (i, p) in a.permissions.iter().enumerate() {
        c.check(
            is_java_name(&p.name),
            &format!("android.permissions[{i}].name"),
            format!("`{}` はドット区切りの識別子にしてください", p.name),
        );
    }
    c.dup(
        "android.features",
        a.features.iter().map(|f| f.name.as_str()),
    );
    for (i, f) in a.features.iter().enumerate() {
        c.check(
            is_java_name(&f.name),
            &format!("android.features[{i}].name"),
            format!("`{}` はドット区切りの識別子にしてください", f.name),
        );
    }
    for (i, g) in a.gradle.iter().enumerate() {
        c.check(
            is_gradle(g),
            &format!("android.gradle[{i}]"),
            format!("`{g}` は `group:artifact:version` の固定版（数字始まり。`+`・`latest`・範囲・変数・`-SNAPSHOT` は不可）にしてください"),
        );
    }
    c.paths("android.java", &a.java);
    c.paths("android.res", &a.res);
    for (i, q) in a.queries.iter().enumerate() {
        let f = format!("android.queries[{i}].actions");
        c.check(!q.actions.is_empty(), &f, "1 件以上が必要です");
        for act in &q.actions {
            c.check(
                is_java_name(act),
                &f,
                format!("`{act}` はドット区切りの識別子にしてください"),
            );
        }
    }
    c.0.extend(backup_exclusion_problems(
        "android.backup-exclusions",
        &a.backup_exclusions,
    ));
    c.intent_filters(
        "android.main-activity-intent-filters",
        &a.main_activity_intent_filters,
    );
    for (key, v) in &a.main_activity_attributes {
        let f = format!("android.main-activity-attributes.{key}");
        match main_activity_attribute_allows(key, v) {
            None => c.bad(
                &f,
                format!(
                    "`{key}` は書けません（書けるのは {:?} だけ）",
                    MAIN_ACTIVITY_ATTRIBUTES
                        .iter()
                        .map(|(k, _)| k)
                        .collect::<Vec<_>>()
                ),
            ),
            Some(false) => c.bad(
                &f,
                format!("`{v:?}` は使えません（書けるのは `\"true\"` / `\"false\"` だけ）"),
            ),
            Some(true) => {}
        }
    }
    c.dup(
        "android.application-meta-data",
        a.application_meta_data.iter().map(|m| m.name.as_str()),
    );
    c.meta_data("android.application-meta-data", &a.application_meta_data);
    c.dup(
        "android.components",
        a.components.iter().map(|k| k.name.as_str()),
    );
    for (i, k) in a.components.iter().enumerate() {
        let p = format!("android.components[{i}]");
        c.check(
            is_java_name(&k.name) && k.name.contains('.'),
            &format!("{p}.name"),
            format!("`{}` は完全修飾名にしてください（先頭 `.` の相対名・ドットなしの単一名は利用者の applicationId で解決されて壊れます）", k.name),
        );
        for (key, v) in &k.attributes {
            c.check(
                !key.is_empty()
                    && key.chars().all(|ch| ch.is_ascii_alphabetic())
                    && key != "name"
                    && key != "exported"
                    && key != "targetActivity",
                &format!("{p}.attributes.{key}"),
                "属性名は英字のみで、`name`・`exported`・`targetActivity` は専用の欄に書いてください",
            );
            c.check(
                no_ctrl(v),
                &format!("{p}.attributes.{key}"),
                "制御文字は使えません",
            );
        }
        c.intent_filters(&format!("{p}.intent-filters"), &k.intent_filters);
        c.meta_data(&format!("{p}.meta-data"), &k.meta_data);
        match (&k.kind, &k.target_activity) {
            (ComponentKind::ActivityAlias, Some(t)) => c.check(
                a.components
                    .iter()
                    .any(|o| o.kind == ComponentKind::Activity && &o.name == t),
                &format!("{p}.target-activity"),
                format!("`{t}` は同じ宣言の `kind = \"activity\"` の `name` にしてください（別機能の Activity は指せません）"),
            ),
            (ComponentKind::ActivityAlias, None) => c.bad(
                &format!("{p}.target-activity"),
                "`activity-alias` には `target-activity` が必要です",
            ),
            (_, Some(_)) => c.bad(
                &format!("{p}.target-activity"),
                "`target-activity` は `activity-alias` だけに書けます",
            ),
            (_, None) => {}
        }
    }
}

/// `java`・`res`・`sources`・`web.files` が crate 内に実在するか確かめる（symlink による crate 外への脱出も拒否。
/// `web.files` は通常ファイルであることも確かめる）。
/// 構造の検証（[`validate`]）と分けるのは、fixture のように crate の位置を持たない入力があるため。
pub fn check_paths(d: &Declaration, crate_dir: &Path) -> Vec<Problem> {
    let mut c = Ctx(Vec::new());
    let root = match crate_dir.canonicalize() {
        Ok(r) => r,
        Err(e) => {
            c.bad(
                "(crate)",
                format!("{} を解決できません: {e}", crate_dir.display()),
            );
            return c.0;
        }
    };
    let mut probe = |field: String, rel: &str, file: bool| match root.join(rel).canonicalize() {
        Ok(p) if !p.starts_with(&root) => {
            c.bad(&field, format!("`{rel}` が crate の外を指しています"))
        }
        Ok(p) if file && !p.is_file() => {
            c.bad(&field, format!("`{rel}` は通常ファイルではありません"))
        }
        Ok(_) => {}
        Err(_) => c.bad(&field, format!("`{rel}` が存在しません")),
    };
    if let Some(a) = &d.android {
        for (i, p) in a.java.iter().enumerate() {
            probe(format!("android.java[{i}]"), p, false);
        }
        for (i, p) in a.res.iter().enumerate() {
            probe(format!("android.res[{i}]"), p, false);
        }
    }
    for (os, a) in [("ios", &d.ios), ("macos", &d.macos)] {
        for (i, e) in a.iter().flat_map(|a| &a.extensions).enumerate() {
            for (j, p) in e.sources.iter().enumerate() {
                probe(format!("{os}.extensions[{i}].sources[{j}]"), p, false);
            }
        }
    }
    for (i, p) in d.web.iter().flat_map(|w| &w.files).enumerate() {
        probe(format!("web.files[{i}]"), p, true);
    }
    c.0
}
