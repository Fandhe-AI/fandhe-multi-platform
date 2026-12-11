"""verify-device-launch.sh のプロビジョニングプロファイル検証（bundle id・Team・対象実機・有効期限）。

使い方:
  provisioning_profile.py select <bundle_id> <team_id> <hardware_udid> <dir>...
  provisioning_profile.py check <path> <bundle_id> <team_id> <hardware_udid>
  provisioning_profile.py entitlements <復号済みの profile の plist> <bundle_id> <宣言の App.entitlements> <宣言の bundle id>
- 成功: select・check は採用するパスを、entitlements は codesign に渡す plist を stdout へ出し 0 で終わる
- 失敗: "REASON:<段階>" を stdout へ出し 1 で終わる（段階は STAGE_RANK のキー・missing-entitlements:<キー>・
  missing-app-groups:<App Group>・unreadable-profile・unreadable-entitlements・usage）
"""

import datetime
import plistlib
import subprocess
import sys
from pathlib import Path

STAGE_RANK = {
    "no-bundle-match": 0,
    "team-mismatch": 1,
    "device-not-provisioned": 2,
    "expired": 3,
    "ok": 4,
}


def load_profile(path):
    """.mobileprovision を復号して dict で返す。読めなければ None。"""
    try:
        decoded = subprocess.run(
            ["security", "cms", "-D", "-i", str(path)],
            check=True,
            capture_output=True,
        ).stdout
        return plistlib.loads(decoded)
    except Exception:
        return None


def load_plist(path):
    """plist ファイルを読んで返す。読めない・壊れていれば None（呼び出し元が REASON: で案内するため）。"""
    try:
        with open(path, "rb") as f:
            return plistlib.load(f)
    except Exception:
        return None


def match_app_id(app_id, bundle_id):
    """application-identifier が bundle_id を許すなら (prefix, 完全一致か) を、許さなければ None を返す。

    cargo-fandhe の device_entitlements と同じ規則: App ID 部分の完全一致か、末尾 `*` の前方一致。
    末尾一致は通さない（"<Team>.other.<bundle_id>" を通してしまうため）。
    """
    if not isinstance(app_id, str) or "." not in app_id:
        return None
    prefix, pattern = app_id.split(".", 1)
    if pattern == bundle_id:
        return prefix, True
    if pattern.endswith("*") and bundle_id.startswith(pattern[:-1]):
        return prefix, False
    return None


def follow_bundle_id(value, declared_bundle_id, bundle_id):
    """宣言の値のうち `<prefix>.<declared_bundle_id>`（prefix は `.`・`*` を含まない）を `<prefix>.<bundle_id>` にする。

    gen は Cargo.toml の bundle id で宣言を作るため、FANDHE_IOS_BUNDLE_ID で変えた実効 bundle id へ追従させる。
    配列の中の文字列も見る。ワイルドカードやほかの形の値はそのまま返す。
    - 追従しない形: `<prefix>.<declared_bundle_id>.<続き>`・辞書の中の値。いまの宣言は真偽値だけで、
      App Group は bundle id ではなく app-group-prefix から作るため。宣言がこの形を出すようになったら広げる
    """
    if isinstance(value, list):
        return [follow_bundle_id(v, declared_bundle_id, bundle_id) for v in value]
    if isinstance(value, str):
        prefix, dot, rest = value.partition(".")
        if dot and rest == declared_bundle_id and prefix and "*" not in prefix:
            return f"{prefix}.{bundle_id}"
    return value


def expand_xcode_vars(value, team, bundle_id):
    """宣言の値の `$(TeamIdentifierPrefix)`・`$(CFBundleIdentifier)` を `<team>.`・bundle_id にする（配列の中も）。"""
    if isinstance(value, list):
        return [expand_xcode_vars(v, team, bundle_id) for v in value]
    if isinstance(value, str):
        return value.replace("$(TeamIdentifierPrefix)", f"{team}.").replace("$(CFBundleIdentifier)", bundle_id)
    return value


# 宣言が無くてもプロファイルの値のまま署名に入れるキー（根拠は cargo-fandhe の ios_device.rs の PROFILE_KEYS）。
# icloud-container-environment は iCloud を宣言したときだけ残す（同じく ICLOUD_ENV）。
PROFILE_KEYS = (
    "application-identifier",
    "com.apple.developer.team-identifier",
    "get-task-allow",
    "keychain-access-groups",
    "beta-reports-active",
)
APP_GROUPS = "com.apple.security.application-groups"
ENVIRONMENT_KEYS = ("com.apple.developer.devicecheck.appattest-environment", "aps-environment")


def strings(value):
    """値に含まれる文字列（配列・辞書の中も）。"""
    if isinstance(value, str):
        return [value]
    if isinstance(value, list):
        return [s for v in value for s in strings(v)]
    if isinstance(value, dict):
        return [s for v in value.values() for s in strings(v)]
    return []


def environment(have, want):
    """App Attest・push の環境の署名する値（have はプロファイルの値、want は宣言の値）。

    宣言をプロファイルが許さず、プロファイルの値が development・production の 1 つだけならその値にする
    （App Store 用が production だけを許す場合。cargo-fandhe の ios_device.rs の environment と同じ）。
    """
    have = strings(have)
    if len(have) == 1 and have[0] in ("development", "production") and have[0] not in strings(want):
        return have[0]
    return want


def signing_entitlements(profile, bundle_id, wanted, declared_bundle_id=None):
    """codesign に渡す entitlements を (dict, None) で、渡せなければ (None, REASON) で返す。

    cargo-fandhe の device_entitlements と同じ: application-identifier は `<prefix>.<bundle_id>` にし、
    宣言（wanted、gen の App.entitlements）のキーはプロファイルに無ければ止め、あれば宣言の値にする。
    宣言にも PROFILE_KEYS にも無いキーは外す（App ID で有効なだけの capability を署名に載せない）。
    - declared_bundle_id: 宣言を作ったときの bundle id。値は follow_bundle_id で bundle_id へ追従させる
    - Xcode の変数は expand_xcode_vars で展開する。Team はプロファイルの team-identifier、無ければ App ID の接頭辞
    - 宣言した値がプロファイルの許す範囲かは App Group だけ見る。App Attest・push の環境は environment で決める
    - REASON: "no-bundle-match"・"missing-entitlements:<キー>・…"・"missing-app-groups:<App Group>・…"（この順で 1 つ）
    """
    entitlements = (profile or {}).get("Entitlements") if isinstance(profile, dict) else None
    if not isinstance(entitlements, dict):
        return None, "no-bundle-match"
    entitlements = dict(entitlements)
    matched = match_app_id(entitlements.get("application-identifier"), bundle_id)
    if matched is None:
        return None, "no-bundle-match"
    entitlements["application-identifier"] = f"{matched[0]}.{bundle_id}"
    team = entitlements.get("com.apple.developer.team-identifier") or matched[0]
    declared = {
        k: expand_xcode_vars(follow_bundle_id(v, declared_bundle_id, bundle_id), team, bundle_id)
        for k, v in (wanted or {}).items()
        if k != "application-identifier"
    }
    missing = sorted(k for k in declared if k not in entitlements)
    if missing:
        return None, "missing-entitlements:" + "・".join(missing)
    have_groups = strings(entitlements.get(APP_GROUPS))
    groups = [g for g in strings(declared.get(APP_GROUPS)) if g not in have_groups]
    if groups:
        return None, "missing-app-groups:" + "・".join(groups)
    for k in ENVIRONMENT_KEYS:
        if k in declared:
            declared[k] = environment(entitlements[k], declared[k])
    icloud = "com.apple.developer.icloud-services" in declared
    entitlements = {
        k: v
        for k, v in entitlements.items()
        if k in PROFILE_KEYS or (icloud and k == "com.apple.developer.icloud-container-environment")
    }
    entitlements.update(declared)
    return entitlements, None


def evaluate(profile, bundle_id, team_id, hardware_udid, now):
    """復号済みのプロファイル 1 件を検証し、(reason, expiry_or_none, 完全一致か) を返す。

    - reason: STAGE_RANK のキー（"ok" が成功）。profile が None なら "no-bundle-match"
    - now: UTC の naive datetime（plistlib が ExpirationDate を UTC の naive で返すため）
    """
    if not isinstance(profile, dict):
        return "no-bundle-match", None, False

    entitlements = profile.get("Entitlements", {}) or {}
    if not isinstance(entitlements, dict):
        return "no-bundle-match", None, False
    matched = match_app_id(entitlements.get("application-identifier"), bundle_id)
    if matched is None:
        return "no-bundle-match", None, False
    app_id_prefix, exact = matched

    # Team は「どちらか一致すれば可」にしない（fail-closed）。team-identifier があればそれと完全一致を要し、
    # 無い古い形式だけ ApplicationIdentifierPrefix へ倒す。App ID の prefix も Team と一致させる。
    entitlement_team = entitlements.get("com.apple.developer.team-identifier", "")
    prefixes = [str(x) for x in (profile.get("ApplicationIdentifierPrefix", []) or [])]
    if entitlement_team:
        if entitlement_team != team_id:
            return "team-mismatch", None, False
    elif team_id not in prefixes:
        return "team-mismatch", None, False
    if app_id_prefix != team_id:
        return "team-mismatch", None, False
    if prefixes and app_id_prefix not in prefixes:
        return "team-mismatch", None, False

    provisioned = {str(u).upper() for u in profile.get("ProvisionedDevices", []) or []}
    if hardware_udid.upper() not in provisioned:
        return "device-not-provisioned", None, False

    expiry = profile.get("ExpirationDate")
    if not isinstance(expiry, datetime.datetime) or expiry <= now:
        return "expired", None, False

    return "ok", expiry, exact


def blocking_stage(reasons):
    """全候補が共通して止まった最初の段階（bundle → team → device → 期限）を返す。"""
    if not any(STAGE_RANK[r] >= 1 for r in reasons):
        return "no-bundle-match"
    if not any(STAGE_RANK[r] >= 2 for r in reasons):
        return "team-mismatch"
    if not any(STAGE_RANK[r] >= 3 for r in reasons):
        return "device-not-provisioned"
    return "expired"


def main(argv):
    mode = argv[1]
    now = datetime.datetime.now(datetime.timezone.utc).replace(tzinfo=None)

    if mode == "select":
        # 渡された全ディレクトリ（Xcode の新旧の保存先）を横断し、完全一致をワイルドカードより先に、
        # 同じ種類なら有効期限が最も新しいものを選ぶ（ワイルドカードの App ID は機能の entitlements を持てない）。
        bundle_id, team_id, hardware_udid = argv[2], argv[3], argv[4]
        best_path = None
        best_key = None
        reasons = set()
        for profiles_dir in argv[5:]:
            for path in Path(profiles_dir).glob("*.mobileprovision"):
                reason, expiry, exact = evaluate(
                    load_profile(path), bundle_id, team_id, hardware_udid, now
                )
                if reason != "ok":
                    reasons.add(reason)
                    continue
                if best_key is None or (exact, expiry) > best_key:
                    best_key = (exact, expiry)
                    best_path = str(path)
        if best_path is None:
            print(f"REASON:{blocking_stage(reasons)}")
            return 1
        print(best_path)
        return 0

    if mode == "check":
        path, bundle_id, team_id, hardware_udid = argv[2], argv[3], argv[4], argv[5]
        reason, _expiry, _exact = evaluate(
            load_profile(path), bundle_id, team_id, hardware_udid, now
        )
        if reason != "ok":
            print(f"REASON:{reason}")
            return 1
        print(path)
        return 0

    if mode == "entitlements":
        if len(argv) != 6:
            print("REASON:usage")
            return 1
        profile = load_plist(argv[2])
        if not isinstance(profile, dict):
            print("REASON:unreadable-profile")
            return 1
        wanted = load_plist(argv[4])
        if not isinstance(wanted, dict):
            print("REASON:unreadable-entitlements")
            return 1
        entitlements, problem = signing_entitlements(profile, argv[3], wanted, argv[5])
        if problem:
            print(f"REASON:{problem}")
            return 1
        sys.stdout.write(plistlib.dumps(entitlements).decode())
        return 0

    print(f"REASON:unknown-mode:{mode}", file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
