"""verify-device-launch.sh のプロビジョニングプロファイル検証（bundle id・Team・対象実機・有効期限）。

使い方:
  provisioning_profile.py select <bundle_id> <team_id> <hardware_udid> <dir>...
  provisioning_profile.py check <path> <bundle_id> <team_id> <hardware_udid>
- 成功: 採用するパスを stdout へ出し 0 で終わる
- 失敗: "REASON:<段階>" を stdout へ出し 1 で終わる（段階は STAGE_RANK のキー）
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


def evaluate(profile, bundle_id, team_id, hardware_udid, now):
    """復号済みのプロファイル 1 件を検証し、(reason, expiry_or_none) を返す。

    - reason: STAGE_RANK のキー（"ok" が成功）。profile が None なら "no-bundle-match"
    - now: UTC の naive datetime（plistlib が ExpirationDate を UTC の naive で返すため）
    """
    if not isinstance(profile, dict):
        return "no-bundle-match", None

    # App ID 部分の完全一致だけを通す（末尾一致だと "<Team>.other.<bundle_id>" を通してしまう）。
    entitlements = profile.get("Entitlements", {}) or {}
    app_id = entitlements.get("application-identifier", "")
    if "." not in app_id:
        return "no-bundle-match", None
    app_id_prefix, app_id_suffix = app_id.split(".", 1)
    if app_id_suffix != bundle_id:
        return "no-bundle-match", None

    # Team は「どちらか一致すれば可」にしない（fail-closed）。team-identifier があればそれと完全一致を要し、
    # 無い古い形式だけ ApplicationIdentifierPrefix へ倒す。App ID の prefix も Team と一致させる。
    entitlement_team = entitlements.get("com.apple.developer.team-identifier", "")
    prefixes = [str(x) for x in (profile.get("ApplicationIdentifierPrefix", []) or [])]
    if entitlement_team:
        if entitlement_team != team_id:
            return "team-mismatch", None
    elif team_id not in prefixes:
        return "team-mismatch", None
    if app_id_prefix != team_id:
        return "team-mismatch", None
    if prefixes and app_id_prefix not in prefixes:
        return "team-mismatch", None

    provisioned = {str(u).upper() for u in profile.get("ProvisionedDevices", []) or []}
    if hardware_udid.upper() not in provisioned:
        return "device-not-provisioned", None

    expiry = profile.get("ExpirationDate")
    if not isinstance(expiry, datetime.datetime) or expiry <= now:
        return "expired", None

    return "ok", expiry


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
        # 渡された全ディレクトリ（Xcode の新旧の保存先）を横断し、有効期限が最も新しいものを選ぶ。
        bundle_id, team_id, hardware_udid = argv[2], argv[3], argv[4]
        best_path = None
        best_expiry = None
        reasons = set()
        for profiles_dir in argv[5:]:
            for path in Path(profiles_dir).glob("*.mobileprovision"):
                reason, expiry = evaluate(
                    load_profile(path), bundle_id, team_id, hardware_udid, now
                )
                if reason != "ok":
                    reasons.add(reason)
                    continue
                if best_expiry is None or expiry > best_expiry:
                    best_expiry = expiry
                    best_path = str(path)
        if best_path is None:
            print(f"REASON:{blocking_stage(reasons)}")
            return 1
        print(best_path)
        return 0

    if mode == "check":
        path, bundle_id, team_id, hardware_udid = argv[2], argv[3], argv[4], argv[5]
        reason, _expiry = evaluate(
            load_profile(path), bundle_id, team_id, hardware_udid, now
        )
        if reason != "ok":
            print(f"REASON:{reason}")
            return 1
        print(path)
        return 0

    print(f"REASON:unknown-mode:{mode}", file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
